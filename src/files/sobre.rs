//! Camada de nomes sobreposta: o arquivo novo de um volume com cache nasce só na RAM e chega ao
//! disco depois (1 s de idade, tamanho do cache, `fsync`, `mmap`, saída, ou qualquer operação
//! por caminho que o toque). Um temporário que o convidado apaga antes disso nunca toca o NTFS.
//!
//! O que vale a pena saber:
//! - Só nasce na camada o arquivo criado por `open(O_CREAT)` cujo nome não existe no disco, num
//!   volume com cache ativo, com o pai sendo uma pasta real do volume (sem link no caminho).
//! - Abrir, ler, gravar, `stat`, `unlink` e `rename` (para nome que não existe no disco) valem
//!   sobre o nó em RAM. Qualquer outra operação por caminho passa por `resolve`, que grava antes
//!   o que for o próprio caminho ou estiver dentro dele (`antes`).
//! - Gravar no disco cria o arquivo com os dados, modo, dono e tempos do nó. Os descritores
//!   abertos (`Fd::Ram`) viram `Fd::File` no mesmo instante em que o processo volta à tabela
//!   (`entrada`), com a posição e o modo de abertura de cada um; assim o disco é a única verdade.
//! - Ordem de travas: TABLE, depois REG, depois as do nó. Quem não tem a TABLE (a thread do
//!   cache) só toca a tabela com `try_lock`.

use super::*;
use std::sync::atomic::AtomicUsize;
use std::time::Instant;

/// Idade a partir da qual o arquivo vai para o disco.
const IDADE: Duration = Duration::from_secs(1);
/// Arquivos novos na camada ao mesmo tempo.
const MAX_ENTRADAS: usize = 4096;

struct Entrada {
    chave: String,
    host: PathBuf,
    no: Node,
    criado: Instant,
    /// Tamanho (do cache do volume) a partir do qual o arquivo vai para o disco.
    limite: u64,
    /// Erro da última tentativa de gravar; só uma operação por caminho volta a tentar.
    falhou: Option<i64>,
}

#[derive(Default)]
struct Registro {
    itens: Vec<Entrada>,
    /// Pasta do volume -> a mesma pasta, canônica.
    canonicas: Vec<(PathBuf, String)>,
}

static REG: Mutex<Registro> = Mutex::new(Registro {
    itens: Vec::new(),
    canonicas: Vec::new(),
});
static N: AtomicUsize = AtomicUsize::new(0);
/// Há arquivos gravados cujos descritores ainda são `Fd::Ram`.
static PENDENTE: AtomicBool = AtomicBool::new(false);
/// O que já está no disco e falta trocar nos descritores: o nó (preso, para o endereço não ser
/// reaproveitado), o caminho do host e o tamanho/mtime de quando foi copiado.
static ADOTADOS: Mutex<Vec<(Node, PathBuf, u64, Tempo)>> = Mutex::new(Vec::new());

fn reg() -> std::sync::MutexGuard<'static, Registro> {
    REG.lock().expect("camada sobreposta envenenada")
}

fn baixo(p: &Path) -> PathBuf {
    PathBuf::from(p.to_string_lossy().to_lowercase())
}

/// O nó do arquivo novo que ainda só existe na RAM, pelo caminho do convidado.
pub fn de(guest: &str) -> Option<Node> {
    if N.load(Ordering::Relaxed) == 0 {
        return None;
    }
    let chave = norm(guest)?;
    reg()
        .itens
        .iter()
        .find(|e| e.chave == chave)
        .map(|e| Arc::clone(&e.no))
}

/// `Stat` de um nó da camada: para o convidado é um arquivo do disco.
pub fn stat(no: &Node) -> Stat {
    let mut s = no.meta.stat(no.size());
    s.dev = 0;
    s
}

/// O nó é de um arquivo ainda não gravado?
pub fn eh(no: &Node) -> bool {
    N.load(Ordering::Relaxed) != 0 && reg().itens.iter().any(|e| Arc::ptr_eq(&e.no, no))
}

/// A pasta `pai` do volume é mesmo a pasta do disco (nenhum componente é link ou junção)?
fn pai_real(r: &mut Registro, volume: &Path, pai: &Path) -> bool {
    let Ok(real) = crate::hostfs::canonicalize(pai) else {
        return false;
    };
    let Ok(rel) = pai.strip_prefix(volume) else {
        return false;
    };
    let vol = match r.canonicas.iter().find(|(p, _)| p == volume) {
        Some((_, v)) => v.clone(),
        None => {
            let Ok(c) = crate::hostfs::canonicalize(volume) else {
                return false;
            };
            let v = c.to_string_lossy().to_lowercase();
            r.canonicas.push((volume.to_path_buf(), v.clone()));
            v
        }
    };
    let esperado = PathBuf::from(&vol).join(rel);
    baixo(&real) == baixo(&esperado)
}

