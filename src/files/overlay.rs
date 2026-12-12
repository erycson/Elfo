//! Camada de nomes sobreposta: o arquivo novo de um volume com cache nasce só na RAM e chega ao
//! disco depois (1 s de idade, tamanho do cache, `fsync`, `mmap`, saída, ou qualquer operação
//! por caminho que o toque). Um temporário que o convidado apaga antes disso nunca toca o NTFS.
//!
//! O que vale a pena saber:
//! - Só nasce na camada o arquivo criado por `open(O_CREAT)` cujo nome não existe no disco, num
//!   volume com cache ativo, com o pai sendo uma pasta real do volume (sem link no caminho).
//! - Abrir, ler, gravar, `stat`, `unlink` e `rename` (para nome que não existe no disco) valem
//!   sobre o nó em RAM. Qualquer outra operação por caminho passa por `resolve`, que grava antes
//!   o que for o próprio caminho ou estiver dentro dele (`before`).
//! - Gravar no disco cria o arquivo com os dados, modo, dono e tempos do nó. Os descritores
//!   abertos (`Fd::Ram`) viram `Fd::File` no mesmo instante em que o processo volta à tabela
//!   (`input`), com a posição e o modo de abertura de cada um; assim o disco é a única verdade.
//! - Ordem de travas: TABLE, depois REG, depois as do nó. Quem não tem a TABLE (a thread do
//!   cache) só toca a tabela com `try_lock`.

use super::*;
use std::sync::atomic::AtomicUsize;
use std::time::Instant;

/// Idade a partir da qual o arquivo vai para o disco.
const AGE: Duration = Duration::from_secs(1);
/// Arquivos novos na camada ao mesmo tempo.
const MAX_INPUTS: usize = 4096;

struct Input {
    key: String,
    host: PathBuf,
    no: Node,
    created: Instant,
    /// Tamanho (do cache do volume) a partir do qual o arquivo vai para o disco.
    limit: u64,
    /// Erro da última tentativa de gravar; só uma operação por caminho volta a tentar.
    failed: Option<i64>,
}

#[derive(Default)]
struct Registry {
    items: Vec<Input>,
    /// Pasta do volume -> a mesma pasta, canônica.
    canonical: Vec<(PathBuf, String)>,
}

static REG: Mutex<Registry> = Mutex::new(Registry {
    items: Vec::new(),
    canonical: Vec::new(),
});
static N: AtomicUsize = AtomicUsize::new(0);
/// Há arquivos gravados cujos descritores ainda são `Fd::Ram`.
static PENDING: AtomicBool = AtomicBool::new(false);
/// O que já está no disco e falta trocar nos descritores: o nó (preso, para o endereço não ser
/// reaproveitado), o caminho do host e o tamanho/mtime de quando foi copiado.
static ADOPTED: Mutex<Vec<(Node, PathBuf, u64, Time)>> = Mutex::new(Vec::new());

fn reg() -> std::sync::MutexGuard<'static, Registry> {
    REG.lock().expect("camada sobreposta envenenada")
}

fn low(p: &Path) -> PathBuf {
    PathBuf::from(p.to_string_lossy().to_lowercase())
}

/// O nó do arquivo novo que ainda só existe na RAM, pelo caminho do convidado.
pub fn from(guest: &str) -> Option<Node> {
    if N.load(Ordering::Relaxed) == 0 {
        return None;
    }
    let key = norm(guest)?;
    reg()
        .items
        .iter()
        .find(|e| e.key == key)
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
    N.load(Ordering::Relaxed) != 0 && reg().items.iter().any(|e| Arc::ptr_eq(&e.no, no))
}

/// A pasta `parent` do volume é mesmo a pasta do disco (nenhum componente é link ou junção)?
fn parent_real(r: &mut Registry, volume: &Path, parent: &Path) -> bool {
    let Ok(real) = crate::hostfs::canonicalize(parent) else {
        return false;
    };
    let Ok(rel) = parent.strip_prefix(volume) else {
        return false;
    };
    let vol = match r.canonical.iter().find(|(p, _)| p == volume) {
        Some((_, v)) => v.clone(),
        None => {
            let Ok(c) = crate::hostfs::canonicalize(volume) else {
                return false;
            };
            let v = c.to_string_lossy().to_lowercase();
            r.canonical.push((volume.to_path_buf(), v.clone()));
            v
        }
    };
    let expected = PathBuf::from(&vol).join(rel);
    low(&real) == low(&expected)
}

