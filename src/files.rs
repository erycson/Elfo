//! Tabela de descritores de arquivo do convidado.
//! Caminhos do convidado são resolvidos dentro da pasta da imagem (a raiz "/" do convidado); a
//! resolução de "..", diretório corrente e links fica em `ops`. /proc é virtual (src/procfs.rs).
//! Arquivos são gravados no disco de verdade: a RAM só guarda o que o convidado mapeou.

pub mod cache;
mod disk;
mod etc;
pub mod fifo;
pub mod inotify;
pub mod locks;
mod meta;
pub mod netlink;
mod objects;
pub mod ops;
pub mod overlay;
pub mod permissions;
mod pipe;
pub mod scm_rights;
pub mod socket;
pub mod wait;

pub use meta::{Attr, Meta, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG, Stat, Time};
pub use objects::Object;
pub use pipe::create_pipe;

use crate::hostfs::Open as OpenOptions;
use crate::procfs;
pub use crate::ram::RamEntry;
use crate::ram::{Cursor, RamNode, Space};
use crate::sys::errno::*;
use crate::{signals, threads};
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
const FORBIDDEN: &[char] = &['<', '>', ':', '"', '|', '?', '*', '\\'];

/// Dispositivos de /dev que o loader simula.
#[derive(Clone, Copy, PartialEq)]
pub enum Dev {
    Null,
    Zero,
    Full,
    Random,
}

const DEVICES: &[(&str, Dev, u64)] = &[
    ("full", Dev::Full, 0x107),
    ("null", Dev::Null, 0x103),
    ("random", Dev::Random, 0x108),
    ("urandom", Dev::Random, 0x109),
    ("zero", Dev::Zero, 0x105),
];