fn nao_existe(p: &Path) -> bool {
    matches!(disco::stat(p), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

/// Pode o arquivo `guest` nascer na camada? Devolve o caminho no host e o limite de tamanho.
fn pode_nascer(r: &mut Registro, guest: &str) -> Option<(PathBuf, u64)> {
    let (v, resto) = volume_de(guest)?;
    let c = v.cache.as_ref()?;
    if !cache::ativo() || v.somente_leitura || r.itens.len() >= MAX_ENTRADAS {
        return None;
    }
    if resto.split('/').any(|c| c == ".elfo") || etc::gerado(guest).is_some() {
        return None;
    }
    let host = junta(v.host.clone(), &resto).ok()?;
    if !nao_existe(&host) {
        return None;
    }
    let pai = host.parent()?;
    if !pai_real(r, &v.host, pai) {
        return None;
    }
    Some((host, c.limite()))
}

/// `open` de `guest`: usa o nó da camada, ou cria um (com `O_CREAT`) quando cabe. `None`: o
/// caminho é do disco.
pub(super) fn abre(t: &mut Table, guest: &str, flags: u64, perm: u32) -> Option<i64> {
    let chave = norm(guest)?;
    let acc = flags & O_ACCMODE;
    let no = {
        let mut r = reg();
        if let Some(e) = r.itens.iter().find(|e| e.chave == chave) {
            if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
                return Some(-EEXIST);
            }
            Arc::clone(&e.no)
        } else {
            if flags & O_CREAT == 0 || flags & O_DIRECTORY != 0 {
                return None;
            }
            let (host, limite) = pode_nascer(&mut r, &chave)?;
            let no = RamNode::novo(S_IFREG | perm);
            r.itens.push(Entrada {
                chave,
                host,
                no: Arc::clone(&no),
                criado: Instant::now(),
                limite,
                falhou: None,
            });
            N.store(r.itens.len(), Ordering::Relaxed);
            no
        }
    };
    if flags & O_DIRECTORY != 0 {
        return Some(-ENOTDIR);
    }
    if acc != 0
        && flags & O_TRUNC != 0
        && let Err(e) = no.set_len(0)
    {
        return Some(e);
    }
    Some(install(
        &mut t.fds,
        Fd::Ram {
            marca: travas::Marca::ram(no.meta.ino),
            node: no,
            pos: Cursor::new(),
            readable: acc != O_WRONLY,
            writable: acc != 0,
            append: flags & O_APPEND != 0,
            name: nome_guest(guest),
        },
    ))
}

/// `unlink` de um arquivo da camada: some sem nunca ter ido ao disco.
pub fn remove(guest: &str) -> bool {
    if N.load(Ordering::Relaxed) == 0 {
        return false;
    }
    let Some(chave) = norm(guest) else {
        return false;
    };
    let mut r = reg();
    let Some(i) = r.itens.iter().position(|e| e.chave == chave) else {
        return false;
    };
    let e = r.itens.remove(i);
    e.no.meta.muda(|a| a.nlink = a.nlink.saturating_sub(1));
    N.store(r.itens.len(), Ordering::Relaxed);
    true
}

/// `rename` de um arquivo da camada para um nome que não existe no disco. `None`: a operação é
/// do disco (o caminho passa por `resolve`, que grava o arquivo antes).
pub fn renomeia(de: &str, para: &str, sem_substituir: bool) -> Option<Result<(), i64>> {
    if N.load(Ordering::Relaxed) == 0 {
        return None;
    }
    let (a, b) = (norm(de)?, norm(para)?);
    let mut r = reg();
    r.itens.iter().position(|e| e.chave == a)?;
    if a == b {
        return Some(Ok(()));
    }
    let j = r.itens.iter().position(|e| e.chave == b);
    if j.is_some() && sem_substituir {
        return Some(Err(-EEXIST));
    }
    let vol = |c: &str| volume_de(c).map(|(v, _)| v.guest.clone());
    if vol(&a) != vol(&b) {
        return None;
    }
    // Um nome já da camada tem pasta e caminho validados; o livre precisa poder nascer nela.
    let host = match j {
        Some(j) => r.itens[j].host.clone(),
        None => pode_nascer(&mut r, &b)?.0,
    };
    if let Some(j) = j {
        let o = r.itens.remove(j);
        o.no.meta.muda(|x| x.nlink = x.nlink.saturating_sub(1));
    }
    let i = r.itens.iter().position(|e| e.chave == a)?;
    r.itens[i].chave = b;
    r.itens[i].host = host;
    N.store(r.itens.len(), Ordering::Relaxed);
    Some(Ok(()))
}

/// Cria o arquivo no disco com o conteúdo, o modo, o dono e os tempos do nó.
fn grava(e: &Entrada) -> io::Result<(u64, Tempo)> {
    let st = e.no.meta.stat(e.no.size());
    let f = match disco::cria_novo(&e.host) {
        Ok(f) => f,
        Err(x) if x.kind() == io::ErrorKind::AlreadyExists => {
            eprintln!(
                "[loader] aviso: {} apareceu no disco antes de a camada gravar; vale o do convidado",
                e.host.display()
            );
            OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&e.host)?
        }
        Err(x) => return Err(x),
    };
    copia(&e.no, &f)?;
    disco::grava_atributos(&e.host, &f, st.mode, st.uid, st.gid)?;
    f.set_times(
        std::fs::FileTimes::new()
            .set_accessed(st.atime.para_sistema())
            .set_modified(st.mtime.para_sistema()),
    )?;
    Ok((st.size, st.mtime))
}