fn not_exist(p: &Path) -> bool {
    matches!(disk::stat(p), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

/// Pode o arquivo `guest` nascer na camada? Devolve o caminho no host e o limite de tamanho.
fn can_be_born(r: &mut Registry, guest: &str) -> Option<(PathBuf, u64)> {
    let (v, rest) = volume_of(guest)?;
    let c = v.cache.as_ref()?;
    if !cache::active() || v.only_read || r.items.len() >= MAX_INPUTS {
        return None;
    }
    if rest.split('/').any(|c| c == ".elfo") || etc::generated(guest).is_some() {
        return None;
    }
    let host = join(v.host.clone(), &rest).ok()?;
    if !not_exist(&host) {
        return None;
    }
    let parent = host.parent()?;
    if !parent_real(r, &v.host, parent) {
        return None;
    }
    Some((host, c.limit()))
}

/// `open` de `guest`: usa o nó da camada, ou cria um (com `O_CREAT`) quando cabe. `None`: o
/// caminho é do disco.
pub(super) fn open(t: &mut Table, guest: &str, flags: u64, perm: u32) -> Option<i64> {
    let key = norm(guest)?;
    let acc = flags & O_ACCMODE;
    let no = {
        let mut r = reg();
        if let Some(e) = r.items.iter().find(|e| e.key == key) {
            if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
                return Some(-EEXIST);
            }
            Arc::clone(&e.no)
        } else {
            if flags & O_CREAT == 0 || flags & O_DIRECTORY != 0 {
                return None;
            }
            let (host, limit) = can_be_born(&mut r, &key)?;
            let no = RamNode::with_mode(S_IFREG | perm);
            r.items.push(Input {
                key,
                host,
                no: Arc::clone(&no),
                created: Instant::now(),
                limit,
                failed: None,
            });
            N.store(r.items.len(), Ordering::Relaxed);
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
            mark: locks::Mark::ram(no.meta.ino),
            node: no,
            pos: Cursor::new(),
            readable: acc != O_WRONLY,
            writable: acc != 0,
            append: flags & O_APPEND != 0,
            name: name_guest(guest),
        },
    ))
}

/// `unlink` de um arquivo da camada: some sem nunca ter ido ao disco.
pub fn remove(guest: &str) -> bool {
    if N.load(Ordering::Relaxed) == 0 {
        return false;
    }
    let Some(key) = norm(guest) else {
        return false;
    };
    let mut r = reg();
    let Some(i) = r.items.iter().position(|e| e.key == key) else {
        return false;
    };
    let e = r.items.remove(i);
    e.no.meta.change(|a| a.nlink = a.nlink.saturating_sub(1));
    N.store(r.items.len(), Ordering::Relaxed);
    true
}

/// `rename` de um arquivo da camada para um nome que não existe no disco. `None`: a operação é
/// do disco (o caminho passa por `resolve`, que grava o arquivo antes).
pub fn rename(from: &str, para: &str, without_replace: bool) -> Option<Result<(), i64>> {
    if N.load(Ordering::Relaxed) == 0 {
        return None;
    }
    let (a, b) = (norm(from)?, norm(para)?);
    let mut r = reg();
    r.items.iter().position(|e| e.key == a)?;
    if a == b {
        return Some(Ok(()));
    }
    let j = r.items.iter().position(|e| e.key == b);
    if j.is_some() && without_replace {
        return Some(Err(-EEXIST));
    }
    let vol = |c: &str| volume_of(c).map(|(v, _)| v.guest.clone());
    if vol(&a) != vol(&b) {
        return None;
    }
    // Um nome já da camada tem pasta e caminho validados; o livre precisa poder nascer nela.
    let host = match j {
        Some(j) => r.items[j].host.clone(),
        None => can_be_born(&mut r, &b)?.0,
    };
    if let Some(j) = j {
        let o = r.items.remove(j);
        o.no.meta.change(|x| x.nlink = x.nlink.saturating_sub(1));
    }
    let i = r.items.iter().position(|e| e.key == a)?;
    r.items[i].key = b;
    r.items[i].host = host;
    N.store(r.items.len(), Ordering::Relaxed);
    Some(Ok(()))
}