pub enum Fd {
    /// Ponta de um pipe anônimo do NT. `without_wait` (O_NONBLOCK) vale para as duplicatas.
    Pipe {
        f: Arc<File>,
        write: bool,
        without_wait: Arc<AtomicBool>,
        ino: u64,
    },
    Socket(Arc<socket::Socket>),
    /// Conjunto de um epoll.
    Epoll(wait::Set),
    /// signalfd: máscara e O_NONBLOCK valem para as duplicatas.
    Signals(Arc<AtomicU64>, Arc<AtomicBool>),
    /// eventfd, timerfd ou pidfd.
    Object(Arc<Object>),
    Stdin,
    Stdout,
    Stderr,
    /// Arquivo do host.
    File {
        /// Antes de `f`: é solta enquanto o handle ainda vale.
        mark: locks::Mark,
        f: File,
        /// Caminho do convidado (normalizado) usado para /proc/<pid>/fd/N.
        name: String,
        append: bool,
        readable: bool,
        writable: bool,
    },
    /// Diretório: entradas (nome, d_type) listadas na abertura e posição do getdents64.
    Dir {
        mark: locks::Mark,
        entries: Vec<(String, u8)>,
        pos: usize,
        name: String,
    },
    /// Arquivo em RAM (prefixo configurado em ELFO_TMPFS). `pos` e `mark` são compartilhados
    /// entre duplicatas, como na descrição de arquivo aberto do Linux.
    Ram {
        node: Node,
        pos: Arc<Cursor>,
        mark: locks::Mark,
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
    ram: Space,
    cwd: String,
    /// Raiz do `chroot`, como caminho do convidado sem a barra final ("" = sem chroot). Os
    /// caminhos que circulam por dentro são sempre os completos; só o convidado os vê sem ela.
    jail: String,
    umask: u32,
    /// Descritores com FD_CLOEXEC: fechados no execve.
    cloexec: BTreeSet<usize>,
}

static TABLE: Mutex<Option<Table>> = Mutex::new(None);

fn new_table(root: PathBuf, tmpfs: &[String]) -> Table {
    let tmpfs: Vec<String> = tmpfs.iter().filter_map(|p| norm(p)).collect();
    let ram = Space::new();
    for p in &tmpfs {
        ram.insert(
            p.clone(),
            RamEntry::Dir(RamNode::with_mode(S_IFDIR | 0o1777)),
        );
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
        permissions::register_root(&root);
    }
    *TABLE.lock().expect("mutex de arquivos envenenado") = Some(new_table(root, tmpfs));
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
            name => {
                out.push('/');
                out.push_str(name);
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
    fn root_outside(&self, global: &str) -> String {
        if self.jail.is_empty() {
            return global.to_string();
        }
        match global.strip_prefix(self.jail.as_str()) {
            Some("") => "/".to_string(),
            Some(rest) if rest.starts_with('/') => rest.to_string(),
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
    pub only_read: bool,
    /// Cache de escrita do volume (extensão Elfo), se pedido.
    pub cache: Option<Arc<cache::Cache>>,
}

static VOLUMES: std::sync::OnceLock<Vec<Volume>> = std::sync::OnceLock::new();

/// Registra os volumes da execução. Cada ponto de montagem vira um diretório no espaço de
/// nomes em RAM, para aparecer na listagem do pai. Só vale uma vez por processo.
pub fn mount_volumes(volumes: Vec<Volume>) -> Result<(), String> {
    let mut vs = Vec::new();
    for v in volumes {
        let guest =
            norm(&v.guest).ok_or_else(|| format!("volume {}: caminho invalido", v.guest))?;
        if guest == "/" {
            return Err("volume em / nao e suportado".to_string());
        }
        crate::hostfs::create_dir_all(&v.host)
            .map_err(|e| format!("volume {guest}: {}: {e}", v.host.display()))?;
        permissions::register_root(&v.host);
        with(|t| {
            let mut acc = String::new();
            for comp in guest.split('/').filter(|c| !c.is_empty()) {
                acc.push('/');
                acc.push_str(comp);
                if !t.ram.contains_key(&acc) {
                    t.ram.insert(
                        acc.clone(),
                        RamEntry::Dir(RamNode::with_mode(S_IFDIR | 0o755)),
                    );
                }
            }
        });
        vs.push(Volume { guest, ..v });
    }
    cache::register(vs.iter().filter_map(|v| v.cache.clone()).collect());
    VOLUMES
        .set(vs)
        .map_err(|_| "volumes ja montados".to_string())
}

/// Volume que contém `guest` (o de caminho mais longo) e o resto do caminho dentro dele.
fn volume_of(guest: &str) -> Option<(&'static Volume, String)> {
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
    volume_of(guest).is_some_and(|(v, _)| v.only_read)
}

/// Chave em RAM se `guest` está em um prefixo configurado; None se é do disco.
fn ram_key(t: &Table, guest: &str) -> Option<String> {
    let key = norm(guest)?;
    if volume_of(&key).is_some() {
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
    let mut entries = points();
    for k in t.ram.paths(&prefix) {
        let name = &k[prefix.len()..];
        if name.is_empty() || name.contains('/') {
            continue;
        }
        let kind = match t.ram.get(&k) {
            Some(RamEntry::File(_)) => DT_REG,
            Some(RamEntry::Dir(_)) => DT_DIR,
            Some(RamEntry::Link(..)) => DT_LNK,
            None => continue,
        };
        entries.push((name.to_string(), kind));
    }
    entries
}

fn points() -> Vec<(String, u8)> {
    vec![(".".to_string(), DT_DIR), ("..".to_string(), DT_DIR)]
}

fn with<T>(f: impl FnOnce(&mut Table) -> T) -> T {
    let mut g = TABLE.lock().expect("mutex de arquivos envenenado");
    let t = g.as_mut().expect("files::init nao foi chamado");
    overlay::input(t);
    f(t)
}

fn name_host(name: &str) -> String {
    name.chars()
        .map(|c| {
            if FORBIDDEN.contains(&c) {
                char::from_u32(0xF000 + c as u32).unwrap_or(c)
            } else {
                c
            }
        })
        .collect()
}

fn host_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            let low = (c as u32).checked_sub(0xF000).and_then(char::from_u32);
            low.filter(|b| FORBIDDEN.contains(b)).unwrap_or(c)
        })
        .collect()
}

/// Converte um caminho do convidado, já sem "..", em caminho do Windows dentro da raiz.
pub fn resolve(root: &Path, guest: &str) -> Result<PathBuf, i64> {
    let out = match volume_of(guest) {
        Some((v, rest)) => join(v.host.clone(), &rest)?,
        None => join(root.to_path_buf(), guest)?,
    };
    // O arquivo novo que só existe na RAM precisa estar no disco antes de olhar o caminho.
    overlay::before(&out)?;
    // O que o cache de volume ainda não gravou precisa estar no disco antes de olhar o caminho.
    if let Err(c) = cache::path_before(&out) {
        return Err(io_errno(&io::Error::from_raw_os_error(c)));
    }
    Ok(out)
}

fn join(mut out: PathBuf, rest: &str) -> Result<PathBuf, i64> {
    for comp in rest.split('/') {
        match comp {
            "" | "." => {}
            ".." => return Err(-EACCES),
            name => out.push(name_host(name)),
        }
    }
    Ok(out)
}

/// Cache de escrita do volume que contém o arquivo `guest`, com o caminho dele no host.
fn cache_of(guest: &str) -> Option<(&'static Arc<cache::Cache>, PathBuf)> {
    if !cache::active() {
        return None;
    }
    let (v, rest) = volume_of(guest)?;
    let c = v.cache.as_ref()?;
    Some((c, join(v.host.clone(), &rest).ok()?))
}

/// Grava pelo cache do volume, se o arquivo estiver num. `None`: grava direto.
fn write_in_cache(
    f: &File,
    guest: &str,
    append: bool,
    off: Option<u64>,
    data: &[u8],
) -> Option<io::Result<usize>> {
    let (c, host) = cache_of(guest)?;
    c.write(&host, f, append, off, data).transpose()
}

/// Antes de olhar os dados do arquivo `guest` no disco (leitura, tamanho, mapeamento...).
fn cache_drain(guest: &str) -> Result<(), i64> {
    match cache_of(guest) {
        Some((c, host)) => c
            .before_of(&host)
            .map_err(|e| io_errno(&io::Error::from_raw_os_error(e))),
        None => Ok(()),
    }
}

/// O arquivo vai ser mapeado: dali em diante grava direto, para o mapeamento ver tudo.
fn cache_release(guest: &str) -> Result<(), i64> {
    if let Some((c, host)) = cache_of(guest) {
        c.release(&host);
    }
    Ok(())
}

/// Nome de um arquivo do host como o convidado o vê (desfaz a troca dos caracteres do Windows).
pub fn name_in_guest(host: &str) -> String {
    host_name(host)
}

/// Modo (com o tipo) e, se for link simbólico, o alvo de um caminho do host. Serve ao build.
pub fn host_info(path: &Path) -> io::Result<(u32, Option<String>)> {
    let st = disk::stat(path)?;
    let target = if st.mode & S_IFMT == S_IFLNK {
        Some(disk::read_link(path)?)
    } else {
        None
    };
    Ok((st.mode, target))
}

/// A camada em RAM inteira (menos /dev e /proc), para o `build` guardar o que um `RUN` fez.
pub fn dump() -> Vec<crate::image::Node> {
    with(|t| {
        let mut nodes = Vec::new();
        for c in t.ram.paths("/") {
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
            let data = match &e {
                RamEntry::File(n) => {
                    let mut v = vec![0u8; n.size() as usize];
                    let read = n.read_at(0, &mut v);
                    v.truncate(read);
                    v
                }
                RamEntry::Link(_, target) => target.clone().into_bytes(),
                RamEntry::Dir(_) => Vec::new(),
            };
            nodes.push(crate::image::Node {
                path: c,
                mode: st.mode,
                uid: st.uid,
                gid: st.gid,
                data,
            });
        }
        nodes
    })
}

/// Põe uma entrada no espaço de nomes em RAM (a camada da imagem). Os pais já existem.
pub fn seed(
    path: &str,
    mode: u32,
    uid: u32,
    gid: u32,
    data: &[u8],
    target: Option<&str>,
) -> Result<(), String> {
    let key = norm(path).ok_or_else(|| format!("caminho invalido na imagem: {path}"))?;
    let no = RamNode::with_mode(mode);
    no.meta.change(|a| {
        a.uid = uid;
        a.gid = gid;
    });
    let input = match mode & S_IFMT {
        S_IFDIR => RamEntry::Dir(no),
        S_IFLNK => {
            let target = target.unwrap_or("");
            no.define_target(target);
            RamEntry::Link(no, target.to_string())
        }
        _ => {
            if !data.is_empty() {
                no.write_at(0, data)
                    .map_err(|e| format!("{path}: errno {}", -e))?;
            }
            RamEntry::File(no)
        }
    };
    with(|t| t.ram.insert(key, input));
    Ok(())
}

fn io_errno(e: &io::Error) -> i64 {
    // Códigos do Windows que `ErrorKind` não separa.
    let code = match e.raw_os_error() {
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
    -code.unwrap_or(match e.kind() {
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
        return Some(Stat::simple(S_IFDIR | 0o755, 4096, ident(Path::new(guest))));
    }
    let name = guest.strip_prefix("/dev/")?;
    let &(_, _, rdev) = DEVICES.iter().find(|d| d.0 == name)?;
    let mut s = Stat::simple(S_IFCHR | 0o666, 0, ident(Path::new(guest)));
    s.rdev = rdev;
    Some(s)
}

fn open_device(guest: &str, flags: u64) -> Option<i64> {
    let input = if guest == "/dev" {
        if flags & O_ACCMODE != 0 {
            return Some(-EISDIR);
        }
        let mut entries = points();
        entries.extend(DEVICES.iter().map(|d| (d.0.to_string(), DT_CHR)));
        Fd::Dir {
            mark: locks::Mark::name(guest),
            entries,
            pos: 0,
            name: guest.to_string(),
        }
    } else {
        let name = guest.strip_prefix("/dev/")?;
        match name {
            "stdin" => return Some(dup(0, 0)),
            "stdout" => return Some(dup(1, 0)),
            "stderr" => return Some(dup(2, 0)),
            _ => {}
        }
        let &(_, dev, _) = DEVICES.iter().find(|d| d.0 == name)?;
        if flags & O_DIRECTORY != 0 {
            return Some(-ENOTDIR);
        }
        Fd::Dev {
            dev,
            name: guest.to_string(),
        }
    };
    Some(with(|t| install(&mut t.fds, input)))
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
    let exclusive = flags & O_CREAT != 0 && flags & O_EXCL != 0;
    let follow = flags & O_NOFOLLOW == 0 && !exclusive;
    let fd = ops::with_path(dirfd, path, follow, |g| match open_mode(g, flags, mode) {
        r if r < 0 => Err(r),
        r => Ok(r),
    })
    .unwrap_or_else(|e| e);
    if fd >= 0 && flags & O_CLOEXEC != 0 {
        mark_cloexec(fd as u64, true);
    }
    fd
}

/// open de um caminho absoluto já resolvido: arquivo, diretório (só leitura), dispositivo ou
/// arquivo de /proc.
fn open_mode(guest: &str, flags: u64, mode: u32) -> i64 {
    if !inotify::active() {
        return open_path(guest, flags, mode);
    }
    let existed = flags & O_CREAT == 0 || ops::stat_guest(guest).is_ok();
    let r = open_path(guest, flags, mode);
    if r >= 0 {
        if !existed {
            inotify::event(inotify::IN_CREATE, guest, false);
        }
        watch_fd(r as u64, inotify::IN_OPEN);
    }
    r
}

fn open_path(guest: &str, flags: u64, mode: u32) -> i64 {
    if (flags & O_ACCMODE != 0 || flags & (O_CREAT | O_TRUNC) != 0) && volume_ro(guest) {
        return -EROFS;
    }
    if is_proc(guest) {
        return open_proc(guest, flags);
    }
    if let Some(r) = open_device(guest, flags) {
        return r;
    }
    if !crate::cred::root()
        && let Err(e) = crate::cred::open(guest, flags, || ops::stat_guest(guest).ok())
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
        if let Some(r) = overlay::open(t, guest, flags, perm) {
            return r;
        }
        let path = match resolve(&t.root, guest) {
            Ok(p) => p,
            Err(e) => return e,
        };
        // O link nativo do Windows seria seguido pela abertura; o Linux recusa com ELOOP.
        if flags & O_NOFOLLOW != 0 && disk::stat(&path).is_ok_and(|s| s.mode & S_IFMT == S_IFLNK) {
            return -ELOOP;
        }
        match open_disk(&path, flags, perm) {
            Ok(f) => {
                if flags & O_DIRECTORY != 0 {
                    return -ENOTDIR;
                }
                let acc = flags & O_ACCMODE;
                // Um handle só de escrita não deixa ler os atributos: aí se consulta pelo caminho.
                if let Ok(st) = disk::stat_handle(&f).or_else(|_| disk::stat(&path))
                    && st.mode & S_IFMT == S_IFIFO
                {
                    drop(f);
                    return open_fifo(t, st.ino, None, guest, flags, &mut fifo);
                }
                let name = name_guest(guest);
                install(
                    &mut t.fds,
                    Fd::File {
                        mark: locks::Mark::disk(&f),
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
            Err(_) if crate::hostfs::is_dir(&path) => {
                if flags & O_ACCMODE != 0 || flags & O_CREAT != 0 {
                    return -EISDIR;
                }
                match list_dir(t, guest, &path) {
                    Ok(entries) => install(
                        &mut t.fds,
                        Fd::Dir {
                            mark: locks::Mark::name(&name_guest(guest)),
                            entries,
                            pos: 0,
                            name: name_guest(guest),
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
        && let Err(e) = o.wait_rendezvous(gens)
    {
        close(r as u64);
        return e;
    }
    match etc::generated(guest) {
        Some(data) if r == -crate::sys::errno::ENOENT && flags & O_ACCMODE == 0 => with(|t| {
            install(
                &mut t.fds,
                Fd::Mem {
                    data,
                    pos: 0,
                    name: name_guest(guest),
                },
            )
        }),
        _ => r,
    }
}

/// Abre um arquivo do disco; o que for criado recebe o modo pedido.
fn open_disk(path: &Path, flags: u64, perm: u32) -> io::Result<File> {
    let acc = flags & O_ACCMODE;
    if flags & O_CREAT != 0 {
        match disk::create_new(path) {
            Ok(f) => {
                let _ = if crate::cred::root() {
                    disk::write_mode(path, &f, S_IFREG | perm)
                } else {
                    disk::write_attributes(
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
        crate::mm::with_disk_loose(|| OpenOptions::new().write(true).truncate(true).open(path))?;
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
    crate::mm::with_disk_loose(|| o.open(path))
}

/// Abertura de um caminho em RAM (ver `ram_key`).
/// Instala o descritor de um FIFO; quem chama espera a outra ponta depois de soltar a tabela.
fn open_fifo(
    t: &mut Table,
    key: u64,
    no: Option<Node>,
    name: &str,
    flags: u64,
    wait: &mut Option<(Arc<Object>, [u64; 2])>,
) -> i64 {
    match Object::fifo(
        key,
        no,
        name.to_string(),
        flags & O_ACCMODE,
        flags & O_NONBLOCK != 0,
    ) {
        Ok((o, gens)) => {
            *wait = Some((Arc::clone(&o), gens));
            install(&mut t.fds, Fd::Object(o))
        }
        Err(e) => e,
    }
}

fn open_ram(
    t: &mut Table,
    key: &str,
    flags: u64,
    perm: u32,
    fifo: &mut Option<(Arc<Object>, [u64; 2])>,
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
                            mark: locks::Mark::name(key),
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
            if let Err(e) = ops::require_parent(t, key) {
                return e;
            }
            if flags & O_CREAT == 0 {
                return -ENOENT;
            }
            let n: Node = RamNode::new();
            n.meta.change(|a| a.mode = S_IFREG | perm);
            t.ram
                .insert(key.to_string(), RamEntry::File(Arc::clone(&n)));
            n
        }
    };
    if flags & O_DIRECTORY != 0 {
        return -ENOTDIR;
    }
    if node.meta.stat(0).mode & S_IFMT == S_IFIFO {
        return open_fifo(t, node.meta.ino, Some(Arc::clone(&node)), key, flags, fifo);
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
            mark: locks::Mark::ram(node.meta.ino),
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
    overlay::before_dir(path).map_err(|_| io::Error::other("camada sobreposta"))?;
    let mut names = BTreeMap::new();
    for e in crate::hostfs::read_dir(path)? {
        if cache::hide(path, &e.name.to_string_lossy()) {
            continue;
        }
        let kind = if e.link {
            DT_LNK
        } else if e.dir {
            DT_DIR
        } else {
            DT_REG
        };
        names.insert(host_name(&e.name.to_string_lossy()), kind);
    }
    let parent = name_guest(guest);
    let mounts = t.tmpfs.iter().map(String::as_str).chain(["/dev", "/proc"]);
    for m in mounts {
        if let Some((dir, name)) = m.rsplit_once('/')
            && !name.is_empty()
            && (if dir.is_empty() { "/" } else { dir }) == parent
        {
            names.insert(name.to_string(), DT_DIR);
        }
    }
    let mut entries = points();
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
                let (name, kind) = &entries[*pos];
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
                rec[18] = *kind;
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
fn watch_fd(fd: u64, bits: u32) {
    if !inotify::active() {
        return;
    }
    let target = with_fd(fd, |e| match e {
        Fd::File { name, .. } | Fd::Ram { name, .. } => Some((name.clone(), false)),
        Fd::Dir { name, .. } => Some((name.clone(), true)),
        _ => None,
    });
    if let Ok(Some((name, dir))) = target {
        inotify::event(bits, &name, dir);
    }
}

pub fn close(fd: u64) -> i64 {
    if inotify::active() {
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
            watch_fd(fd, bits);
        }
    }
    with(|t| match t.fds.get_mut(fd as usize) {
        Some(slot @ Some(_)) => {
            *slot = None;
            t.cloexec.remove(&(fd as usize));
            wait::forget(t, fd);
            0
        }
        _ => -EBADF,
    })
}

/// Conteúdo inteiro de um arquivo do convidado.
pub fn read_everything(dirfd: u64, path: &str) -> Result<Vec<u8>, i64> {
    let fd = open_at(dirfd, path, 0, 0);
    if fd < 0 {
        return Err(fd);
    }
    let mut everything = Vec::new();
    let mut block = vec![0; 1 << 20];
    let r = loop {
        match read(fd as u64, &mut block) {
            0 => break Ok(()),
            n if n < 0 => break Err(n),
            n => everything.extend_from_slice(&block[..n as usize]),
        }
    };
    close(fd as u64);
    r.map(|()| everything)
}

/// FD_CLOEXEC do descritor.
pub fn cloexec(fd: u64) -> Result<bool, i64> {
    with(|t| match t.fds.get(fd as usize) {
        Some(Some(_)) => Ok(t.cloexec.contains(&(fd as usize))),
        _ => Err(-EBADF),
    })
}

pub fn mark_cloexec(fd: u64, yes: bool) {
    with(|t| {
        if yes {
            t.cloexec.insert(fd as usize);
        } else {
            t.cloexec.remove(&(fd as usize));
        }
    });
}

/// execve: fecha o que tem FD_CLOEXEC.
pub fn close_in_exec() {
    with(|t| {
        for i in std::mem::take(&mut t.cloexec) {
            if let Some(slot) = t.fds.get_mut(i) {
                *slot = None;
            }
        }
    });
}

/// FIONREAD: bytes que uma leitura entrega sem esperar (pipes e sockets).
pub fn available(fd: u64) -> Result<u32, i64> {
    if let Some(s) = socket(fd) {
        return s.available();
    }
    if let Some(n) = object(fd).and_then(|o| o.bytes_read()) {
        return Ok(n as u32);
    }
    with_fd(fd, |entry| match entry {
        Fd::Pipe { f, .. } => Ok(pipe::available(
            std::os::windows::io::AsRawHandle::as_raw_handle(&**f),
        )
        .unwrap_or(0)),
        _ => Err(-crate::sys::errno::ENOTTY),
    })?
}

/// F_SETFL: só O_APPEND e O_NONBLOCK mudam depois de aberto.
pub fn setfl(fd: u64, flags: u64) -> i64 {
    with_fd(fd, |entry| match entry {
        Fd::Pipe { without_wait, .. } | Fd::Signals(_, without_wait) => {
            without_wait.store(flags & O_NONBLOCK != 0, Ordering::Relaxed);
        }
        Fd::Socket(s) => s
            .without_wait
            .store(flags & O_NONBLOCK != 0, Ordering::Relaxed),
        Fd::Ram { append, .. } => *append = flags & O_APPEND != 0,
        Fd::Object(o) => o
            .without_wait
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
pub fn socket(fd: u64) -> Option<Arc<socket::Socket>> {
    with_fd(fd, |entry| match entry {
        Fd::Socket(s) => Some(Arc::clone(s)),
        _ => None,
    })
    .ok()
    .flatten()
}

pub fn install_socket(s: Arc<socket::Socket>, cloexec: bool) -> i64 {
    with(|t| {
        let fd = install(&mut t.fds, Fd::Socket(s));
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
pub fn close_sockets() {
    scm_rights::end();
    with(|t| {
        for slot in &mut t.fds {
            if matches!(slot, Some(Fd::Socket(_))) {
                *slot = None;
            }
        }
    });
}

enum End {
    Input,
    /// Arquivo do pipe, ponta de escrita, O_NONBLOCK.
    Pipe(Arc<File>, bool, bool),
}

fn pipe_end(fd: u64) -> Option<End> {
    with_fd(fd, |entry| match entry {
        Fd::Stdin => Some(End::Input),
        Fd::Pipe {
            f,
            write,
            without_wait,
            ..
        } => Some(End::Pipe(
            Arc::clone(f),
            *write,
            without_wait.load(Ordering::Relaxed),
        )),
        _ => None,
    })
    .ok()
    .flatten()
}

/// No filho do fork só restam as referências da tabela: as que outras threads tinham em uso
/// deixariam o pipe ou socket aberto para sempre.
pub fn in_child() {
    fn adjust<T>(refs: Vec<&Arc<T>>) {
        let mut seen: Vec<*const T> = Vec::new();
        for r in &refs {
            let p = Arc::as_ptr(r);
            if seen.contains(&p) {
                continue;
            }
            seen.push(p);
            let in_table = refs.iter().filter(|x| Arc::as_ptr(x) == p).count();
            for _ in in_table..Arc::strong_count(r) {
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
        adjust(pipes.collect());
        let sockets = t.fds.iter().filter_map(|e| match e {
            Some(Fd::Socket(s)) => Some(s),
            _ => None,
        });
        adjust(sockets.collect());
    });
}

/// `SCM_RIGHTS`: o próximo envio desta thread leva os descritores `fds`.
pub fn attach_descriptors(fds: &[u64]) -> Result<(), i64> {
    with(|t| {
        // O outro processo só alcança o que está no disco.
        overlay::everything_in_table(t);
        let inputs: Vec<&Fd> = fds
            .iter()
            .map(|&fd| {
                t.fds
                    .get(fd as usize)
                    .and_then(Option::as_ref)
                    .ok_or(-EBADF)
            })
            .collect::<Result<_, _>>()?;
        scm_rights::attach(scm_rights::pack(&inputs)?);
        Ok(())
    })
}

/// Instala o que as leituras desta thread alcançaram, até `fit` descritores; o resto é fechado,
/// como no Linux. Devolve os números e se algum ficou de fora.
pub fn install_received(fit: usize, cloexec: bool) -> (Vec<u64>, bool) {
    let mut new = Vec::new();
    let mut cut = false;
    for entry in scm_rights::collect() {
        let fd = if new.len() < fit {
            install_with(entry, cloexec)
        } else {
            drop(entry);
            -1
        };
        match u64::try_from(fd) {
            Ok(fd) => new.push(fd),
            Err(_) => cut = true,
        }
    }
    (new, cut)
}

/// Uma leitura sem lugar para descritores fecha os que vieram.
pub fn discard_received() {
    drop(scm_rights::collect());
}

/// O eventfd, timerfd ou pidfd de `fd`, se for um.
pub fn object(fd: u64) -> Option<Arc<Object>> {
    with_fd(fd, |e| match e {
        Fd::Object(o) => Some(Arc::clone(o)),
        _ => None,
    })
    .ok()
    .flatten()
}

pub fn install_object(o: Arc<Object>, cloexec: bool) -> i64 {
    install_with(Fd::Object(o), cloexec)
}

fn install_with(entry: Fd, cloexec: bool) -> i64 {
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
pub fn memfd(name: &str, cloexec: bool, sealable: bool) -> i64 {
    let node = RamNode::new();
    node.meta.change(|a| a.mode = S_IFREG | 0o777);
    if sealable {
        node.define_seals(0);
    }
    let entry = Fd::Ram {
        mark: locks::Mark::ram(node.meta.ino),
        node,
        pos: Cursor::new(),
        readable: true,
        writable: true,
        append: false,
        name: format!("/memfd:{name} (deleted)"),
    };
    install_with(entry, cloexec)
}

/// fcntl F_ADD_SEALS e F_GET_SEALS: só em arquivo em RAM.
pub fn seals(fd: u64, new: Option<u64>) -> i64 {
    const SEAL: u32 = 1;
    with_fd(fd, |e| {
        let Fd::Ram { node, writable, .. } = e else {
            return -EINVAL;
        };
        let current = node.seals();
        let Some(new) = new else {
            return i64::from(current);
        };
        if new & !0x1f != 0 {
            return -EINVAL;
        }
        if !*writable || current & SEAL != 0 {
            return -EPERM;
        }
        node.define_seals(current | new as u32);
        0
    })
    .unwrap_or_else(|e| e)
}

/// signalfd/signalfd4(fd, máscara, flags): `fd` -1 cria, senão troca a máscara.
pub fn signalfd(fd: u64, mask: u64, flags: u64) -> i64 {
    if flags & !(O_NONBLOCK | O_CLOEXEC) != 0 {
        return -EINVAL;
    }
    // SAFETY: sigset_t de 8 bytes do convidado.
    let m = unsafe { crate::mem::read(mask, 8) };
    if fd as i32 != -1 {
        return with_fd(fd, |e| match e {
            Fd::Signals(current, _) => {
                current.store(m, Ordering::Relaxed);
                fd as i64
            }
            _ => -EINVAL,
        })
        .unwrap_or_else(|e| e);
    }
    with(|t| {
        let new = Fd::Signals(
            Arc::new(AtomicU64::new(m)),
            Arc::new(AtomicBool::new(flags & O_NONBLOCK != 0)),
        );
        let fd = install(&mut t.fds, new);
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
fn read_signals(mask: &AtomicU64, without_wait: bool, buf: &mut [u8]) -> i64 {
    if buf.len() < 128 {
        return -EINVAL;
    }
    loop {
        let mut n = 0;
        while n + 128 <= buf.len() {
            let Some(i) = signals::consume(mask.load(Ordering::Relaxed)) else {
                break;
            };
            registry(&i, &mut buf[n..n + 128]);
            n += 128;
        }
        if n > 0 {
            return n as i64;
        }
        if without_wait {
            return -EAGAIN;
        }
        if signals::delivery() || threads::dying() {
            return -ERESTART;
        }
        signals::sleep(Duration::from_millis(100));
    }
}

fn registry(i: &signals::Info, r: &mut [u8]) {
    const SI_TIMER: i32 = -2;
    r.fill(0);
    let mut put = |off: usize, v: &[u8]| r[off..off + v.len()].copy_from_slice(v);
    put(0, &i.signal.to_le_bytes());
    put(8, &i.code.to_le_bytes());
    if i.code == SI_TIMER {
        put(24, &i.pid.to_le_bytes());
    } else {
        put(12, &crate::tree::virt(i.pid).to_le_bytes());
    }
    if i.signal == signals::SIGCHLD {
        put(40, &(i.value as i32).to_le_bytes());
    } else {
        put(44, &(i.value as u32).to_le_bytes());
        put(48, &i.value.to_le_bytes());
    }
}

/// read(fd, buf, n).
pub fn read(fd: u64, buf: &mut [u8]) -> i64 {
    let r = read_fd(fd, buf);
    if r > 0 {
        watch_fd(fd, inotify::IN_ACCESS);
    }
    r
}

fn read_fd(fd: u64, buf: &mut [u8]) -> i64 {
    let signals_of = with_fd(fd, |e| match e {
        Fd::Signals(m, n) => Some((Arc::clone(m), n.load(Ordering::Relaxed))),
        _ => None,
    });
    if let Ok(Some((m, without_wait))) = signals_of {
        return read_signals(&m, without_wait, buf);
    }
    if let Some(o) = object(fd) {
        return o.read(buf);
    }
    if let Some(s) = socket(fd) {
        let r = s.recv(buf, 0);
        discard_received();
        return r.map_or_else(|e| e, |r| r.0 as i64);
    }
    // Pipes e a entrada do host podem esperar: sem a tabela travada.
    match pipe_end(fd) {
        Some(End::Input) => return pipe::read_input(buf),
        Some(End::Pipe(f, false, without_wait)) => return pipe::read(&f, without_wait, buf),
        _ => {}
    }
    with_fd(fd, |entry| match entry {
        Fd::File {
            f,
            name,
            readable: true,
            ..
        } => match cache_drain(name) {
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
        Fd::Dev { dev, .. } => read_device(*dev, buf) as i64,
        Fd::Dir { .. } => -EISDIR,
        _ => -EBADF,
    })
    .unwrap_or_else(|e| e)
}

fn read_device(dev: Dev, buf: &mut [u8]) -> usize {
    match dev {
        Dev::Null => return 0,
        Dev::Zero | Dev::Full => buf.fill(0),
        Dev::Random => crate::sys::random(buf),
    }
    buf.len()
}

fn write_device(dev: Dev, len: usize) -> Result<usize, i64> {
    if dev == Dev::Full {
        Err(-ENOSPC)
    } else {
        Ok(len)
    }
}

/// write(fd, data) para arquivos (stdout/stderr são tratados em sys::io).
pub fn write(fd: u64, data: &[u8]) -> i64 {
    let r = write_fd(fd, data);
    if r > 0 {
        watch_fd(fd, inotify::IN_MODIFY);
    }
    r
}

fn write_fd(fd: u64, data: &[u8]) -> i64 {
    if let Some(o) = object(fd) {
        return o.write(data);
    }
    if let Some(s) = socket(fd) {
        return s.send(data, 0, None).map_or_else(|e| e, |n| n as i64);
    }
    if let Some(End::Pipe(f, true, _)) = pipe_end(fd) {
        return pipe::write(&f, data);
    }
    with_fd(fd, |entry| match entry {
        Fd::File {
            f,
            name,
            append,
            writable: true,
            ..
        } => match write_in_cache(f, name, *append, None, data) {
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
        Fd::Dev { dev, .. } => write_device(*dev, data.len()).map_or_else(|e| e, |n| n as i64),
        _ => -EBADF,
    })
    .unwrap_or_else(|e| e)
}

/// pwrite: grava em `off` sem mexer na posição do descritor.
pub fn pwrite(fd: u64, off: u64, data: &[u8]) -> Result<usize, i64> {
    let r = pwrite_fd(fd, off, data);
    if matches!(r, Ok(n) if n > 0) {
        watch_fd(fd, inotify::IN_MODIFY);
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
            if let Some(r) = write_in_cache(f, name, *append, (!*append).then_some(off), data) {
                return r.map_err(|e| io_errno(&e));
            }
            // No Linux, pwrite com O_APPEND acrescenta no fim.
            if *append {
                f.write(data).map_err(|e| io_errno(&e))
            } else {
                // seek_write move o cursor do arquivo; o pwrite não pode mover.
                let before = f.stream_position().map_err(|e| io_errno(&e))?;
                let n = f.seek_write(data, off).map_err(|e| io_errno(&e))?;
                f.seek(SeekFrom::Start(before)).map_err(|e| io_errno(&e))?;
                Ok(n)
            }
        }
        Fd::Ram {
            node,
            writable: true,
            ..
        } => node.write_at(off, data),
        Fd::Dev { dev, .. } => write_device(*dev, data.len()),
        _ => Err(-EBADF),
    })?
}

/// ftruncate: redimensiona um arquivo aberto para gravação.
pub fn truncate(fd: u64, len: u64) -> i64 {
    let r = truncate_fd(fd, len);
    if r == 0 {
        watch_fd(fd, inotify::IN_MODIFY);
    }
    r
}

fn truncate_fd(fd: u64, len: u64) -> i64 {
    let root = with(|t| t.root.clone());
    with_fd(fd, |entry| match entry {
        Fd::File {
            f,
            name,
            writable: true,
            append,
            ..
        } => {
            if let Err(e) = cache_drain(name) {
                return e;
            }
            // O handle de append não tem acesso para mudar o tamanho.
            let r = if *append {
                resolve(&root, name)
                    .map_err(|_| io::Error::from(io::ErrorKind::PermissionDenied))
                    .and_then(|p| OpenOptions::new().write(true).open(p))
                    .and_then(|f| crate::mm::with_disk_loose(|| f.set_len(len)))
            } else {
                crate::mm::with_disk_loose(|| f.set_len(len))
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
    if let Err(e) = overlay::ensure(fd) {
        return e;
    }
    with_fd(fd, |entry| match entry {
        Fd::File {
            f,
            name,
            writable: true,
            ..
        } => match cache_drain(name) {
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
    let punch = mode == FALLOC_PUNCH_HOLE | FALLOC_KEEP_SIZE;
    if !(punch || mode == 0 || mode == FALLOC_KEEP_SIZE) {
        return -EOPNOTSUPP;
    }
    let end = off.saturating_add(len);
    let root = with(|t| t.root.clone());
    with_fd(fd, |entry| match entry {
        Fd::Ram {
            node,
            writable: true,
            ..
        } => {
            let r = if punch {
                node.punch(off, len)
            } else if mode == 0 && end > node.size() {
                node.set_len(end)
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
        } if punch => resolve(&root, name)
            .map_err(|_| io::Error::from(io::ErrorKind::PermissionDenied))
            .and_then(|p| crate::mm::with_disk_loose(|| disk::punch(&p, off, len)))
            .map_or_else(|e| io_errno(&e), |()| 0),
        Fd::File {
            f,
            name,
            writable: true,
            ..
        } => match cache_drain(name).and_then(|()| f.metadata().map_err(|e| io_errno(&e))) {
            Ok(m) if mode == 0 && end > m.len() => {
                f.set_len(end).map_or_else(|e| io_errno(&e), |()| 0)
            }
            Ok(_) => 0,
            Err(e) => e,
        },
        _ => -EBADF,
    })
    .unwrap_or_else(|e| e)
}

/// Nome do convidado normalizado (sem "." nem barras repetidas), para /proc/<pid>/fd.
fn name_guest(guest: &str) -> String {
    norm(guest).unwrap_or_else(|| guest.to_string())
}

/// Nome do convidado de um descritor aberto (o que readlink de /proc/<pid>/fd/N mostra).
fn name_of(e: &Fd) -> String {
    match e {
        Fd::Stdin => "/dev/stdin".into(),
        Fd::Stdout => "/dev/stdout".into(),
        Fd::Stderr => "/dev/stderr".into(),
        Fd::Pipe { ino, .. } => format!("pipe:[{ino}]"),
        Fd::Epoll(_) => "anon_inode:[eventpoll]".into(),
        Fd::Signals(..) => "anon_inode:[signalfd]".into(),
        Fd::Object(o) => o.name(),
        Fd::Socket(s) => format!("socket:[{}]", s.ino),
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
        Some(Some(e)) => Some(t.root_outside(&name_of(e))),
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
        ..Stat::simple(mode, size, ino)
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
        Some(procfs::Entry::Link(target)) if !is_proc(&target) => ops::stat_guest(&target),
        Some(procfs::Entry::Fd(n)) => fstat(n),
        _ => Err(-ENOENT),
    }
}

/// Abertura de um nó de /proc: arquivo gerado, diretório, alvo de link ou duplicata de
/// /proc/<pid>/fd/N (o mesmo objeto do descritor original, como no Linux).
fn open_proc(guest: &str, flags: u64) -> i64 {
    let name = name_guest(guest);
    match procfs::lookup(guest) {
        Some(procfs::Entry::File(data)) => {
            if flags & O_ACCMODE != 0 {
                return -EACCES;
            }
            with(|t| install(&mut t.fds, Fd::Mem { data, pos: 0, name }))
        }
        Some(procfs::Entry::Dir(entries)) => {
            if flags & O_ACCMODE != 0 {
                return -EISDIR;
            }
            with(|t| {
                install(
                    &mut t.fds,
                    Fd::Dir {
                        mark: locks::Mark::name(&name),
                        entries,
                        pos: 0,
                        name,
                    },
                )
            })
        }
        Some(procfs::Entry::Link(target)) if !is_proc(&target) => open(&target, flags),
        Some(procfs::Entry::Fd(n)) => with(|t| {
            let copy = match t.fds.get(n as usize) {
                Some(Some(e)) => match clone_entry(e) {
                    Ok(c) => c,
                    Err(err) => return io_errno(&err),
                },
                _ => return -EBADF,
            };
            install(&mut t.fds, copy)
        }),
        _ => -ENOENT,
    }
}

/// fstat: metadados de um descritor.
pub fn fstat(fd: u64) -> Result<Stat, i64> {
    enum Where {
        Ready(Stat),
        Path(String),
        Error(i64),
    }
    let location = with_fd(fd, |entry| match entry {
        // Arquivo aberto só para escrita pode não permitir a consulta pelo próprio handle.
        Fd::File { f, name, .. } => match cache_drain(name) {
            Err(e) => Where::Error(e),
            Ok(()) => disk::stat_handle(f).map_or_else(|_| Where::Path(name.clone()), Where::Ready),
        },
        Fd::Ram { node, .. } if overlay::eh(node) => Where::Ready(overlay::stat(node)),
        Fd::Ram { node, .. } => Where::Ready(node.meta.stat(node.size())),
        Fd::Mem { data, name, .. } => Where::Ready(Stat::simple(
            S_IFREG | 0o444,
            data.len() as u64,
            ident(Path::new(name)),
        )),
        Fd::Dir { name, .. } | Fd::Dev { name, .. } => Where::Path(name.clone()),
        Fd::Object(o) if o.stat_fifo().is_some() => Where::Ready(o.stat_fifo().expect("fifo")),
        Fd::Epoll(_) | Fd::Signals(..) | Fd::Object(_) => Where::Ready(Stat::simple(0o600, 0, 4)),
        Fd::Socket(s) => Where::Ready(Stat::simple(0o140_777, 0, s.ino)),
        Fd::Pipe { ino, .. } => Where::Ready(Stat::simple(S_IFIFO | 0o600, 0, *ino)),
        Fd::Stdin => Where::Ready(pipe::stat_default(STD_INPUT_HANDLE, 1)),
        Fd::Stdout => Where::Ready(pipe::stat_default(STD_OUTPUT_HANDLE, 2)),
        Fd::Stderr => Where::Ready(pipe::stat_default(STD_ERROR_HANDLE, 3)),
    })?;
    match location {
        Where::Ready(s) => Ok(s),
        Where::Path(c) => ops::stat_guest(&c),
        Where::Error(e) => Err(e),
    }
}

/// A marca de travas de um descritor que aceita `flock`/`fcntl`, e o que ele permite.
fn marked(e: &Fd) -> Option<(&locks::Mark, bool, bool)> {
    match e {
        Fd::File {
            mark,
            readable,
            writable,
            ..
        }
        | Fd::Ram {
            mark,
            readable,
            writable,
            ..
        } => Some((mark, *readable, *writable)),
        Fd::Dir { mark, .. } => Some((mark, true, false)),
        _ => None,
    }
}

/// Alguma descrição aberta já foi travada? (o fork passa as travas ao filho)
pub fn has_locks() -> bool {
    with(|t| {
        let mut marks = t.fds.iter().flatten().filter_map(marked);
        marks.any(|m| locks::marked(m.0))
    })
}

/// No filho do fork: assume as travas das descrições herdadas.
pub fn inherit_locks() {
    with(|t| {
        let marks = t
            .fds
            .iter()
            .flatten()
            .filter_map(|e| marked(e).map(|m| m.0));
        locks::inherit(marks);
    });
}

/// Insiste numa trava até conseguir, sem segurar a tabela. `mount` roda com o descritor.
fn wait_lock(
    fd: u64,
    run_blocking: bool,
    mount: impl Fn(&Fd) -> Result<Option<locks::Request>, i64>,
) -> i64 {
    loop {
        let r = with_fd(fd, |entry| match mount(entry)? {
            Some(p) => match marked(entry) {
                Some((m, ..)) => m.attempt(p, run_blocking).map(|()| 0),
                None => Ok(0),
            },
            // Pipe, socket e console: não há quem dispute.
            None => Ok(0),
        })
        .and_then(|r| r)
        .unwrap_or_else(|e| e);
        if r != -EAGAIN || !run_blocking {
            return r;
        }
        if signals::delivery() || threads::dying() {
            break;
        }
        signals::sleep(Duration::from_millis(1));
    }
    // Interrompido: este processo deixa de constar como quem espera.
    let _ = with_fd(fd, |entry| {
        if let Some((m, ..)) = marked(entry) {
            m.give_up();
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
    let write = match op & !LOCK_NB {
        LOCK_SH => Some(false),
        LOCK_EX => Some(true),
        LOCK_UN => None,
        _ => return -EINVAL,
    };
    wait_lock(fd, op & LOCK_NB == 0, |entry| {
        let Some((m, ..)) = marked(entry) else {
            return Ok(None);
        };
        let Some(key) = m.key() else {
            return Ok(None);
        };
        let p = locks::Request {
            class: locks::Class::Flock,
            key,
            ini: 0,
            end: locks::END,
            write,
        };
        Ok(Some(p))
    })
}

/// `struct flock` do x86-64.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Flock {
    pub kind: i16,
    pub from_where: i16,
    pub start: i64,
    pub size: i64,
    pub pid: i32,
}

const F_RDLCK: i16 = 0;
const F_WRLCK: i16 = 1;
const F_UNLCK: i16 = 2;

/// Converte o pedido do convidado num trecho do arquivo.
fn request_of(e: &Fd, f: &Flock, ofd: bool, query: bool) -> Result<locks::Request, i64> {
    let Some((m, read, may_write)) = marked(e) else {
        return Err(-EINVAL);
    };
    let write = match f.kind {
        F_RDLCK => Some(false),
        F_WRLCK => Some(true),
        F_UNLCK if !query => None,
        _ => return Err(-EINVAL),
    };
    if !query && (write == Some(false) && !read || write == Some(true) && !may_write) {
        return Err(-EBADF);
    }
    if ofd && f.pid != 0 {
        return Err(-EINVAL);
    }
    let base = match (f.from_where, e) {
        (0, _) => 0,
        (1, Fd::File { f: file, .. }) => {
            let mut file = file;
            file.stream_position().map_err(|e| io_errno(&e))? as i64
        }
        (1, Fd::Ram { pos, .. }) => *pos.lock().expect("sem erro") as i64,
        (2, Fd::File { f: file, .. }) => file.metadata().map_err(|e| io_errno(&e))?.len() as i64,
        (2, Fd::Ram { node, .. }) => node.size() as i64,
        (1 | 2, _) => 0,
        _ => return Err(-EINVAL),
    };
    let ini = base.checked_add(f.start).ok_or(-EOVERFLOW)?;
    // Tamanho 0 vai até o infinito; negativo é o trecho antes do início.
    let (ini, end) = match f.size {
        0 => (ini, locks::END),
        n if n > 0 => (ini, ini.saturating_add(n - 1) as u64),
        n => (ini.checked_add(n).ok_or(-EINVAL)?, (ini - 1) as u64),
    };
    if ini < 0 {
        return Err(-EINVAL);
    }
    Ok(locks::Request {
        class: if ofd {
            locks::Class::Ofd
        } else {
            locks::Class::Posix
        },
        key: m.key().ok_or(-EINVAL)?,
        ini: ini as u64,
        end,
        write,
    })
}

/// `F_SETLK`, `F_SETLKW` e os de OFD.
pub fn lock_record(fd: u64, f: Flock, ofd: bool, run_blocking: bool) -> i64 {
    wait_lock(fd, run_blocking, |e| {
        request_of(e, &f, ofd, false).map(Some)
    })
}

/// `F_GETLK`: preenche `f` com a trava que impediria o pedido, ou `F_UNLCK`.
pub fn query_registry(fd: u64, f: &mut Flock, ofd: bool) -> i64 {
    with_fd(fd, |e| {
        let p = request_of(e, f, ofd, true)?;
        let Some((m, ..)) = marked(e) else {
            return Err(-EINVAL);
        };
        match m.query(p) {
            None => f.kind = F_UNLCK,
            Some(c) => {
                *f = Flock {
                    kind: if c.write { F_WRLCK } else { F_RDLCK },
                    from_where: 0,
                    start: c.ini as i64,
                    size: if c.end == locks::END {
                        0
                    } else {
                        (c.end - c.ini + 1) as i64
                    },
                    pid: c.pid.map_or(-1, |p| crate::tree::virt(p) as i32),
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
    overlay::ensure(fd)?;
    let root = with(|t| t.root.clone());
    with_fd(fd, |entry| match entry {
        Fd::File {
            f,
            readable,
            writable: can,
            append,
            name,
            ..
        } => {
            if !*readable || (shared && writable && !*can) {
                return Err(-EACCES);
            }
            cache_release(name)?;
            // O handle de append não serve para uma seção com escrita.
            let own = if *append && *can {
                resolve(&root, name)
                    .map_err(|_| io::Error::from(io::ErrorKind::PermissionDenied))
                    .and_then(|p| OpenOptions::new().read(true).write(true).open(p))
            } else {
                f.try_clone()
            };
            own.map(|f| MapSrc::File(Arc::new(f)))
                .map_err(|e| io_errno(&e))
        }
        Fd::Ram {
            node,
            readable,
            writable: can,
            ..
        } => {
            if !*readable || (shared && writable && !*can) {
                return Err(-EACCES);
            }
            Ok(MapSrc::Ram(Arc::clone(node)))
        }
        _ => Err(-EBADF),
    })?
}

/// `MADV_REMOVE` sobre arquivo do disco: devolve os blocos do trecho, que passa a ler zeros.
pub fn punch_mapped(f: &File, off: u64, n: u64) -> Result<(), i64> {
    // Como no Linux, o buraco não aumenta o arquivo.
    let size = f.metadata().map_err(|e| io_errno(&e))?.len();
    let n = n.min(size.saturating_sub(off));
    if n == 0 {
        return Ok(());
    }
    crate::mm::with_disk_loose(|| disk::punch_open(f, off, n)).map_err(|e| io_errno(&e))
}

/// De onde veio uma cópia privada de arquivo. Vale depois do `close` do descritor, como o
/// mapeamento no Linux, que segura o arquivo.
pub enum Source {
    Disk(File),
    Ram(Arc<RamNode>),
    Generated(Vec<u8>),
}

impl Source {
    /// Lê em `off` até encher `buf` ou o arquivo acabar; o resto de `buf` fica como estava.
    pub fn read(&self, off: u64, buf: &mut [u8]) -> Result<(), i64> {
        let mut done = 0;
        while done < buf.len() {
            let pos = off + done as u64;
            let n = match self {
                Source::Disk(f) => {
                    // O cursor é o mesmo do descritor duplicado: devolve onde estava.
                    let mut f = f;
                    let before = f.stream_position().map_err(|e| io_errno(&e))?;
                    let n = f
                        .seek_read(&mut buf[done..], pos)
                        .map_err(|e| io_errno(&e))?;
                    f.seek(SeekFrom::Start(before)).map_err(|e| io_errno(&e))?;
                    n
                }
                Source::Ram(node) => node.read_at(pos, &mut buf[done..]),
                Source::Generated(data) => {
                    let ini = (pos as usize).min(data.len());
                    let n = (buf.len() - done).min(data.len() - ini);
                    buf[done..done + n].copy_from_slice(&data[ini..ini + n]);
                    n
                }
            };
            if n == 0 {
                break;
            }
            done += n;
        }
        Ok(())
    }
}

/// Fonte de leitura de um descritor, para o mmap privado.
pub fn source(fd: u64) -> Result<Source, i64> {
    with_fd(fd, |entry| match entry {
        Fd::File {
            f,
            name,
            readable: true,
            ..
        } => {
            cache_release(name)?;
            f.try_clone().map(Source::Disk).map_err(|e| io_errno(&e))
        }
        Fd::Ram {
            node,
            readable: true,
            ..
        } => Ok(Source::Ram(Arc::clone(node))),
        Fd::Mem { data, .. } => Ok(Source::Generated(data.clone())),
        Fd::Dev { .. } => Err(-ENODEV),
        _ => Err(-EBADF),
    })?
}

/// pread: lê em `off` sem mexer na posição do descritor.
pub fn pread(fd: u64, off: u64, buf: &mut [u8]) -> Result<usize, i64> {
    let r = pread_fd(fd, off, buf);
    if matches!(r, Ok(n) if n > 0) {
        watch_fd(fd, inotify::IN_ACCESS);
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
            cache_drain(name)?;
            // seek_read move o cursor do arquivo; o pread não pode mover.
            let before = f.stream_position().map_err(|e| io_errno(&e))?;
            let n = f.seek_read(buf, off).map_err(|e| io_errno(&e))?;
            f.seek(SeekFrom::Start(before)).map_err(|e| io_errno(&e))?;
            Ok(n)
        }
        Fd::Ram {
            node,
            readable: true,
            ..
        } => Ok(node.read_at(off, buf)),
        Fd::Dev { dev, .. } => Ok(read_device(*dev, buf)),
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
                    if let Err(e) = cache_drain(name) {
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
            write,
            without_wait,
            ino,
        } => Fd::Pipe {
            f: Arc::clone(f),
            write: *write,
            without_wait: Arc::clone(without_wait),
            ino: *ino,
        },
        Fd::Stdin => Fd::Stdin,
        Fd::Stdout => Fd::Stdout,
        Fd::Stderr => Fd::Stderr,
        Fd::File {
            mark,
            f,
            name,
            append,
            readable,
            writable,
        } => {
            let f = f.try_clone()?;
            Fd::File {
                mark: mark.duplicate(Some(&f)),
                f,
                name: name.clone(),
                append: *append,
                readable: *readable,
                writable: *writable,
            }
        }
        Fd::Dir {
            mark,
            entries,
            pos,
            name,
        } => Fd::Dir {
            mark: mark.duplicate(None),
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
        Fd::Signals(m, n) => Fd::Signals(Arc::clone(m), Arc::clone(n)),
        Fd::Socket(s) => Fd::Socket(Arc::clone(s)),
        Fd::Object(o) => Fd::Object(Arc::clone(o)),
        Fd::Dev { dev, name } => Fd::Dev {
            dev: *dev,
            name: name.clone(),
        },
        Fd::Ram {
            node,
            pos,
            mark,
            readable,
            writable,
            append,
            name,
        } => Fd::Ram {
            node: Arc::clone(node),
            pos: Arc::clone(pos),
            mark: mark.duplicate(None),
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
        let mut free_slot = false;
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
                write,
                without_wait,
                ..
            } => {
                free_slot = without_wait.load(Ordering::Relaxed);
                (!*write, *write, false)
            }
            Fd::Socket(s) => {
                free_slot = s.without_wait.load(Ordering::Relaxed);
                (true, true, false)
            }
            Fd::Signals(_, without_wait) => {
                free_slot = without_wait.load(Ordering::Relaxed);
                (true, true, false)
            }
            Fd::Object(o) => {
                free_slot = o.without_wait.load(Ordering::Relaxed);
                let (read, write) = o.access();
                (read, write, false)
            }
            Fd::Stdin | Fd::Dir { .. } | Fd::Mem { .. } => (true, false, false),
            Fd::Stdout | Fd::Stderr | Fd::Dev { .. } | Fd::Epoll(_) => (true, true, false),
        };
        let acc = match (r, w) {
            (true, true) => O_RDWR,
            (false, true) => O_WRONLY,
            _ => 0,
        };
        acc | if a { O_APPEND } else { 0 } | if free_slot { O_NONBLOCK } else { 0 }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(prefixes: &[&str]) -> Table {
        let list: Vec<String> = prefixes.iter().map(|p| p.to_string()).collect();
        new_table(PathBuf::from("raiz"), &list)
    }

    #[test]
    fn norm_removes_dot_and_repeated_slashes() {
        assert_eq!(norm("/tmp//a/./b").as_deref(), Some("/tmp/a/b"));
        assert_eq!(norm("/").as_deref(), Some("/"));
        assert_eq!(norm("/tmp/../etc"), None);
    }

    #[test]
    fn ram_only_takes_the_whole_prefix() {
        let t = table(&["/tmp"]);
        assert_eq!(ram_key(&t, "/tmp/x").as_deref(), Some("/tmp/x"));
        assert_eq!(ram_key(&t, "/tmp").as_deref(), Some("/tmp"));
        // "/tmpx" é outro nome, não está dentro de /tmp.
        assert_eq!(ram_key(&t, "/tmpx/y"), None);
        assert_eq!(ram_key(&t, "/etc/passwd"), None);
        assert_eq!(ram_key(&t, "/tmp/../etc"), None);
    }

    #[test]
    fn ram_directory_lists_only_direct_children() {
        let t = table(&["/tmp"]);
        let dir = RamEntry::Dir(RamNode::with_mode(S_IFDIR | 0o755));
        t.ram.insert("/tmp/a".into(), dir);
        t.ram
            .insert("/tmp/a/b.txt".into(), RamEntry::File(RamNode::new()));
        t.ram
            .insert("/tmp/c".into(), RamEntry::File(RamNode::new()));
        assert!(ram_is_dir(&t, "/tmp"));
        assert!(ram_is_dir(&t, "/tmp/a"));
        assert!(!ram_is_dir(&t, "/tmp/c"));
        let names: Vec<_> = ram_list(&t, "/tmp").into_iter().map(|e| e.0).collect();
        assert_eq!(names, [".", "..", "a", "c"]);
    }

    #[test]
    fn names_forbidden_on_ntfs_do_not_leave_the_root() {
        let p = resolve(Path::new("raiz"), "/C:/a\\..\\b").unwrap();
        assert!(p.starts_with("raiz"));
        assert_eq!(p.components().count(), 3);
        assert_eq!(host_name(&name_host("12:30?")), "12:30?");
    }

    #[test]
    fn ram_write_extends_with_zeros_and_reads_back() {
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