fn copia(no: &Node, f: &File) -> io::Result<()> {
    let tam = no.size();
    let mut buf = vec![0u8; (1 << 20).min(tam.max(1) as usize)];
    let mut off = 0u64;
    while off < tam {
        let n = no.read_at(off, &mut buf);
        if n == 0 {
            break;
        }
        f.seek_write(&buf[..n], off)?;
        off += n as u64;
    }
    f.set_len(tam)
}

/// Grava a entrada `i` e a tira da camada.
fn materializa(r: &mut Registro, i: usize) -> Result<(), i64> {
    match grava(&r.itens[i]) {
        Ok((tam, mtime)) => {
            let e = r.itens.remove(i);
            ADOTADOS
                .lock()
                .expect("adotados")
                .push((e.no, e.host, tam, mtime));
            PENDENTE.store(true, Ordering::SeqCst);
            N.store(r.itens.len(), Ordering::Relaxed);
            Ok(())
        }
        Err(x) => {
            let e = io_errno(&x);
            r.itens[i].falhou = Some(e);
            Err(e)
        }
    }
}

/// Grava no disco o arquivo que for o próprio caminho `host`. Chamado por `resolve`.
pub fn antes(host: &Path) -> Result<(), i64> {
    grava_se(host, |e, alvo| e == alvo)
}

/// Grava no disco o que estiver dentro da pasta `host` (listagem, `rmdir`, `rename` da pasta).
pub fn antes_dir(host: &Path) -> Result<(), i64> {
    grava_se(host, |e, alvo| e.starts_with(alvo))
}

fn grava_se(host: &Path, serve: impl Fn(&Path, &Path) -> bool) -> Result<(), i64> {
    if N.load(Ordering::Relaxed) == 0 {
        return Ok(());
    }
    let alvo = baixo(host);
    let mut r = reg();
    let mut i = 0;
    while i < r.itens.len() {
        if serve(&baixo(&r.itens[i].host), &alvo) {
            materializa(&mut r, i)?;
        } else {
            i += 1;
        }
    }
    Ok(())
}

/// Morte abrupta (SIGKILL): o que só existia na RAM se perde, como o cache de página do Linux.
pub fn abandona() {
    let mut r = reg();
    r.itens.clear();
    N.store(0, Ordering::Relaxed);
}

/// Grava tudo e já troca os descritores: os handles novos têm de existir antes de o fork os
/// herdar.
pub fn tudo_agora() {
    with(tudo_na_tabela);
}

/// Grava tudo (saída, fork).
pub fn tudo() {
    let mut r = reg();
    let mut i = 0;
    while i < r.itens.len() {
        if materializa(&mut r, i).is_err() {
            eprintln!(
                "[loader] aviso: nao foi possivel gravar {} no disco",
                r.itens[i].host.display()
            );
            i += 1;
        }
    }
}

