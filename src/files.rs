//! Tabela de descritores de arquivo do convidado.
//! Caminhos do convidado são resolvidos dentro da pasta da imagem (a raiz "/" do convidado); a
//! resolução de "..", diretório corrente e links fica em `ops`. /proc é virtual (src/procfs.rs).
//! Arquivos são gravados no disco de verdade: a RAM só guarda o que o convidado mapeou.

pub mod cache;
mod disco;
pub mod espera;
mod etc;
pub mod fifo;
pub mod inotify;
mod meta;
pub mod netlink;
mod objetos;
pub mod ops;
pub mod passa;
pub mod permissoes;
mod pipe;
pub mod sobre;
pub mod soquete;
pub mod travas;

pub use meta::{Attr, Meta, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG, Stat, Tempo};
pub use objetos::Objeto;
pub use pipe::cria_pipe;

use crate::hostfs::Abre as OpenOptions;
use crate::procfs;
pub use crate::ram::RamEntry;
use crate::ram::{Cursor, Espaco, RamNode};
use crate::sys::errno::*;
use crate::{sinais, threads};
use meta::{S_IFCHR, S_IFIFO};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows_sys::Win32::System::Console::{STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};

/// O mesmo que o `RLIMIT_NOFILE` informado.
const MAX_FDS: usize = 1024;

const O_WRONLY: u64 = 1;
const O_RDWR: u64 = 2;
const O_ACCMODE: u64 = 3;
const O_CREAT: u64 = 0o100;
const O_EXCL: u64 = 0o200;
const O_TRUNC: u64 = 0o1000;
const O_APPEND: u64 = 0o2000;
const O_DIRECTORY: u64 = 0o200000;
pub const O_NOFOLLOW: u64 = 0o400000;
pub const O_NONBLOCK: u64 = 0o4000;
pub const O_CLOEXEC: u64 = 0o2000000;

const DT_CHR: u8 = 2;
pub const DT_DIR: u8 = 4;
pub const DT_REG: u8 = 8;
pub const DT_LNK: u8 = 10;

/// Caracteres que o NTFS não aceita em nomes; no disco viram U+F000+c, como no WSL.
const PROIBIDOS: &[char] = &['<', '>', ':', '"', '|', '?', '*', '\\'];

/// Dispositivos de /dev que o loader simula.
#[derive(Clone, Copy, PartialEq)]
pub enum Dev {
    Null,
    Zero,
    Full,
    Random,
}

const DISPOSITIVOS: &[(&str, Dev, u64)] = &[
    ("full", Dev::Full, 0x107),
    ("null", Dev::Null, 0x103),
    ("random", Dev::Random, 0x108),
    ("urandom", Dev::Random, 0x109),
    ("zero", Dev::Zero, 0x105),
];

pub enum Fd {
    /// Ponta de um pipe anônimo do NT. `sem_espera` (O_NONBLOCK) vale para as duplicatas.
    Pipe {
        f: Arc<File>,
        escrita: bool,
        sem_espera: Arc<AtomicBool>,
        ino: u64,
    },
    Soquete(Arc<soquete::Soquete>),
    /// Conjunto de um epoll.
    Epoll(espera::Conjunto),
    /// signalfd: máscara e O_NONBLOCK valem para as duplicatas.
    Sinais(Arc<AtomicU64>, Arc<AtomicBool>),
    /// eventfd, timerfd ou pidfd.
    Objeto(Arc<Objeto>),
    Stdin,
    Stdout,
    Stderr,
    /// Arquivo do host.
    File {
        /// Antes de `f`: é solta enquanto o handle ainda vale.
        marca: travas::Marca,
        f: File,
        /// Caminho do convidado (normalizado) usado para /proc/<pid>/fd/N.
        name: String,
        append: bool,
        readable: bool,
        writable: bool,
    },
    /// Diretório: entradas (nome, d_type) listadas na abertura e posição do getdents64.
    Dir {
        marca: travas::Marca,
        entries: Vec<(String, u8)>,
        pos: usize,
        name: String,
    },
    /// Arquivo em RAM (prefixo configurado em ELFO_TMPFS). `pos` e `marca` são compartilhados
    /// entre duplicatas, como na descrição de arquivo aberto do Linux.
    Ram {
        node: Node,
        pos: Arc<Cursor>,
        marca: travas::Marca,
        readable: bool,
        writable: bool,
        append: bool,
        name: String,
    },
    /// Arquivo virtual de /proc: conteúdo gerado na abertura.
    Mem {
        data: Vec<u8>,
        pos: usize,
        name: String,
    },
    /// Dispositivo de /dev.
    Dev {
        dev: Dev,
        name: String,
    },
}

/// Conteúdo de um arquivo em RAM. Compartilhado por todos os descritores que o abriram.
pub type Node = Arc<RamNode>;

struct Table {
    root: PathBuf,
    fds: Vec<Option<Fd>>,
    /// Prefixos do convidado (normalizados, ex.: "/tmp") servidos em RAM.
    tmpfs: Vec<String>,
    /// Temp FS, pela chave do caminho do convidado normalizado.
    ram: Espaco,
    cwd: String,
    /// Raiz do `chroot`, como caminho do convidado sem a barra final ("" = sem chroot). Os
    /// caminhos que circulam por dentro são sempre os completos; só o convidado os vê sem ela.
    jail: String,
    umask: u32,
    /// Descritores com FD_CLOEXEC: fechados no execve.
    cloexec: BTreeSet<usize>,
}

static TABLE: Mutex<Option<Table>> = Mutex::new(None);

fn nova_tabela(root: PathBuf, tmpfs: &[String]) -> Table {
    let tmpfs: Vec<String> = tmpfs.iter().filter_map(|p| norm(p)).collect();
    let ram = Espaco::novo();
    for p in &tmpfs {
        ram.insert(p.clone(), RamEntry::Dir(RamNode::novo(S_IFDIR | 0o1777)));
    }
    Table {
        root,
        fds: vec![Some(Fd::Stdin), Some(Fd::Stdout), Some(Fd::Stderr)],
        tmpfs,
        ram,
        cwd: "/".to_string(),
        jail: String::new(),
        umask: 0o022,
        cloexec: BTreeSet::new(),
    }
}

/// Inicializa a tabela com stdin/stdout/stderr, a raiz do convidado e os prefixos em RAM.
pub fn init(root: PathBuf, tmpfs: &[String]) {
    // Com tudo em RAM não há arquivo do disco na raiz: nada de permissões a carregar.
    if !tmpfs.iter().any(|p| p == "/") {
        permissoes::registra_raiz(&root);
    }
    *TABLE.lock().expect("mutex de arquivos envenenado") = Some(nova_tabela(root, tmpfs));
}