/// Cria o arquivo no disco com o conteúdo, o modo, o dono e os tempos do nó.
fn write(e: &Input) -> io::Result<(u64, Time)> {
    let st = e.no.meta.stat(e.no.size());
    let f = match disk::create_new(&e.host) {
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
    copy(&e.no, &f)?;
    disk::write_attributes(&e.host, &f, st.mode, st.uid, st.gid)?;
    f.set_times(
        std::fs::FileTimes::new()
            .set_accessed(st.atime.for_system())
            .set_modified(st.mtime.for_system()),
    )?;
    Ok((st.size, st.mtime))
}

fn copy(no: &Node, f: &File) -> io::Result<()> {
    let size = no.size();
    let mut buf = vec![0u8; (1 << 20).min(size.max(1) as usize)];
    let mut off = 0u64;
    while off < size {
        let n = no.read_at(off, &mut buf);
        if n == 0 {
            break;
        }
        f.seek_write(&buf[..n], off)?;
        off += n as u64;
    }
    f.set_len(size)
}

/// Grava a entrada `i` e a tira da camada.
fn materialize(r: &mut Registry, i: usize) -> Result<(), i64> {
    match write(&r.items[i]) {
        Ok((size, mtime)) => {
            let e = r.items.remove(i);
            ADOPTED
                .lock()
                .expect("adotados")
                .push((e.no, e.host, size, mtime));
            PENDING.store(true, Ordering::SeqCst);
            N.store(r.items.len(), Ordering::Relaxed);
            Ok(())
        }
        Err(x) => {
            let e = io_errno(&x);
            r.items[i].failed = Some(e);
            Err(e)
        }
    }
}

/// Grava no disco o arquivo que for o próprio caminho `host`. Chamado por `resolve`.
pub fn before(host: &Path) -> Result<(), i64> {
    write_if(host, |e, target| e == target)
}

/// Grava no disco o que estiver dentro da pasta `host` (listagem, `rmdir`, `rename` da pasta).
pub fn before_dir(host: &Path) -> Result<(), i64> {
    write_if(host, |e, target| e.starts_with(target))
}

fn write_if(host: &Path, serve: impl Fn(&Path, &Path) -> bool) -> Result<(), i64> {
    if N.load(Ordering::Relaxed) == 0 {
        return Ok(());
    }
    let target = low(host);
    let mut r = reg();
    let mut i = 0;
    while i < r.items.len() {
        if serve(&low(&r.items[i].host), &target) {
            materialize(&mut r, i)?;
        } else {
            i += 1;
        }
    }
    Ok(())
}

/// Morte abrupta (SIGKILL): o que só existia na RAM se perde, como o cache de página do Linux.
pub fn abandon() {
    let mut r = reg();
    r.items.clear();
    N.store(0, Ordering::Relaxed);
}

/// Grava tudo e já troca os descritores: os handles novos têm de existir antes de o fork os
/// herdar.
pub fn everything_now() {
    with(everything_in_table);
}

/// Grava tudo (saída, fork).
pub fn everything() {
    let mut r = reg();
    let mut i = 0;
    while i < r.items.len() {
        if materialize(&mut r, i).is_err() {
            eprintln!(
                "[loader] aviso: nao foi possivel gravar {} no disco",
                r.items[i].host.display()
            );
            i += 1;
        }
    }
}

/// Grava o arquivo de `no`, se for da camada.
fn write_in(no: &Node) -> Result<(), i64> {
    let mut r = reg();
    match r.items.iter().position(|e| Arc::ptr_eq(&e.no, no)) {
        Some(i) => materialize(&mut r, i),
        None => Ok(()),
    }
}

/// O descritor `fd` é de um arquivo da camada: grava-o agora (`fsync`, `mmap`). A troca do
/// descritor acontece na próxima volta à tabela, que é esta mesma.
pub(super) fn ensure(fd: u64) -> Result<(), i64> {
    with(|t| {
        if let Some(Some(Fd::Ram { node, .. })) = t.fds.get(fd as usize) {
            let n = Arc::clone(node);
            write_in(&n)?;
            adopt(t);
        }
        Ok(())
    })
}

/// Grava tudo o que a tabela `t` pode enviar a outro processo e troca os descritores.
pub(super) fn everything_in_table(t: &mut Table) {
    everything();
    adopt(t);
}

/// Primeira coisa de cada volta à tabela: grava o que venceu e troca os descritores.
pub(super) fn input(t: &mut Table) {
    if N.load(Ordering::Relaxed) != 0 {
        win();
    }
    if PENDING.load(Ordering::Relaxed) {
        adopt(t);
    }
}

fn win() {
    let mut r = reg();
    let mut i = 0;
    while i < r.items.len() {
        let e = &r.items[i];
        let expired = e.failed.is_none() && (e.created.elapsed() >= AGE || e.no.size() >= e.limit);
        if expired && materialize(&mut r, i).is_ok() {
            continue;
        }
        i += 1;
    }
}

/// Troca por `Fd::File` os descritores dos arquivos que acabaram de ir ao disco.
fn adopt(t: &mut Table) {
    if !PENDING.swap(false, Ordering::SeqCst) {
        return;
    }
    let list = std::mem::take(&mut *ADOPTED.lock().expect("adotados"));
    for (no, host, size, mtime) in list {
        // Alguém gravou no nó depois da cópia (outra thread, sem a tabela): copia de novo.
        if (no.size() != size || no.meta.stat(0).mtime != mtime)
            && let Ok(f) = OpenOptions::new().write(true).open(&host)
        {
            let _ = copy(&no, &f);
        }
        // As duplicatas dividem a posição e, no disco, o mesmo handle.
        let mut groups: Vec<(*const Cursor, File)> = Vec::new();
        for slot in t.fds.iter_mut() {
            let Some(Fd::Ram {
                node,
                pos,
                mark,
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
            let key = Arc::as_ptr(pos);
            let f = match groups.iter().find(|(c, _)| *c == key) {
                Some((_, f)) => f.try_clone(),
                None => {
                    let open = open_host(&host, *readable, *writable, *append).and_then(|mut f| {
                        if !*append {
                            f.seek(SeekFrom::Start(*pos.lock().expect("sem erro")))?;
                        }
                        Ok(f)
                    });
                    open.and_then(|f| {
                        let c = f.try_clone()?;
                        groups.push((key, c));
                        Ok(f)
                    })
                }
            };
            let Ok(f) = f else { continue };
            *slot = Some(Fd::File {
                mark: mark.duplicate(Some(&f)),
                f,
                name: std::mem::take(name),
                append: *append,
                readable: *readable,
                writable: *writable,
            });
        }
    }
}

fn open_host(host: &Path, read: bool, write: bool, append: bool) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.read(read || !write);
    if write {
        if append {
            o.append(true);
        } else {
            o.write(true);
        }
    }
    o.open(host)
}

/// Chamada pela thread do cache: grava o que venceu sem esperar a tabela.
pub fn tick() {
    if N.load(Ordering::Relaxed) == 0 && !PENDING.load(Ordering::Relaxed) {
        return;
    }
    if let Ok(mut g) = TABLE.try_lock()
        && let Some(t) = g.as_mut()
    {
        input(t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_inside_another_is_case_insensitive() {
        let a = low(Path::new(r"C:\Vol\Dir"));
        assert!(low(Path::new(r"c:\vol\dir\x")).starts_with(&a));
        assert!(!low(Path::new(r"c:\vol\dir2\x")).starts_with(&a));
    }
}