/// Grava o arquivo de `no`, se for da camada.
fn grava_no(no: &Node) -> Result<(), i64> {
    let mut r = reg();
    match r.itens.iter().position(|e| Arc::ptr_eq(&e.no, no)) {
        Some(i) => materializa(&mut r, i),
        None => Ok(()),
    }
}

/// O descritor `fd` é de um arquivo da camada: grava-o agora (`fsync`, `mmap`). A troca do
/// descritor acontece na próxima volta à tabela, que é esta mesma.
pub(super) fn garante(fd: u64) -> Result<(), i64> {
    with(|t| {
        if let Some(Some(Fd::Ram { node, .. })) = t.fds.get(fd as usize) {
            let n = Arc::clone(node);
            grava_no(&n)?;
            adota(t);
        }
        Ok(())
    })
}

/// Grava tudo o que a tabela `t` pode enviar a outro processo e troca os descritores.
pub(super) fn tudo_na_tabela(t: &mut Table) {
    tudo();
    adota(t);
}

/// Primeira coisa de cada volta à tabela: grava o que venceu e troca os descritores.
pub(super) fn entrada(t: &mut Table) {
    if N.load(Ordering::Relaxed) != 0 {
        vence();
    }
    if PENDENTE.load(Ordering::Relaxed) {
        adota(t);
    }
}

fn vence() {
    let mut r = reg();
    let mut i = 0;
    while i < r.itens.len() {
        let e = &r.itens[i];
        let vencido =
            e.falhou.is_none() && (e.criado.elapsed() >= IDADE || e.no.size() >= e.limite);
        if vencido && materializa(&mut r, i).is_ok() {
            continue;
        }
        i += 1;
    }
}

/// Troca por `Fd::File` os descritores dos arquivos que acabaram de ir ao disco.
fn adota(t: &mut Table) {
    if !PENDENTE.swap(false, Ordering::SeqCst) {
        return;
    }
    let lista = std::mem::take(&mut *ADOTADOS.lock().expect("adotados"));
    for (no, host, tam, mtime) in lista {
        // Alguém gravou no nó depois da cópia (outra thread, sem a tabela): copia de novo.
        if (no.size() != tam || no.meta.stat(0).mtime != mtime)
            && let Ok(f) = OpenOptions::new().write(true).open(&host)
        {
            let _ = copia(&no, &f);
        }
        // As duplicatas dividem a posição e, no disco, o mesmo handle.
        let mut grupos: Vec<(*const Cursor, File)> = Vec::new();
        for slot in t.fds.iter_mut() {
            let Some(Fd::Ram {
                node,
                pos,
                marca,
                readable,
                writable,
                append,
                name,
            }) = slot
            else {
                continue;
            };
            if !Arc::ptr_eq(node, &no) {
                continue;
            }
            let chave = Arc::as_ptr(pos);
            let f = match grupos.iter().find(|(c, _)| *c == chave) {
                Some((_, f)) => f.try_clone(),
                None => {
                    let aberto =
                        abre_host(&host, *readable, *writable, *append).and_then(|mut f| {
                            if !*append {
                                f.seek(SeekFrom::Start(*pos.lock().expect("sem erro")))?;
                            }
                            Ok(f)
                        });
                    aberto.and_then(|f| {
                        let c = f.try_clone()?;
                        grupos.push((chave, c));
                        Ok(f)
                    })
                }
            };
            let Ok(f) = f else { continue };
            *slot = Some(Fd::File {
                marca: marca.duplica(Some(&f)),
                f,
                name: std::mem::take(name),
                append: *append,
                readable: *readable,
                writable: *writable,
            });
        }
    }
}

fn abre_host(host: &Path, ler: bool, gravar: bool, append: bool) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.read(ler || !gravar);
    if gravar {
        if append {
            o.append(true);
        } else {
            o.write(true);
        }
    }
    o.open(host)
}

/// Chamada pela thread do cache: grava o que venceu sem esperar a tabela.
pub fn tique() {
    if N.load(Ordering::Relaxed) == 0 && !PENDENTE.load(Ordering::Relaxed) {
        return;
    }
    if let Ok(mut g) = TABLE.try_lock()
        && let Some(t) = g.as_mut()
    {
        entrada(t);
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn caminho_dentro_de_outro_sem_diferenca_de_caixa() {
        let a = baixo(Path::new(r"C:\Vol\Dir"));
        assert!(baixo(Path::new(r"c:\vol\dir\x")).starts_with(&a));
        assert!(!baixo(Path::new(r"c:\vol\dir2\x")).starts_with(&a));
    }
}