/// Prefixos em RAM vindos de ELFO_TMPFS (separados por vírgula). Ausente = tudo no disco.
pub fn tmpfs_from_env() -> Vec<String> {
    std::env::var("ELFO_TMPFS")
        .map(|v| {
            v.split(',')
                .map(str::to_string)
                .filter(|p| !p.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Caminho do convidado normalizado ("/a/b"), sem "." e barras repetidas.
/// Devolve None se houver ".." (quem resolve ".." é `ops`).
fn norm(guest: &str) -> Option<String> {
    let mut out = String::new();
    for comp in guest.split('/') {
        match comp {
            "" | "." => {}
            ".." => return None,
            nome => {
                out.push('/');
                out.push_str(nome);
            }
        }
    }
    if out.is_empty() {
        out.push('/');
    }
    Some(out)
}

impl Table {
    /// O caminho como o convidado o vê: sem a raiz do `chroot`.
    fn fora_da_raiz(&self, global: &str) -> String {
        if self.jail.is_empty() {
            return global.to_string();
        }
        match global.strip_prefix(self.jail.as_str()) {
            Some("") => "/".to_string(),
            Some(resto) if resto.starts_with('/') => resto.to_string(),
            // Fora da raiz (o diretório corrente de antes do chroot): como o Linux mostra.
            _ if global.starts_with('/') => format!("(unreachable){global}"),
            _ => global.to_string(),
        }
    }
}

/// Um volume: pasta do host montada num caminho do convidado (degrau 7).
pub struct Volume {
    pub guest: String,
    pub host: PathBuf,
    pub somente_leitura: bool,
    /// Cache de escrita do volume (extensão Elfo), se pedido.
    pub cache: Option<Arc<cache::Cache>>,
}

static VOLUMES: std::sync::OnceLock<Vec<Volume>> = std::sync::OnceLock::new();

/// Registra os volumes da execução. Cada ponto de montagem vira um diretório no espaço de
/// nomes em RAM, para aparecer na listagem do pai. Só vale uma vez por processo.
pub fn monta_volumes(volumes: Vec<Volume>) -> Result<(), String> {
    let mut vs = Vec::new();
    for v in volumes {
        let guest =
            norm(&v.guest).ok_or_else(|| format!("volume {}: caminho invalido", v.guest))?;
        if guest == "/" {
            return Err("volume em / nao e suportado".to_string());
        }
        crate::hostfs::create_dir_all(&v.host)
            .map_err(|e| format!("volume {guest}: {}: {e}", v.host.display()))?;
        permissoes::registra_raiz(&v.host);
        with(|t| {
            let mut acc = String::new();
            for comp in guest.split('/').filter(|c| !c.is_empty()) {
                acc.push('/');
                acc.push_str(comp);
                if !t.ram.contains_key(&acc) {
                    t.ram
                        .insert(acc.clone(), RamEntry::Dir(RamNode::novo(S_IFDIR | 0o755)));
                }
            }
        });
        vs.push(Volume { guest, ..v });
    }
    cache::registra(vs.iter().filter_map(|v| v.cache.clone()).collect());
    VOLUMES
        .set(vs)
        .map_err(|_| "volumes ja montados".to_string())
}

/// Volume que contém `guest` (o de caminho mais longo) e o resto do caminho dentro dele.
fn volume_de(guest: &str) -> Option<(&'static Volume, String)> {
    let key = norm(guest)?;
    VOLUMES
        .get()?
        .iter()
        .filter(|v| {
            key == v.guest
                || (key.starts_with(v.guest.as_str())
                    && key.as_bytes().get(v.guest.len()) == Some(&b'/'))
        })
        .max_by_key(|v| v.guest.len())
        .map(|v| (v, key[v.guest.len()..].to_string()))
}

/// O caminho está num volume montado como somente leitura?
fn volume_ro(guest: &str) -> bool {
    volume_de(guest).is_some_and(|(v, _)| v.somente_leitura)
}

/// Chave em RAM se `guest` está em um prefixo configurado; None se é do disco.
fn ram_key(t: &Table, guest: &str) -> Option<String> {
    let key = norm(guest)?;
    if volume_de(&key).is_some() {
        return None;
    }
    let inside = t.tmpfs.iter().any(|pre| {
        pre == "/"
            || key == *pre
            || (key.starts_with(pre.as_str()) && key.as_bytes().get(pre.len()) == Some(&b'/'))
    });
    inside.then_some(key)
}

fn ram_is_dir(t: &Table, key: &str) -> bool {
    matches!(t.ram.get(key), Some(RamEntry::Dir(_)))
}

/// Entradas diretas de um diretório em RAM.
fn ram_list(t: &Table, key: &str) -> Vec<(String, u8)> {
    let prefix = format!("{}/", key.trim_end_matches('/'));
    let mut entries = pontos();
    for k in t.ram.caminhos(&prefix) {
        let nome = &k[prefix.len()..];
        if nome.is_empty() || nome.contains('/') {
            continue;
        }
        let tipo = match t.ram.get(&k) {
            Some(RamEntry::File(_)) => DT_REG,
            Some(RamEntry::Dir(_)) => DT_DIR,
            Some(RamEntry::Link(..)) => DT_LNK,
            None => continue,
        };
        entries.push((nome.to_string(), tipo));
    }
    entries
}

fn pontos() -> Vec<(String, u8)> {
    vec![(".".to_string(), DT_DIR), ("..".to_string(), DT_DIR)]
}

fn with<T>(f: impl FnOnce(&mut Table) -> T) -> T {
    let mut g = TABLE.lock().expect("mutex de arquivos envenenado");
    let t = g.as_mut().expect("files::init nao foi chamado");
    sobre::entrada(t);
    f(t)
}

fn nome_host(nome: &str) -> String {
    nome.chars()
        .map(|c| {
            if PROIBIDOS.contains(&c) {
                char::from_u32(0xF000 + c as u32).unwrap_or(c)
            } else {
                c
            }
        })
        .collect()
}

fn nome_do_host(nome: &str) -> String {
    nome.chars()
        .map(|c| {
            let baixo = (c as u32).checked_sub(0xF000).and_then(char::from_u32);
            baixo.filter(|b| PROIBIDOS.contains(b)).unwrap_or(c)
        })
        .collect()
}

/// Converte um caminho do convidado, já sem "..", em caminho do Windows dentro da raiz.
pub fn resolve(root: &Path, guest: &str) -> Result<PathBuf, i64> {
    let out = match volume_de(guest) {
        Some((v, resto)) => junta(v.host.clone(), &resto)?,
        None => junta(root.to_path_buf(), guest)?,
    };
    // O arquivo novo que só existe na RAM precisa estar no disco antes de olhar o caminho.
    sobre::antes(&out)?;
    // O que o cache de volume ainda não gravou precisa estar no disco antes de olhar o caminho.
    if let Err(c) = cache::antes_de_caminho(&out) {
        return Err(io_errno(&io::Error::from_raw_os_error(c)));
    }
    Ok(out)
}

fn junta(mut out: PathBuf, resto: &str) -> Result<PathBuf, i64> {
    for comp in resto.split('/') {
        match comp {
            "" | "." => {}
            ".." => return Err(-EACCES),
            nome => out.push(nome_host(nome)),
        }
    }
    Ok(out)
}

/// Cache de escrita do volume que contém o arquivo `guest`, com o caminho dele no host.
fn cache_de(guest: &str) -> Option<(&'static Arc<cache::Cache>, PathBuf)> {
    if !cache::ativo() {
        return None;
    }
    let (v, resto) = volume_de(guest)?;
    let c = v.cache.as_ref()?;
    Some((c, junta(v.host.clone(), &resto).ok()?))
}

/// Grava pelo cache do volume, se o arquivo estiver num. `None`: grava direto.
fn escreve_no_cache(
    f: &File,
    guest: &str,
    append: bool,
    off: Option<u64>,
    data: &[u8],
) -> Option<io::Result<usize>> {
    let (c, host) = cache_de(guest)?;
    c.escreve(&host, f, append, off, data).transpose()
}

/// Antes de olhar os dados do arquivo `guest` no disco (leitura, tamanho, mapeamento...).
fn cache_drena(guest: &str) -> Result<(), i64> {
    match cache_de(guest) {
        Some((c, host)) => c
            .antes_de(&host)
            .map_err(|e| io_errno(&io::Error::from_raw_os_error(e))),
        None => Ok(()),
    }
}

/// O arquivo vai ser mapeado: dali em diante grava direto, para o mapeamento ver tudo.
fn cache_solta(guest: &str) -> Result<(), i64> {
    if let Some((c, host)) = cache_de(guest) {
        c.solta(&host);
    }
    Ok(())
}

/// Nome de um arquivo do host como o convidado o vê (desfaz a troca dos caracteres do Windows).
pub fn nome_no_convidado(host: &str) -> String {
    nome_do_host(host)
}

/// Modo (com o tipo) e, se for link simbólico, o alvo de um caminho do host. Serve ao build.
pub fn info_do_host(path: &Path) -> io::Result<(u32, Option<String>)> {
    let st = disco::stat(path)?;
    let alvo = if st.mode & S_IFMT == S_IFLNK {
        Some(disco::le_link(path)?)
    } else {
        None
    };
    Ok((st.mode, alvo))
}

/// A camada em RAM inteira (menos /dev e /proc), para o `build` guardar o que um `RUN` fez.
pub fn despeja() -> Vec<crate::imagem::No> {
    with(|t| {
        let mut nos = Vec::new();
        for c in t.ram.caminhos("/") {
            if c == "/"
                || c == "/dev"
                || c == "/proc"
                || c.starts_with("/dev/")
                || c.starts_with("/proc/")
            {
                continue;
            }
            let Some(e) = t.ram.get(&c) else { continue };
            let no = e.no();
            let st = no.meta.stat(no.size());
            let dados = match &e {
                RamEntry::File(n) => {
                    let mut v = vec![0u8; n.size() as usize];
                    let lido = n.read_at(0, &mut v);
                    v.truncate(lido);
                    v
                }
                RamEntry::Link(_, alvo) => alvo.clone().into_bytes(),
                RamEntry::Dir(_) => Vec::new(),
            };
            nos.push(crate::imagem::No {
                caminho: c,
                mode: st.mode,
                uid: st.uid,
                gid: st.gid,
                dados,
            });
        }
        nos
    })
}

/// Põe uma entrada no espaço de nomes em RAM (a camada da imagem). Os pais já existem.
pub fn semeia(
    caminho: &str,
    mode: u32,
    uid: u32,
    gid: u32,
    dados: &[u8],
    alvo: Option<&str>,
) -> Result<(), String> {
    let key = norm(caminho).ok_or_else(|| format!("caminho invalido na imagem: {caminho}"))?;
    let no = RamNode::novo(mode);
    no.meta.muda(|a| {
        a.uid = uid;
        a.gid = gid;
    });
    let entrada = match mode & S_IFMT {
        S_IFDIR => RamEntry::Dir(no),
        S_IFLNK => {
            let alvo = alvo.unwrap_or("");
            no.define_alvo(alvo);
            RamEntry::Link(no, alvo.to_string())
        }
        _ => {
            if !dados.is_empty() {
                no.write_at(0, dados)
                    .map_err(|e| format!("{caminho}: errno {}", -e))?;
            }
            RamEntry::File(no)
        }
    };
    with(|t| t.ram.insert(key, entrada));
    Ok(())
}

fn io_errno(e: &io::Error) -> i64 {
    // Códigos do Windows que `ErrorKind` não separa.
    let codigo = match e.raw_os_error() {
        Some(17) => Some(EXDEV),
        Some(32 | 33 | 1224) => Some(EBUSY),
        Some(39 | 112) => Some(ENOSPC),
        Some(123) => Some(ENOENT),
        Some(145) => Some(ENOTEMPTY),
        Some(206) => Some(ENAMETOOLONG),
        Some(267) => Some(ENOTDIR),
        // Reparse point que o Windows não segue (link simbólico no meio do caminho).
        Some(1920 | 1921) => Some(ELOOP),
        Some(1314) => Some(EPERM),
        _ => None,
    };
    -codigo.unwrap_or(match e.kind() {
        io::ErrorKind::NotFound => ENOENT,
        io::ErrorKind::PermissionDenied => EACCES,
        io::ErrorKind::AlreadyExists => EEXIST,
        io::ErrorKind::Unsupported => EOPNOTSUPP,
        _ => EINVAL,
    })
}

/// true se o caminho do convidado está em /proc (virtual).
fn is_proc(guest: &str) -> bool {
    guest == "/proc" || guest.starts_with("/proc/")
}

/// Identidade estável de um arquivo (st_ino): hash FNV-1a do caminho no host, sem zero.
/// O musl compara st_dev/st_ino para não carregar duas vezes a mesma biblioteca.
pub fn ident(path: &Path) -> u64 {
    let s = path.to_string_lossy().to_lowercase();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h | 1
}

/// Metadados de /dev e dos dispositivos simulados.
fn dev_stat(guest: &str) -> Option<Stat> {
    if guest == "/dev" {
        return Some(Stat::simples(
            S_IFDIR | 0o755,
            4096,
            ident(Path::new(guest)),
        ));
    }
    let nome = guest.strip_prefix("/dev/")?;
    let &(_, _, rdev) = DISPOSITIVOS.iter().find(|d| d.0 == nome)?;
    let mut s = Stat::simples(S_IFCHR | 0o666, 0, ident(Path::new(guest)));
    s.rdev = rdev;
    Some(s)
}

fn abre_dispositivo(guest: &str, flags: u64) -> Option<i64> {
    let entrada = if guest == "/dev" {
        if flags & O_ACCMODE != 0 {
            return Some(-EISDIR);
        }
        let mut entries = pontos();
        entries.extend(DISPOSITIVOS.iter().map(|d| (d.0.to_string(), DT_CHR)));
        Fd::Dir {
            marca: travas::Marca::nome(guest),
            entries,
            pos: 0,
            name: guest.to_string(),
        }
    } else {
        let nome = guest.strip_prefix("/dev/")?;
        match nome {
            "stdin" => return Some(dup(0, 0)),
            "stdout" => return Some(dup(1, 0)),
            "stderr" => return Some(dup(2, 0)),
            _ => {}
        }
        let &(_, dev, _) = DISPOSITIVOS.iter().find(|d| d.0 == nome)?;
        if flags & O_DIRECTORY != 0 {
            return Some(-ENOTDIR);
        }
        Fd::Dev {
            dev,
            name: guest.to_string(),
        }
    };
    Some(with(|t| install(&mut t.fds, entrada)))
}

/// true se `fd` é /dev/zero (mmap dele é memória anônima).
pub fn is_zero(fd: u64) -> bool {
    with_fd(fd, |e| matches!(e, Fd::Dev { dev: Dev::Zero, .. })).unwrap_or(false)
}

/// open com o modo padrão de criação (0666).
pub fn open(guest: &str, flags: u64) -> i64 {
    open_mode(guest, flags, 0o666)
}

/// openat(dirfd, path, flags, mode).
pub fn open_at(dirfd: u64, path: &str, flags: u64, mode: u32) -> i64 {
    let exclusivo = flags & O_CREAT != 0 && flags & O_EXCL != 0;
    let segue = flags & O_NOFOLLOW == 0 && !exclusivo;
    let fd = ops::com_caminho(dirfd, path, segue, |g| match open_mode(g, flags, mode) {
        r if r < 0 => Err(r),
        r => Ok(r),
    })
    .unwrap_or_else(|e| e);
    if fd >= 0 && flags & O_CLOEXEC != 0 {
        marca_cloexec(fd as u64, true);
    }
    fd
}

/// open de um caminho absoluto já resolvido: arquivo, diretório (só leitura), dispositivo ou
/// arquivo de /proc.
fn open_mode(guest: &str, flags: u64, mode: u32) -> i64 {
    if !inotify::ativo() {
        return abre_caminho(guest, flags, mode);
    }
    let existia = flags & O_CREAT == 0 || ops::stat_guest(guest).is_ok();
    let r = abre_caminho(guest, flags, mode);
    if r >= 0 {
        if !existia {
            inotify::evento(inotify::IN_CREATE, guest, false);
        }
        vigia_fd(r as u64, inotify::IN_OPEN);
    }
    r
}

fn abre_caminho(guest: &str, flags: u64, mode: u32) -> i64 {
    if (flags & O_ACCMODE != 0 || flags & (O_CREAT | O_TRUNC) != 0) && volume_ro(guest) {
        return -EROFS;
    }
    if is_proc(guest) {
        return open_proc(guest, flags);
    }
    if let Some(r) = abre_dispositivo(guest, flags) {
        return r;
    }
    if !crate::cred::raiz()
        && let Err(e) = crate::cred::abre(guest, flags, || ops::stat_guest(guest).ok())
    {
        return e;
    }
    // Um FIFO espera a outra ponta fora da tabela.
    let mut fifo = None;
    let r = with(|t| {
        let perm = mode & 0o7777 & !t.umask;
        if let Some(key) = ram_key(t, guest) {
            return open_ram(t, &key, flags, perm, &mut fifo);
        }
        if let Some(r) = sobre::abre(t, guest, flags, perm) {
            return r;
        }
        let path = match resolve(&t.root, guest) {
            Ok(p) => p,
            Err(e) => return e,
        };
        // O link nativo do Windows seria seguido pela abertura; o Linux recusa com ELOOP.
        if flags & O_NOFOLLOW != 0 && disco::stat(&path).is_ok_and(|s| s.mode & S_IFMT == S_IFLNK) {
            return -ELOOP;
        }
        match abre_disco(&path, flags, perm) {
            Ok(f) => {
                if flags & O_DIRECTORY != 0 {
                    return -ENOTDIR;
                }
                let acc = flags & O_ACCMODE;
                // Um handle só de escrita não deixa ler os atributos: aí se consulta pelo caminho.
                if let Ok(st) = disco::stat_handle(&f).or_else(|_| disco::stat(&path))
                    && st.mode & S_IFMT == S_IFIFO
                {
                    drop(f);
                    return abre_fifo(t, st.ino, None, guest, flags, &mut fifo);
                }
                let name = nome_guest(guest);
                install(
                    &mut t.fds,
                    Fd::File {
                        marca: travas::Marca::disco(&f),
                        f,
                        name,
                        append: flags & O_APPEND != 0,
                        readable: acc != O_WRONLY,
                        writable: acc != 0,
                    },
                )
            }
            // Diretório não abre como arquivo no Windows: só se consulta is_dir após a falha,
            // para não pagar um stat extra em cada open de arquivo comum.
            Err(_) if crate::hostfs::eh_dir(&path) => {
                if flags & O_ACCMODE != 0 || flags & O_CREAT != 0 {
                    return -EISDIR;
                }
                match list_dir(t, guest, &path) {
                    Ok(entries) => install(
                        &mut t.fds,
                        Fd::Dir {
                            marca: travas::Marca::nome(&nome_guest(guest)),
                            entries,
                            pos: 0,
                            name: nome_guest(guest),
                        },
                    ),
                    Err(e) => io_errno(&e),
                }
            }
            Err(e) => io_errno(&e),
        }
    });
    if let Some((o, gens)) = fifo
        && r >= 0
        && let Err(e) = o.espera_encontro(gens)
    {
        close(r as u64);
        return e;
    }
    match etc::gerado(guest) {
        Some(data) if r == -crate::sys::errno::ENOENT && flags & O_ACCMODE == 0 => with(|t| {
            install(
                &mut t.fds,
                Fd::Mem {
                    data,
                    pos: 0,
                    name: nome_guest(guest),
                },
            )
        }),
        _ => r,
    }
}

/// Abre um arquivo do disco; o que for criado recebe o modo pedido.
fn abre_disco(path: &Path, flags: u64, perm: u32) -> io::Result<File> {
    let acc = flags & O_ACCMODE;
    if flags & O_CREAT != 0 {
        match disco::cria_novo(path) {
            Ok(f) => {
                let _ = if crate::cred::raiz() {
                    disco::grava_modo(path, &f, S_IFREG | perm)
                } else {
                    disco::grava_atributos(
                        path,
                        &f,
                        S_IFREG | perm,
                        crate::cred::euid(),
                        crate::cred::egid(),
                    )
                };
                if acc == O_WRONLY && flags & O_APPEND == 0 {
                    return Ok(f);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && flags & O_EXCL == 0 => {}
            Err(e) => return Err(e),
        }
    }
    if acc != 0 && flags & O_TRUNC != 0 && flags & O_APPEND != 0 {
        // A biblioteca padrão não aceita append com truncate numa só abertura.
        crate::mm::com_disco_solto(|| OpenOptions::new().write(true).truncate(true).open(path))?;
    }
    let mut o = OpenOptions::new();
    o.read(acc != O_WRONLY);
    if acc != 0 {
        if flags & O_APPEND != 0 {
            o.append(true);
        } else {
            o.write(true).truncate(flags & O_TRUNC != 0);
        }
    }
    crate::mm::com_disco_solto(|| o.open(path))
}

/// Abertura de um caminho em RAM (ver `ram_key`).
/// Instala o descritor de um FIFO; quem chama espera a outra ponta depois de soltar a tabela.
fn abre_fifo(
    t: &mut Table,
    chave: u64,
    no: Option<Node>,
    nome: &str,
    flags: u64,
    espera: &mut Option<(Arc<Objeto>, [u64; 2])>,
) -> i64 {
    match Objeto::fifo(
        chave,
        no,
        nome.to_string(),
        flags & O_ACCMODE,
        flags & O_NONBLOCK != 0,
    ) {
        Ok((o, gens)) => {
            *espera = Some((Arc::clone(&o), gens));
            install(&mut t.fds, Fd::Objeto(o))
        }
        Err(e) => e,
    }
}

fn open_ram(
    t: &mut Table,
    key: &str,
    flags: u64,
    perm: u32,
    fifo: &mut Option<(Arc<Objeto>, [u64; 2])>,
) -> i64 {
    let acc = flags & O_ACCMODE;
    let writing = acc != 0;
    let node = match t.ram.get(key) {
        Some(e) => {
            if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
                return -EEXIST;
            }
            match e {
                RamEntry::Link(..) => return -ELOOP,
                RamEntry::Dir(_) => {
                    if writing || flags & O_CREAT != 0 {
                        return -EISDIR;
                    }
                    let entries = ram_list(t, key);
                    return install(
                        &mut t.fds,
                        Fd::Dir {
                            marca: travas::Marca::nome(key),
                            entries,
                            pos: 0,
                            name: key.to_string(),
                        },
                    );
                }
                RamEntry::File(n) => n,
            }
        }
        None => {
            if let Err(e) = ops::exige_pai(t, key) {
                return e;
            }
            if flags & O_CREAT == 0 {
                return -ENOENT;
            }
            let n: Node = RamNode::new();
            n.meta.muda(|a| a.mode = S_IFREG | perm);
            t.ram
                .insert(key.to_string(), RamEntry::File(Arc::clone(&n)));
            n
        }
    };
    if flags & O_DIRECTORY != 0 {
        return -ENOTDIR;
    }
    if node.meta.stat(0).mode & S_IFMT == S_IFIFO {
        return abre_fifo(t, node.meta.ino, Some(Arc::clone(&node)), key, flags, fifo);
    }
    if writing
        && flags & O_TRUNC != 0
        && let Err(e) = node.set_len(0)
    {
        return e;
    }
    install(
        &mut t.fds,
        Fd::Ram {
            marca: travas::Marca::ram(node.meta.ino),
            node,
            pos: Cursor::new(),
            readable: acc != O_WRONLY,
            writable: writing,
            append: flags & O_APPEND != 0,
            name: key.to_string(),
        },
    )
}

/// Lê de um arquivo em RAM a partir de `*pos` e avança o cursor.
fn ram_read(node: &Node, pos: &Cursor, buf: &mut [u8]) -> i64 {
    let mut p = pos.lock().expect("sem erro");
    let n = node.read_at(*p, buf);
    *p += n as u64;
    n as i64
}

/// Lista um diretório do disco com "." e ".." primeiro (como o Linux), depois por nome. Os
/// pontos de montagem virtuais aparecem mesmo que não existam no disco.
fn list_dir(t: &Table, guest: &str, path: &Path) -> io::Result<Vec<(String, u8)>> {
    // Os arquivos novos que só existem na RAM precisam aparecer.
    sobre::antes_dir(path).map_err(|_| io::Error::other("camada sobreposta"))?;
    let mut names = BTreeMap::new();
    for e in crate::hostfs::read_dir(path)? {
        if cache::oculta(path, &e.nome.to_string_lossy()) {
            continue;
        }
        let tipo = if e.link {
            DT_LNK
        } else if e.dir {
            DT_DIR
        } else {
            DT_REG
        };
        names.insert(nome_do_host(&e.nome.to_string_lossy()), tipo);
    }
    let pai = nome_guest(guest);
    let montagens = t.tmpfs.iter().map(String::as_str).chain(["/dev", "/proc"]);
    for m in montagens {
        if let Some((dir, nome)) = m.rsplit_once('/')
            && !nome.is_empty()
            && (if dir.is_empty() { "/" } else { dir }) == pai
        {
            names.insert(nome.to_string(), DT_DIR);
        }
    }
    let mut entries = pontos();
    entries.extend(names);
    Ok(entries)
}

/// Põe `entry` no menor descritor livre (ou no fim da tabela, até MAX_FDS).
fn install(fds: &mut Vec<Option<Fd>>, entry: Fd) -> i64 {
    if let Some(i) = fds.iter().position(Option::is_none) {
        fds[i] = Some(entry);
        return i as i64;
    }
    if fds.len() < MAX_FDS {
        fds.push(Some(entry));
        return (fds.len() - 1) as i64;
    }
    -EMFILE
}

/// getdents64: escreve registros linux_dirent64 a partir da posição do descritor.
pub fn getdents64(fd: u64, buf: &mut [u8]) -> i64 {
    with_fd(fd, |entry| match entry {
        Fd::Dir { entries, pos, .. } => {
            let mut off = 0usize;
            while *pos < entries.len() {
                let (name, tipo) = &entries[*pos];
                let reclen = (19 + name.len() + 1 + 7) & !7;
                if off + reclen > buf.len() {
                    // Nem o primeiro registro coube.
                    if off == 0 {
                        return -EINVAL;
                    }
                    break;
                }
                let rec = &mut buf[off..off + reclen];
                rec.fill(0);
                rec[0..8].copy_from_slice(&((*pos + 1) as u64).to_le_bytes()); // d_ino
                rec[8..16].copy_from_slice(&((*pos + 1) as i64).to_le_bytes()); // d_off
                rec[16..18].copy_from_slice(&(reclen as u16).to_le_bytes());
                rec[18] = *tipo;
                rec[19..19 + name.len()].copy_from_slice(name.as_bytes());
                off += reclen;
                *pos += 1;
            }
            off as i64
        }
        _ => -ENOTDIR,
    })
    .unwrap_or_else(|e| e)
}

/// Avisa o inotify de `bits` sobre o arquivo ou diretório aberto em `fd`.
fn vigia_fd(fd: u64, bits: u32) {
    if !inotify::ativo() {
        return;
    }
    let alvo = with_fd(fd, |e| match e {
        Fd::File { name, .. } | Fd::Ram { name, .. } => Some((name.clone(), false)),
        Fd::Dir { name, .. } => Some((name.clone(), true)),
        _ => None,
    });
    if let Ok(Some((nome, dir))) = alvo {
        inotify::evento(bits, &nome, dir);
    }
}

pub fn close(fd: u64) -> i64 {
    if inotify::ativo() {
        let bits = with_fd(fd, |e| match e {
            Fd::File { writable, .. } | Fd::Ram { writable, .. } => Some(if *writable {
                inotify::IN_CLOSE_WRITE
            } else {
                inotify::IN_CLOSE_NOWRITE
            }),
            Fd::Dir { .. } => Some(inotify::IN_CLOSE_NOWRITE),
            _ => None,
        });
        if let Ok(Some(bits)) = bits {
            vigia_fd(fd, bits);
        }
    }
    with(|t| match t.fds.get_mut(fd as usize) {
        Some(slot @ Some(_)) => {
            *slot = None;
            t.cloexec.remove(&(fd as usize));
            espera::esquece(t, fd);
            0
        }
        _ => -EBADF,
    })
}

/// Conteúdo inteiro de um arquivo do convidado.
pub fn le_tudo(dirfd: u64, path: &str) -> Result<Vec<u8>, i64> {
    let fd = open_at(dirfd, path, 0, 0);
    if fd < 0 {
        return Err(fd);
    }
    let mut tudo = Vec::new();
    let mut bloco = vec![0; 1 << 20];
    let r = loop {
        match read(fd as u64, &mut bloco) {
            0 => break Ok(()),
            n if n < 0 => break Err(n),
            n => tudo.extend_from_slice(&bloco[..n as usize]),
        }
    };
    close(fd as u64);
    r.map(|()| tudo)
}

/// FD_CLOEXEC do descritor.
pub fn cloexec(fd: u64) -> Result<bool, i64> {
    with(|t| match t.fds.get(fd as usize) {
        Some(Some(_)) => Ok(t.cloexec.contains(&(fd as usize))),
        _ => Err(-EBADF),
    })
}

pub fn marca_cloexec(fd: u64, sim: bool) {
    with(|t| {
        if sim {
            t.cloexec.insert(fd as usize);
        } else {
            t.cloexec.remove(&(fd as usize));
        }
    });
}

/// execve: fecha o que tem FD_CLOEXEC.
pub fn fecha_no_exec() {
    with(|t| {
        for i in std::mem::take(&mut t.cloexec) {
            if let Some(slot) = t.fds.get_mut(i) {
                *slot = None;
            }
        }
    });
}

/// FIONREAD: bytes que uma leitura entrega sem esperar (pipes e sockets).
pub fn disponivel(fd: u64) -> Result<u32, i64> {
    if let Some(s) = soquete(fd) {
        return s.disponivel();
    }
    if let Some(n) = objeto(fd).and_then(|o| o.bytes_a_ler()) {
        return Ok(n as u32);
    }
    with_fd(fd, |entry| match entry {
        Fd::Pipe { f, .. } => Ok(pipe::disponivel(
            std::os::windows::io::AsRawHandle::as_raw_handle(&**f),
        )
        .unwrap_or(0)),
        _ => Err(-crate::sys::errno::ENOTTY),
    })?
}

/// F_SETFL: só O_APPEND e O_NONBLOCK mudam depois de aberto.
pub fn setfl(fd: u64, flags: u64) -> i64 {
    with_fd(fd, |entry| match entry {
        Fd::Pipe { sem_espera, .. } | Fd::Sinais(_, sem_espera) => {
            sem_espera.store(flags & O_NONBLOCK != 0, Ordering::Relaxed);
        }
        Fd::Soquete(s) => s
            .sem_espera
            .store(flags & O_NONBLOCK != 0, Ordering::Relaxed),
        Fd::Ram { append, .. } => *append = flags & O_APPEND != 0,
        Fd::Objeto(o) => o
            .sem_espera
            .store(flags & O_NONBLOCK != 0, Ordering::Relaxed),
        _ => {}
    })
    .map_or_else(|e| e, |()| 0)
}

/// Executa `f` sobre o descritor `fd`. Erro -EBADF se o descritor não existir.
pub fn with_fd<T>(fd: u64, f: impl FnOnce(&mut Fd) -> T) -> Result<T, i64> {
    with(|t| match t.fds.get_mut(fd as usize) {
        Some(Some(entry)) => Ok(f(entry)),
        _ => Err(-EBADF),
    })
}

/// O socket de `fd`, se for um. Quem o usa não segura a tabela de descritores enquanto espera.
pub fn soquete(fd: u64) -> Option<Arc<soquete::Soquete>> {
    with_fd(fd, |entry| match entry {
        Fd::Soquete(s) => Some(Arc::clone(s)),
        _ => None,
    })
    .ok()
    .flatten()
}

pub fn instala_soquete(s: Arc<soquete::Soquete>, cloexec: bool) -> i64 {
    with(|t| {
        let fd = install(&mut t.fds, Fd::Soquete(s));
        if fd >= 0 {
            if cloexec {
                t.cloexec.insert(fd as usize);
            } else {
                t.cloexec.remove(&(fd as usize));
            }
        }
        fd
    })
}

/// Na saída do processo: fecha os sockets, para o outro lado ver o fim e não uma queda.
pub fn fecha_soquetes() {
    passa::encerra();
    with(|t| {
        for slot in &mut t.fds {
            if matches!(slot, Some(Fd::Soquete(_))) {
                *slot = None;
            }
        }
    });
}

enum Ponta {
    Entrada,
    /// Arquivo do pipe, ponta de escrita, O_NONBLOCK.
    Pipe(Arc<File>, bool, bool),
}

fn ponta_de_pipe(fd: u64) -> Option<Ponta> {
    with_fd(fd, |entry| match entry {
        Fd::Stdin => Some(Ponta::Entrada),
        Fd::Pipe {
            f,
            escrita,
            sem_espera,
            ..
        } => Some(Ponta::Pipe(
            Arc::clone(f),
            *escrita,
            sem_espera.load(Ordering::Relaxed),
        )),
        _ => None,
    })
    .ok()
    .flatten()
}

/// No filho do fork só restam as referências da tabela: as que outras threads tinham em uso
/// deixariam o pipe ou socket aberto para sempre.
pub fn no_filho() {
    fn acerta<T>(refs: Vec<&Arc<T>>) {
        let mut vistas: Vec<*const T> = Vec::new();
        for r in &refs {
            let p = Arc::as_ptr(r);
            if vistas.contains(&p) {
                continue;
            }
            vistas.push(p);
            let na_tabela = refs.iter().filter(|x| Arc::as_ptr(x) == p).count();
            for _ in na_tabela..Arc::strong_count(r) {
                // SAFETY: referência de uma thread que não existe neste processo; as da
                // tabela continuam contadas.
                unsafe { Arc::decrement_strong_count(p) };
            }
        }
    }
    with(|t| {
        let pipes = t.fds.iter().filter_map(|e| match e {
            Some(Fd::Pipe { f, .. }) => Some(f),
            _ => None,
        });
        acerta(pipes.collect());
        let soquetes = t.fds.iter().filter_map(|e| match e {
            Some(Fd::Soquete(s)) => Some(s),
            _ => None,
        });
        acerta(soquetes.collect());
    });
}

/// `SCM_RIGHTS`: o próximo envio desta thread leva os descritores `fds`.
pub fn anexa_descritores(fds: &[u64]) -> Result<(), i64> {
    with(|t| {
        // O outro processo só alcança o que está no disco.
        sobre::tudo_na_tabela(t);
        let entradas: Vec<&Fd> = fds
            .iter()
            .map(|&fd| {
                t.fds
                    .get(fd as usize)
                    .and_then(Option::as_ref)
                    .ok_or(-EBADF)
            })
            .collect::<Result<_, _>>()?;
        passa::anexa(passa::empacota(&entradas)?);
        Ok(())
    })
}

/// Instala o que as leituras desta thread alcançaram, até `cabem` descritores; o resto é fechado,
/// como no Linux. Devolve os números e se algum ficou de fora.
pub fn instala_recebidos(cabem: usize, cloexec: bool) -> (Vec<u64>, bool) {
    let mut novos = Vec::new();
    let mut cortado = false;
    for entry in passa::colhe() {
        let fd = if novos.len() < cabem {
            instala_com(entry, cloexec)
        } else {
            drop(entry);
            -1
        };
        match u64::try_from(fd) {
            Ok(fd) => novos.push(fd),
            Err(_) => cortado = true,
        }
    }
    (novos, cortado)
}

/// Uma leitura sem lugar para descritores fecha os que vieram.
pub fn descarta_recebidos() {
    drop(passa::colhe());
}

/// O eventfd, timerfd ou pidfd de `fd`, se for um.
pub fn objeto(fd: u64) -> Option<Arc<Objeto>> {
    with_fd(fd, |e| match e {
        Fd::Objeto(o) => Some(Arc::clone(o)),
        _ => None,
    })
    .ok()
    .flatten()
}

pub fn instala_objeto(o: Arc<Objeto>, cloexec: bool) -> i64 {
    instala_com(Fd::Objeto(o), cloexec)
}

fn instala_com(entry: Fd, cloexec: bool) -> i64 {
    with(|t| {
        let fd = install(&mut t.fds, entry);
        if fd >= 0 {
            if cloexec {
                t.cloexec.insert(fd as usize);
            } else {
                t.cloexec.remove(&(fd as usize));
            }
        }
        fd
    })
}

/// memfd_create: um arquivo em RAM sem nome.
pub fn memfd(nome: &str, cloexec: bool, selavel: bool) -> i64 {
    let node = RamNode::new();
    node.meta.muda(|a| a.mode = S_IFREG | 0o777);
    if selavel {
        node.define_selos(0);
    }
    let entry = Fd::Ram {
        marca: travas::Marca::ram(node.meta.ino),
        node,
        pos: Cursor::new(),
        readable: true,
        writable: true,
        append: false,
        name: format!("/memfd:{nome} (deleted)"),
    };
    instala_com(entry, cloexec)
}

/// fcntl F_ADD_SEALS e F_GET_SEALS: só em arquivo em RAM.
pub fn selos(fd: u64, novos: Option<u64>) -> i64 {
    const SELAR: u32 = 1;
    with_fd(fd, |e| {
        let Fd::Ram { node, writable, .. } = e else {
            return -EINVAL;
        };
        let atuais = node.selos();
        let Some(novos) = novos else {
            return i64::from(atuais);
        };
        if novos & !0x1f != 0 {
            return -EINVAL;
        }
        if !*writable || atuais & SELAR != 0 {
            return -EPERM;
        }
        node.define_selos(atuais | novos as u32);
        0
    })
    .unwrap_or_else(|e| e)
}

/// signalfd/signalfd4(fd, máscara, flags): `fd` -1 cria, senão troca a máscara.
pub fn signalfd(fd: u64, mascara: u64, flags: u64) -> i64 {
    if flags & !(O_NONBLOCK | O_CLOEXEC) != 0 {
        return -EINVAL;
    }
    // SAFETY: sigset_t de 8 bytes do convidado.
    let m = unsafe { crate::mem::read(mascara, 8) };
    if fd as i32 != -1 {
        return with_fd(fd, |e| match e {
            Fd::Sinais(atual, _) => {
                atual.store(m, Ordering::Relaxed);
                fd as i64
            }
            _ => -EINVAL,
        })
        .unwrap_or_else(|e| e);
    }
    with(|t| {
        let novo = Fd::Sinais(
            Arc::new(AtomicU64::new(m)),
            Arc::new(AtomicBool::new(flags & O_NONBLOCK != 0)),
        );
        let fd = install(&mut t.fds, novo);
        if fd >= 0 {
            if flags & O_CLOEXEC != 0 {
                t.cloexec.insert(fd as usize);
            } else {
                t.cloexec.remove(&(fd as usize));
            }
        }
        fd
    })
}

/// Um struct signalfd_siginfo (128 bytes) por sinal pendente; sem nenhum, espera.
fn le_sinais(mascara: &AtomicU64, sem_espera: bool, buf: &mut [u8]) -> i64 {
    if buf.len() < 128 {
        return -EINVAL;
    }
    loop {
        let mut n = 0;
        while n + 128 <= buf.len() {
            let Some(i) = sinais::consome(mascara.load(Ordering::Relaxed)) else {
                break;
            };
            registro(&i, &mut buf[n..n + 128]);
            n += 128;
        }
        if n > 0 {
            return n as i64;
        }
        if sem_espera {
            return -EAGAIN;
        }
        if sinais::entrega() || threads::morrendo() {
            return -ERESTART;
        }
        sinais::dorme(Duration::from_millis(100));
    }
}

fn registro(i: &sinais::Info, r: &mut [u8]) {
    const SI_TIMER: i32 = -2;
    r.fill(0);
    let mut poe = |off: usize, v: &[u8]| r[off..off + v.len()].copy_from_slice(v);
    poe(0, &i.sinal.to_le_bytes());
    poe(8, &i.codigo.to_le_bytes());
    if i.codigo == SI_TIMER {
        poe(24, &i.pid.to_le_bytes());
    } else {
        poe(12, &crate::arvore::virt(i.pid).to_le_bytes());
    }
    if i.sinal == sinais::SIGCHLD {
        poe(40, &(i.valor as i32).to_le_bytes());
    } else {
        poe(44, &(i.valor as u32).to_le_bytes());
        poe(48, &i.valor.to_le_bytes());
    }
}

/// read(fd, buf, n).
pub fn read(fd: u64, buf: &mut [u8]) -> i64 {
    let r = le_fd(fd, buf);
    if r > 0 {
        vigia_fd(fd, inotify::IN_ACCESS);
    }
    r
}

fn le_fd(fd: u64, buf: &mut [u8]) -> i64 {
    let sinais_de = with_fd(fd, |e| match e {
        Fd::Sinais(m, n) => Some((Arc::clone(m), n.load(Ordering::Relaxed))),
        _ => None,
    });
    if let Ok(Some((m, sem_espera))) = sinais_de {
        return le_sinais(&m, sem_espera, buf);
    }
    if let Some(o) = objeto(fd) {
        return o.le(buf);
    }
    if let Some(s) = soquete(fd) {
        let r = s.recv(buf, 0);
        descarta_recebidos();
        return r.map_or_else(|e| e, |r| r.0 as i64);
    }
    // Pipes e a entrada do host podem esperar: sem a tabela travada.
    match ponta_de_pipe(fd) {
        Some(Ponta::Entrada) => return pipe::le_entrada(buf),
        Some(Ponta::Pipe(f, false, sem_espera)) => return pipe::le(&f, sem_espera, buf),
        _ => {}
    }
    with_fd(fd, |entry| match entry {
        Fd::File {
            f,
            name,
            readable: true,
            ..
        } => match cache_drena(name) {
            Err(e) => e,
            Ok(()) => f.read(buf).map_or_else(|e| io_errno(&e), |n| n as i64),
        },
        Fd::Mem { data, pos, .. } => {
            let n = buf.len().min(data.len().saturating_sub(*pos));
            buf[..n].copy_from_slice(&data[*pos..*pos + n]);
            *pos += n;
            n as i64
        }
        Fd::Ram {
            node,
            pos,
            readable: true,
            ..
        } => ram_read(node, pos, buf),
        Fd::Dev { dev, .. } => le_dispositivo(*dev, buf) as i64,
        Fd::Dir { .. } => -EISDIR,
        _ => -EBADF,
    })
    .unwrap_or_else(|e| e)
}

fn le_dispositivo(dev: Dev, buf: &mut [u8]) -> usize {
    match dev {
        Dev::Null => return 0,
        Dev::Zero | Dev::Full => buf.fill(0),
        Dev::Random => crate::sys::aleatorio(buf),
    }
    buf.len()
}

fn escreve_dispositivo(dev: Dev, len: usize) -> Result<usize, i64> {
    if dev == Dev::Full {
        Err(-ENOSPC)
    } else {
        Ok(len)
    }
}

/// write(fd, data) para arquivos (stdout/stderr são tratados em sys::io).
pub fn write(fd: u64, data: &[u8]) -> i64 {
    let r = escreve_fd(fd, data);
    if r > 0 {
        vigia_fd(fd, inotify::IN_MODIFY);
    }
    r
}

fn escreve_fd(fd: u64, data: &[u8]) -> i64 {
    if let Some(o) = objeto(fd) {
        return o.escreve(data);
    }
    if let Some(s) = soquete(fd) {
        return s.send(data, 0, None).map_or_else(|e| e, |n| n as i64);
    }
    if let Some(Ponta::Pipe(f, true, _)) = ponta_de_pipe(fd) {
        return pipe::escreve(&f, data);
    }
    with_fd(fd, |entry| match entry {
        Fd::File {
            f,
            name,
            append,
            writable: true,
            ..
        } => match escreve_no_cache(f, name, *append, None, data) {
            Some(r) => r.map_or_else(|e| io_errno(&e), |n| n as i64),
            None => f.write(data).map_or_else(|e| io_errno(&e), |n| n as i64),
        },
        Fd::Ram {
            node,
            pos,
            writable: true,
            append,
            ..
        } => {
            let mut p = pos.lock().expect("sem erro");
            if *append {
                *p = node.size();
            }
            let n = match node.write_at(*p, data) {
                Ok(n) => n,
                Err(e) => return e,
            };
            *p += n as u64;
            n as i64
        }
        Fd::Dev { dev, .. } => {
            escreve_dispositivo(*dev, data.len()).map_or_else(|e| e, |n| n as i64)
        }
        _ => -EBADF,
    })
    .unwrap_or_else(|e| e)
}

/// pwrite: grava em `off` sem mexer na posição do descritor.
pub fn pwrite(fd: u64, off: u64, data: &[u8]) -> Result<usize, i64> {
    let r = pwrite_fd(fd, off, data);
    if matches!(r, Ok(n) if n > 0) {
        vigia_fd(fd, inotify::IN_MODIFY);
    }
    r
}

fn pwrite_fd(fd: u64, off: u64, data: &[u8]) -> Result<usize, i64> {
    with_fd(fd, |entry| match entry {
        Fd::File {
            f,
            name,
            writable: true,
            append,
            ..
        } => {
            if let Some(r) = escreve_no_cache(f, name, *append, (!*append).then_some(off), data) {
                return r.map_err(|e| io_errno(&e));
            }
            // No Linux, pwrite com O_APPEND acrescenta no fim.
            if *append {
                f.write(data).map_err(|e| io_errno(&e))
            } else {
                // seek_write move o cursor do arquivo; o pwrite não pode mover.
                let antes = f.stream_position().map_err(|e| io_errno(&e))?;
                let n = f.seek_write(data, off).map_err(|e| io_errno(&e))?;
                f.seek(SeekFrom::Start(antes)).map_err(|e| io_errno(&e))?;
                Ok(n)
            }
        }
        Fd::Ram {
            node,
            writable: true,
            ..
        } => node.write_at(off, data),
        Fd::Dev { dev, .. } => escreve_dispositivo(*dev, data.len()),
        _ => Err(-EBADF),
    })?
}

/// ftruncate: redimensiona um arquivo aberto para gravação.
pub fn truncate(fd: u64, len: u64) -> i64 {
    let r = trunca_fd(fd, len);
    if r == 0 {
        vigia_fd(fd, inotify::IN_MODIFY);
    }
    r
}

fn trunca_fd(fd: u64, len: u64) -> i64 {
    let raiz = with(|t| t.root.clone());
    with_fd(fd, |entry| match entry {
        Fd::File {
            f,
            name,
            writable: true,
            append,
            ..
        } => {
            if let Err(e) = cache_drena(name) {
                return e;
            }
            // O handle de append não tem acesso para mudar o tamanho.
            let r = if *append {
                resolve(&raiz, name)
                    .map_err(|_| io::Error::from(io::ErrorKind::PermissionDenied))
                    .and_then(|p| OpenOptions::new().write(true).open(p))
                    .and_then(|f| crate::mm::com_disco_solto(|| f.set_len(len)))
            } else {
                crate::mm::com_disco_solto(|| f.set_len(len))
            };
            r.map_or_else(|e| io_errno(&e), |()| 0)
        }
        Fd::Ram {
            node,
            writable: true,
            ..
        } => node.set_len(len).map_or_else(|e| e, |()| 0),
        _ => -EINVAL,
    })
    .unwrap_or_else(|e| e)
}

/// fsync/fdatasync.
pub fn fsync(fd: u64) -> i64 {
    // Arquivo novo ainda só na RAM: o fsync é o pedido para gravá-lo.
    if let Err(e) = sobre::garante(fd) {
        return e;
    }
    with_fd(fd, |entry| match entry {
        Fd::File {
            f,
            name,
            writable: true,
            ..
        } => match cache_drena(name) {
            Err(e) => e,
            Ok(()) => f.sync_all().map_or_else(|e| io_errno(&e), |()| 0),
        },
        // Sem acesso de escrita o Windows não descarrega; o que há para gravar saiu por outro
        // descritor. RAM e dispositivos não têm o que persistir.
        Fd::File { .. } | Fd::Ram { .. } | Fd::Dir { .. } | Fd::Dev { .. } => 0,
        _ => -EINVAL,
    })
    .unwrap_or_else(|e| e)
}

const FALLOC_KEEP_SIZE: u64 = 1;
const FALLOC_PUNCH_HOLE: u64 = 2;

/// fallocate: modo 0 estende o arquivo; `PUNCH_HOLE|KEEP_SIZE` devolve a memória do trecho (só
/// arquivo). `KEEP_SIZE` sozinho é reserva antecipada, que aqui não muda nada.
pub fn fallocate(fd: u64, mode: u64, off: u64, len: u64) -> i64 {
    if (off as i64) < 0 || (len as i64) <= 0 {
        return -EINVAL;
    }
    let fura = mode == FALLOC_PUNCH_HOLE | FALLOC_KEEP_SIZE;
    if !(fura || mode == 0 || mode == FALLOC_KEEP_SIZE) {
        return -EOPNOTSUPP;
    }
    let fim = off.saturating_add(len);
    let raiz = with(|t| t.root.clone());
    with_fd(fd, |entry| match entry {
        Fd::Ram {
            node,
            writable: true,
            ..
        } => {
            let r = if fura {
                node.fura(off, len)
            } else if mode == 0 && fim > node.size() {
                node.set_len(fim)
            } else {
                Ok(())
            };
            r.map_or_else(|e| e, |()| 0)
        }
        // No disco o NTFS devolve os blocos (arquivo esparso); o tamanho não muda.
        Fd::File {
            name,
            writable: true,
            ..
        } if fura => resolve(&raiz, name)
            .map_err(|_| io::Error::from(io::ErrorKind::PermissionDenied))
            .and_then(|p| crate::mm::com_disco_solto(|| disco::fura(&p, off, len)))
            .map_or_else(|e| io_errno(&e), |()| 0),
        Fd::File {
            f,
            name,
            writable: true,
            ..
        } => match cache_drena(name).and_then(|()| f.metadata().map_err(|e| io_errno(&e))) {
            Ok(m) if mode == 0 && fim > m.len() => {
                f.set_len(fim).map_or_else(|e| io_errno(&e), |()| 0)
            }
            Ok(_) => 0,
            Err(e) => e,
        },
        _ => -EBADF,
    })
    .unwrap_or_else(|e| e)
}

/// Nome do convidado normalizado (sem "." nem barras repetidas), para /proc/<pid>/fd.
fn nome_guest(guest: &str) -> String {
    norm(guest).unwrap_or_else(|| guest.to_string())
}

/// Nome do convidado de um descritor aberto (o que readlink de /proc/<pid>/fd/N mostra).
fn nome_de(e: &Fd) -> String {
    match e {
        Fd::Stdin => "/dev/stdin".into(),
        Fd::Stdout => "/dev/stdout".into(),
        Fd::Stderr => "/dev/stderr".into(),
        Fd::Pipe { ino, .. } => format!("pipe:[{ino}]"),
        Fd::Epoll(_) => "anon_inode:[eventpoll]".into(),
        Fd::Sinais(..) => "anon_inode:[signalfd]".into(),
        Fd::Objeto(o) => o.nome(),
        Fd::Soquete(s) => format!("socket:[{}]", s.ino),
        Fd::File { name, .. }
        | Fd::Dir { name, .. }
        | Fd::Ram { name, .. }
        | Fd::Mem { name, .. }
        | Fd::Dev { name, .. } => name.clone(),
    }
}

/// Nome do convidado do descritor `n`; None se ele não estiver aberto.
pub fn fd_guest_name(n: u64) -> Option<String> {
    with(|t| match t.fds.get(n as usize) {
        Some(Some(e)) => Some(t.fora_da_raiz(&nome_de(e))),
        _ => None,
    })
}

/// Números dos descritores abertos, em ordem (entradas de /proc/<pid>/fd).
pub fn fd_numbers() -> Vec<u64> {
    with(|t| {
        t.fds
            .iter()
            .enumerate()
            .filter(|(_, e)| e.is_some())
            .map(|(i, _)| i as u64)
            .collect()
    })
}

/// Pasta do host que é a raiz do convidado (para mountinfo).
pub fn guest_root_host() -> PathBuf {
    with(|t| t.root.clone())
}

/// Prefixos do convidado servidos em RAM (para mountinfo).
pub fn tmpfs_prefixes() -> Vec<String> {
    with(|t| t.tmpfs.clone())
}

/// Metadados de um nó de /proc. Link segue o alvo; descritor usa o próprio descritor.
fn stat_proc(guest: &str) -> Result<Stat, i64> {
    let ino = ident(Path::new(guest));
    let proc = |mode, size| Stat {
        dev: meta::DEV_PROC,
        ..Stat::simples(mode, size, ino)
    };
    match procfs::lookup(guest) {
        Some(procfs::Entry::File(d)) => {
            // O executável pode ser executado de novo por /proc/self/exe.
            let perm = if guest.ends_with("/exe") {
                0o755
            } else {
                0o444
            };
            Ok(proc(S_IFREG | perm, d.len() as u64))
        }
        Some(procfs::Entry::Dir(_)) => Ok(proc(S_IFDIR | 0o555, 0)),
        Some(procfs::Entry::Link(alvo)) if !is_proc(&alvo) => ops::stat_guest(&alvo),
        Some(procfs::Entry::Fd(n)) => fstat(n),
        _ => Err(-ENOENT),
    }
}

/// Abertura de um nó de /proc: arquivo gerado, diretório, alvo de link ou duplicata de
/// /proc/<pid>/fd/N (o mesmo objeto do descritor original, como no Linux).
fn open_proc(guest: &str, flags: u64) -> i64 {
    let nome = nome_guest(guest);
    match procfs::lookup(guest) {
        Some(procfs::Entry::File(data)) => {
            if flags & O_ACCMODE != 0 {
                return -EACCES;
            }
            with(|t| {
                install(
                    &mut t.fds,
                    Fd::Mem {
                        data,
                        pos: 0,
                        name: nome,
                    },
                )
            })
        }
        Some(procfs::Entry::Dir(entries)) => {
            if flags & O_ACCMODE != 0 {
                return -EISDIR;
            }
            with(|t| {
                install(
                    &mut t.fds,
                    Fd::Dir {
                        marca: travas::Marca::nome(&nome),
                        entries,
                        pos: 0,
                        name: nome,
                    },
                )
            })
        }
        Some(procfs::Entry::Link(alvo)) if !is_proc(&alvo) => open(&alvo, flags),
        Some(procfs::Entry::Fd(n)) => with(|t| {
            let copia = match t.fds.get(n as usize) {
                Some(Some(e)) => match clone_entry(e) {
                    Ok(c) => c,
                    Err(err) => return io_errno(&err),
                },
                _ => return -EBADF,
            };
            install(&mut t.fds, copia)
        }),
        _ => -ENOENT,
    }
}

/// fstat: metadados de um descritor.
pub fn fstat(fd: u64) -> Result<Stat, i64> {
    enum Onde {
        Pronto(Stat),
        Caminho(String),
        Erro(i64),
    }
    let onde = with_fd(fd, |entry| match entry {
        // Arquivo aberto só para escrita pode não permitir a consulta pelo próprio handle.
        Fd::File { f, name, .. } => match cache_drena(name) {
            Err(e) => Onde::Erro(e),
            Ok(()) => {
                disco::stat_handle(f).map_or_else(|_| Onde::Caminho(name.clone()), Onde::Pronto)
            }
        },
        Fd::Ram { node, .. } if sobre::eh(node) => Onde::Pronto(sobre::stat(node)),
        Fd::Ram { node, .. } => Onde::Pronto(node.meta.stat(node.size())),
        Fd::Mem { data, name, .. } => Onde::Pronto(Stat::simples(
            S_IFREG | 0o444,
            data.len() as u64,
            ident(Path::new(name)),
        )),
        Fd::Dir { name, .. } | Fd::Dev { name, .. } => Onde::Caminho(name.clone()),
        Fd::Objeto(o) if o.stat_fifo().is_some() => Onde::Pronto(o.stat_fifo().expect("fifo")),
        Fd::Epoll(_) | Fd::Sinais(..) | Fd::Objeto(_) => Onde::Pronto(Stat::simples(0o600, 0, 4)),
        Fd::Soquete(s) => Onde::Pronto(Stat::simples(0o140_777, 0, s.ino)),
        Fd::Pipe { ino, .. } => Onde::Pronto(Stat::simples(S_IFIFO | 0o600, 0, *ino)),
        Fd::Stdin => Onde::Pronto(pipe::stat_padrao(STD_INPUT_HANDLE, 1)),
        Fd::Stdout => Onde::Pronto(pipe::stat_padrao(STD_OUTPUT_HANDLE, 2)),
        Fd::Stderr => Onde::Pronto(pipe::stat_padrao(STD_ERROR_HANDLE, 3)),
    })?;
    match onde {
        Onde::Pronto(s) => Ok(s),
        Onde::Caminho(c) => ops::stat_guest(&c),
        Onde::Erro(e) => Err(e),
    }
}

/// A marca de travas de um descritor que aceita `flock`/`fcntl`, e o que ele permite.
fn marcado(e: &Fd) -> Option<(&travas::Marca, bool, bool)> {
    match e {
        Fd::File {
            marca,
            readable,
            writable,
            ..
        }
        | Fd::Ram {
            marca,
            readable,
            writable,
            ..
        } => Some((marca, *readable, *writable)),
        Fd::Dir { marca, .. } => Some((marca, true, false)),
        _ => None,
    }
}

/// Alguma descrição aberta já foi travada? (o fork passa as travas ao filho)
pub fn tem_travas() -> bool {
    with(|t| {
        let mut marcas = t.fds.iter().flatten().filter_map(marcado);
        marcas.any(|m| travas::marcada(m.0))
    })
}

/// No filho do fork: assume as travas das descrições herdadas.
pub fn herda_travas() {
    with(|t| {
        let marcas = t
            .fds
            .iter()
            .flatten()
            .filter_map(|e| marcado(e).map(|m| m.0));
        travas::herda(marcas);
    });
}

/// Insiste numa trava até conseguir, sem segurar a tabela. `monta` roda com o descritor.
fn espera_trava(
    fd: u64,
    bloqueia: bool,
    monta: impl Fn(&Fd) -> Result<Option<travas::Pedido>, i64>,
) -> i64 {
    loop {
        let r = with_fd(fd, |entry| match monta(entry)? {
            Some(p) => match marcado(entry) {
                Some((m, ..)) => m.tenta(p, bloqueia).map(|()| 0),
                None => Ok(0),
            },
            // Pipe, socket e console: não há quem dispute.
            None => Ok(0),
        })
        .and_then(|r| r)
        .unwrap_or_else(|e| e);
        if r != -EAGAIN || !bloqueia {
            return r;
        }
        if sinais::entrega() || threads::morrendo() {
            break;
        }
        sinais::dorme(Duration::from_millis(1));
    }
    // Interrompido: este processo deixa de constar como quem espera.
    let _ = with_fd(fd, |entry| {
        if let Some((m, ..)) = marcado(entry) {
            m.desiste();
        }
    });
    -ERESTART
}

/// flock(fd, op).
pub fn flock(fd: u64, op: u64) -> i64 {
    const LOCK_SH: u64 = 1;
    const LOCK_EX: u64 = 2;
    const LOCK_NB: u64 = 4;
    const LOCK_UN: u64 = 8;
    let escrita = match op & !LOCK_NB {
        LOCK_SH => Some(false),
        LOCK_EX => Some(true),
        LOCK_UN => None,
        _ => return -EINVAL,
    };
    espera_trava(fd, op & LOCK_NB == 0, |entry| {
        let Some((m, ..)) = marcado(entry) else {
            return Ok(None);
        };
        let Some(chave) = m.chave() else {
            return Ok(None);
        };
        let p = travas::Pedido {
            classe: travas::Classe::Flock,
            chave,
            ini: 0,
            fim: travas::FIM,
            escrita,
        };
        Ok(Some(p))
    })
}

/// `struct flock` do x86-64.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Flock {
    pub tipo: i16,
    pub de_onde: i16,
    pub inicio: i64,
    pub tamanho: i64,
    pub pid: i32,
}

const F_RDLCK: i16 = 0;
const F_WRLCK: i16 = 1;
const F_UNLCK: i16 = 2;

/// Converte o pedido do convidado num trecho do arquivo.
fn pedido_de(e: &Fd, f: &Flock, ofd: bool, consulta: bool) -> Result<travas::Pedido, i64> {
    let Some((m, le, grava)) = marcado(e) else {
        return Err(-EINVAL);
    };
    let escrita = match f.tipo {
        F_RDLCK => Some(false),
        F_WRLCK => Some(true),
        F_UNLCK if !consulta => None,
        _ => return Err(-EINVAL),
    };
    if !consulta && (escrita == Some(false) && !le || escrita == Some(true) && !grava) {
        return Err(-EBADF);
    }
    if ofd && f.pid != 0 {
        return Err(-EINVAL);
    }
    let base = match (f.de_onde, e) {
        (0, _) => 0,
        (1, Fd::File { f: arq, .. }) => {
            let mut arq = arq;
            arq.stream_position().map_err(|e| io_errno(&e))? as i64
        }
        (1, Fd::Ram { pos, .. }) => *pos.lock().expect("sem erro") as i64,
        (2, Fd::File { f: arq, .. }) => arq.metadata().map_err(|e| io_errno(&e))?.len() as i64,
        (2, Fd::Ram { node, .. }) => node.size() as i64,
        (1 | 2, _) => 0,
        _ => return Err(-EINVAL),
    };
    let ini = base.checked_add(f.inicio).ok_or(-EOVERFLOW)?;
    // Tamanho 0 vai até o infinito; negativo é o trecho antes do início.
    let (ini, fim) = match f.tamanho {
        0 => (ini, travas::FIM),
        n if n > 0 => (ini, ini.saturating_add(n - 1) as u64),
        n => (ini.checked_add(n).ok_or(-EINVAL)?, (ini - 1) as u64),
    };
    if ini < 0 {
        return Err(-EINVAL);
    }
    Ok(travas::Pedido {
        classe: if ofd {
            travas::Classe::Ofd
        } else {
            travas::Classe::Posix
        },
        chave: m.chave().ok_or(-EINVAL)?,
        ini: ini as u64,
        fim,
        escrita,
    })
}

/// `F_SETLK`, `F_SETLKW` e os de OFD.
pub fn trava_registro(fd: u64, f: Flock, ofd: bool, bloqueia: bool) -> i64 {
    espera_trava(fd, bloqueia, |e| pedido_de(e, &f, ofd, false).map(Some))
}

/// `F_GETLK`: preenche `f` com a trava que impediria o pedido, ou `F_UNLCK`.
pub fn consulta_registro(fd: u64, f: &mut Flock, ofd: bool) -> i64 {
    with_fd(fd, |e| {
        let p = pedido_de(e, f, ofd, true)?;
        let Some((m, ..)) = marcado(e) else {
            return Err(-EINVAL);
        };
        match m.consulta(p) {
            None => f.tipo = F_UNLCK,
            Some(c) => {
                *f = Flock {
                    tipo: if c.escrita { F_WRLCK } else { F_RDLCK },
                    de_onde: 0,
                    inicio: c.ini as i64,
                    tamanho: if c.fim == travas::FIM {
                        0
                    } else {
                        (c.fim - c.ini + 1) as i64
                    },
                    pid: c.pid.map_or(-1, |p| crate::arvore::virt(p) as i32),
                };
            }
        }
        Ok(0)
    })
    .and_then(|r| r)
    .unwrap_or_else(|e| e)
}

/// Fonte de um mapeamento de arquivo: seção NT do próprio arquivo, ou o nó do temp FS.
#[derive(Clone)]
pub enum MapSrc {
    File(Arc<File>),
    Ram(Arc<RamNode>),
}

/// Fonte de mapeamento para um descritor aberto. Arquivo do disco fica com um handle próprio, que
/// vale depois do `close` (`shared && writable` exige acesso de escrita, como no Linux: EACCES).
pub fn map_source(fd: u64, shared: bool, writable: bool) -> Result<MapSrc, i64> {
    sobre::garante(fd)?;
    let raiz = with(|t| t.root.clone());
    with_fd(fd, |entry| match entry {
        Fd::File {
            f,
            readable,
            writable: pode,
            append,
            name,
            ..
        } => {
            if !*readable || (shared && writable && !*pode) {
                return Err(-EACCES);
            }
            cache_solta(name)?;
            // O handle de append não serve para uma seção com escrita.
            let proprio = if *append && *pode {
                resolve(&raiz, name)
                    .map_err(|_| io::Error::from(io::ErrorKind::PermissionDenied))
                    .and_then(|p| OpenOptions::new().read(true).write(true).open(p))
            } else {
                f.try_clone()
            };
            proprio
                .map(|f| MapSrc::File(Arc::new(f)))
                .map_err(|e| io_errno(&e))
        }
        Fd::Ram {
            node,
            readable,
            writable: pode,
            ..
        } => {
            if !*readable || (shared && writable && !*pode) {
                return Err(-EACCES);
            }
            Ok(MapSrc::Ram(Arc::clone(node)))
        }
        _ => Err(-EBADF),
    })?
}

/// `MADV_REMOVE` sobre arquivo do disco: devolve os blocos do trecho, que passa a ler zeros.
pub fn fura_mapeado(f: &File, off: u64, n: u64) -> Result<(), i64> {
    // Como no Linux, o buraco não aumenta o arquivo.
    let tam = f.metadata().map_err(|e| io_errno(&e))?.len();
    let n = n.min(tam.saturating_sub(off));
    if n == 0 {
        return Ok(());
    }
    crate::mm::com_disco_solto(|| disco::fura_aberto(f, off, n)).map_err(|e| io_errno(&e))
}

/// De onde veio uma cópia privada de arquivo. Vale depois do `close` do descritor, como o
/// mapeamento no Linux, que segura o arquivo.
pub enum Fonte {
    Disco(File),
    Ram(Arc<RamNode>),
    Gerado(Vec<u8>),
}

impl Fonte {
    /// Lê em `off` até encher `buf` ou o arquivo acabar; o resto de `buf` fica como estava.
    pub fn le(&self, off: u64, buf: &mut [u8]) -> Result<(), i64> {
        let mut feito = 0;
        while feito < buf.len() {
            let pos = off + feito as u64;
            let n = match self {
                Fonte::Disco(f) => {
                    // O cursor é o mesmo do descritor duplicado: devolve onde estava.
                    let mut f = f;
                    let antes = f.stream_position().map_err(|e| io_errno(&e))?;
                    let n = f
                        .seek_read(&mut buf[feito..], pos)
                        .map_err(|e| io_errno(&e))?;
                    f.seek(SeekFrom::Start(antes)).map_err(|e| io_errno(&e))?;
                    n
                }
                Fonte::Ram(node) => node.read_at(pos, &mut buf[feito..]),
                Fonte::Gerado(data) => {
                    let ini = (pos as usize).min(data.len());
                    let n = (buf.len() - feito).min(data.len() - ini);
                    buf[feito..feito + n].copy_from_slice(&data[ini..ini + n]);
                    n
                }
            };
            if n == 0 {
                break;
            }
            feito += n;
        }
        Ok(())
    }
}

/// Fonte de leitura de um descritor, para o mmap privado.
pub fn fonte(fd: u64) -> Result<Fonte, i64> {
    with_fd(fd, |entry| match entry {
        Fd::File {
            f,
            name,
            readable: true,
            ..
        } => {
            cache_solta(name)?;
            f.try_clone().map(Fonte::Disco).map_err(|e| io_errno(&e))
        }
        Fd::Ram {
            node,
            readable: true,
            ..
        } => Ok(Fonte::Ram(Arc::clone(node))),
        Fd::Mem { data, .. } => Ok(Fonte::Gerado(data.clone())),
        Fd::Dev { .. } => Err(-ENODEV),
        _ => Err(-EBADF),
    })?
}

/// pread: lê em `off` sem mexer na posição do descritor.
pub fn pread(fd: u64, off: u64, buf: &mut [u8]) -> Result<usize, i64> {
    let r = pread_fd(fd, off, buf);
    if matches!(r, Ok(n) if n > 0) {
        vigia_fd(fd, inotify::IN_ACCESS);
    }
    r
}

fn pread_fd(fd: u64, off: u64, buf: &mut [u8]) -> Result<usize, i64> {
    with_fd(fd, |entry| match entry {
        Fd::File {
            f,
            name,
            readable: true,
            ..
        } => {
            cache_drena(name)?;
            // seek_read move o cursor do arquivo; o pread não pode mover.
            let antes = f.stream_position().map_err(|e| io_errno(&e))?;
            let n = f.seek_read(buf, off).map_err(|e| io_errno(&e))?;
            f.seek(SeekFrom::Start(antes)).map_err(|e| io_errno(&e))?;
            Ok(n)
        }
        Fd::Ram {
            node,
            readable: true,
            ..
        } => Ok(node.read_at(off, buf)),
        Fd::Dev { dev, .. } => Ok(le_dispositivo(*dev, buf)),
        Fd::Mem { data, .. } => {
            let start = (off as usize).min(data.len());
            let n = buf.len().min(data.len() - start);
            buf[..n].copy_from_slice(&data[start..start + n]);
            Ok(n)
        }
        _ => Err(-EBADF),
    })?
}

pub fn lseek(fd: u64, off: i64, whence: u64) -> i64 {
    with_fd(fd, |entry| match entry {
        Fd::File { f, name, .. } => {
            let pos = match whence {
                0 => SeekFrom::Start(off.max(0) as u64),
                1 => SeekFrom::Current(off),
                2 => {
                    if let Err(e) = cache_drena(name) {
                        return e;
                    }
                    SeekFrom::End(off)
                }
                _ => return -EINVAL,
            };
            f.seek(pos).map_or(-EINVAL, |p| p as i64)
        }
        Fd::Ram { node, pos, .. } => {
            let mut p = pos.lock().expect("sem erro");
            let base = match whence {
                0 => 0i64,
                1 => *p as i64,
                2 => node.size() as i64,
                _ => return -EINVAL,
            };
            let np = base + off;
            if np < 0 {
                return -EINVAL;
            }
            *p = np as u64;
            np
        }
        Fd::Mem { data, pos, .. } => {
            let base = match whence {
                0 => 0i64,
                1 => *pos as i64,
                2 => data.len() as i64,
                _ => return -EINVAL,
            };
            let np = base + off;
            if np < 0 {
                return -EINVAL;
            }
            *pos = np as usize;
            np
        }
        // rewinddir/seekdir: a posição é o índice da entrada.
        Fd::Dir { entries, pos, .. } => {
            let np = match whence {
                0 => off,
                1 => *pos as i64 + off,
                _ => return -EINVAL,
            };
            if np < 0 {
                return -EINVAL;
            }
            *pos = (np as usize).min(entries.len());
            np
        }
        Fd::Dev { .. } => 0,
        _ => -ESPIPE,
    })
    .unwrap_or_else(|e| e)
}

/// Cópia de um descritor (dup). Arquivos do host compartilham o cursor, como no Linux.
fn clone_entry(e: &Fd) -> io::Result<Fd> {
    Ok(match e {
        Fd::Pipe {
            f,
            escrita,
            sem_espera,
            ino,
        } => Fd::Pipe {
            f: Arc::clone(f),
            escrita: *escrita,
            sem_espera: Arc::clone(sem_espera),
            ino: *ino,
        },
        Fd::Stdin => Fd::Stdin,
        Fd::Stdout => Fd::Stdout,
        Fd::Stderr => Fd::Stderr,
        Fd::File {
            marca,
            f,
            name,
            append,
            readable,
            writable,
        } => {
            let f = f.try_clone()?;
            Fd::File {
                marca: marca.duplica(Some(&f)),
                f,
                name: name.clone(),
                append: *append,
                readable: *readable,
                writable: *writable,
            }
        }
        Fd::Dir {
            marca,
            entries,
            pos,
            name,
        } => Fd::Dir {
            marca: marca.duplica(None),
            entries: entries.clone(),
            pos: *pos,
            name: name.clone(),
        },
        Fd::Mem { data, pos, name } => Fd::Mem {
            data: data.clone(),
            pos: *pos,
            name: name.clone(),
        },
        Fd::Epoll(c) => Fd::Epoll(Arc::clone(c)),
        Fd::Sinais(m, n) => Fd::Sinais(Arc::clone(m), Arc::clone(n)),
        Fd::Soquete(s) => Fd::Soquete(Arc::clone(s)),
        Fd::Objeto(o) => Fd::Objeto(Arc::clone(o)),
        Fd::Dev { dev, name } => Fd::Dev {
            dev: *dev,
            name: name.clone(),
        },
        Fd::Ram {
            node,
            pos,
            marca,
            readable,
            writable,
            append,
            name,
        } => Fd::Ram {
            node: Arc::clone(node),
            pos: Arc::clone(pos),
            marca: marca.duplica(None),
            readable: *readable,
            writable: *writable,
            append: *append,
            name: name.clone(),
        },
    })
}

/// dup / F_DUPFD: copia `fd` para o menor descritor livre >= `min`.
pub fn dup(fd: u64, min: u64) -> i64 {
    with(|t| {
        let copy = match t.fds.get(fd as usize) {
            Some(Some(e)) => match clone_entry(e) {
                Ok(c) => c,
                Err(err) => return io_errno(&err),
            },
            _ => return -EBADF,
        };
        let min = min as usize;
        if let Some(i) = (min..t.fds.len()).find(|&i| t.fds[i].is_none()) {
            t.cloexec.remove(&i);
            t.fds[i] = Some(copy);
            return i as i64;
        }
        let i = min.max(t.fds.len());
        if i >= MAX_FDS {
            return -EMFILE;
        }
        t.fds.resize_with(i, || None);
        t.cloexec.remove(&i);
        t.fds.push(Some(copy));
        i as i64
    })
}

/// dup2(old, new): copia `old` para `new`, fechando o que estava em `new`.
pub fn dup2(old: u64, new: u64) -> i64 {
    with(|t| {
        let copy = match t.fds.get(old as usize) {
            Some(Some(e)) => match clone_entry(e) {
                Ok(c) => c,
                Err(err) => return io_errno(&err),
            },
            _ => return -EBADF,
        };
        let n = new as usize;
        if n >= MAX_FDS {
            return -EBADF;
        }
        if t.fds.len() <= n {
            t.fds.resize_with(n + 1, || None);
        }
        t.fds[n] = Some(copy);
        t.cloexec.remove(&n);
        n as i64
    })
}

/// Se `fd` é o console do convidado (stdout=1 ou stderr=2 na tabela), devolve o número do handle.
pub fn console_of(fd: u64) -> Option<u32> {
    with_fd(fd, |entry| match entry {
        Fd::Stdout => Some(1),
        Fd::Stderr => Some(2),
        _ => None,
    })
    .ok()
    .flatten()
}

/// Flags de acesso para F_GETFL.
pub fn getfl(fd: u64) -> Result<u64, i64> {
    with_fd(fd, |entry| {
        let mut livre = false;
        let (r, w, a) = match entry {
            Fd::File {
                readable,
                writable,
                append,
                ..
            }
            | Fd::Ram {
                readable,
                writable,
                append,
                ..
            } => (*readable, *writable, *append),
            Fd::Pipe {
                escrita,
                sem_espera,
                ..
            } => {
                livre = sem_espera.load(Ordering::Relaxed);
                (!*escrita, *escrita, false)
            }
            Fd::Soquete(s) => {
                livre = s.sem_espera.load(Ordering::Relaxed);
                (true, true, false)
            }
            Fd::Sinais(_, sem_espera) => {
                livre = sem_espera.load(Ordering::Relaxed);
                (true, true, false)
            }
            Fd::Objeto(o) => {
                livre = o.sem_espera.load(Ordering::Relaxed);
                let (le, escreve) = o.acesso();
                (le, escreve, false)
            }
            Fd::Stdin | Fd::Dir { .. } | Fd::Mem { .. } => (true, false, false),
            Fd::Stdout | Fd::Stderr | Fd::Dev { .. } | Fd::Epoll(_) => (true, true, false),
        };
        let acc = match (r, w) {
            (true, true) => O_RDWR,
            (false, true) => O_WRONLY,
            _ => 0,
        };
        acc | if a { O_APPEND } else { 0 } | if livre { O_NONBLOCK } else { 0 }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tabela(prefixos: &[&str]) -> Table {
        let lista: Vec<String> = prefixos.iter().map(|p| p.to_string()).collect();
        nova_tabela(PathBuf::from("raiz"), &lista)
    }

    #[test]
    fn norm_remove_ponto_e_barras_repetidas() {
        assert_eq!(norm("/tmp//a/./b").as_deref(), Some("/tmp/a/b"));
        assert_eq!(norm("/").as_deref(), Some("/"));
        assert_eq!(norm("/tmp/../etc"), None);
    }

    #[test]
    fn ram_so_pega_o_prefixo_inteiro() {
        let t = tabela(&["/tmp"]);
        assert_eq!(ram_key(&t, "/tmp/x").as_deref(), Some("/tmp/x"));
        assert_eq!(ram_key(&t, "/tmp").as_deref(), Some("/tmp"));
        // "/tmpx" é outro nome, não está dentro de /tmp.
        assert_eq!(ram_key(&t, "/tmpx/y"), None);
        assert_eq!(ram_key(&t, "/etc/passwd"), None);
        assert_eq!(ram_key(&t, "/tmp/../etc"), None);
    }

    #[test]
    fn diretorio_em_ram_lista_so_os_filhos_diretos() {
        let t = tabela(&["/tmp"]);
        let dir = RamEntry::Dir(RamNode::novo(S_IFDIR | 0o755));
        t.ram.insert("/tmp/a".into(), dir);
        t.ram
            .insert("/tmp/a/b.txt".into(), RamEntry::File(RamNode::new()));
        t.ram
            .insert("/tmp/c".into(), RamEntry::File(RamNode::new()));
        assert!(ram_is_dir(&t, "/tmp"));
        assert!(ram_is_dir(&t, "/tmp/a"));
        assert!(!ram_is_dir(&t, "/tmp/c"));
        let nomes: Vec<_> = ram_list(&t, "/tmp").into_iter().map(|e| e.0).collect();
        assert_eq!(nomes, [".", "..", "a", "c"]);
    }

    #[test]
    fn nomes_proibidos_no_ntfs_nao_saem_da_raiz() {
        let p = resolve(Path::new("raiz"), "/C:/a\\..\\b").unwrap();
        assert!(p.starts_with("raiz"));
        assert_eq!(p.components().count(), 3);
        assert_eq!(nome_do_host(&nome_host("12:30?")), "12:30?");
    }

    #[test]
    fn escrita_em_ram_estende_com_zeros_e_le_de_volta() {
        let n = RamNode::new();
        assert_eq!(n.write_at(2, b"ab"), Ok(2));
        assert_eq!(n.size(), 4);
        let mut buf = [0u8; 4];
        assert_eq!(n.read_at(0, &mut buf), 4);
        assert_eq!(buf, [0, 0, b'a', b'b']);
        let pos = Cursor::new();
        *pos.lock().unwrap() = 3;
        let mut um = [0u8; 4];
        assert_eq!(ram_read(&n, &pos, &mut um), 1);
        assert_eq!(um[0], b'b');
        assert_eq!(*pos.lock().unwrap(), 4);
    }
}
