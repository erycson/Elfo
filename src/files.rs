//! Tabela de descritores de arquivo do convidado.
//! Caminhos do convidado são resolvidos dentro da pasta da imagem (a raiz "/" do convidado).
//! Componentes ".." e prefixos de unidade (C:) são recusados. /proc é virtual (src/procfs.rs).
//! Arquivos são gravados no disco de verdade: a RAM só guarda o que o convidado mapeou.

use crate::procfs;
use crate::ram::RamNode;
use crate::section::{self, Section};
use crate::sys::errno::{
    EACCES, EBADF, EEXIST, EINVAL, EISDIR, EMFILE, ENOENT, ENOTDIR, EOPNOTSUPP,
};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::FileExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::HANDLE;

const MAX_FDS: usize = 256;

const O_WRONLY: u64 = 1;
const O_ACCMODE: u64 = 3;
const O_CREAT: u64 = 0o100;
const O_EXCL: u64 = 0o200;
const O_TRUNC: u64 = 0o1000;
const O_APPEND: u64 = 0o2000;

pub enum Fd {
    Stdin,
    Stdout,
    Stderr,
    /// Arquivo do host; `path` é o caminho do host, usado pelo write-back de mmap compartilhado.
    File {
        f: File,
        path: PathBuf,
        /// Caminho do convidado (normalizado) usado para /proc/<pid>/fd/N.
        name: String,
        /// Identidade (st_ino) calculada na abertura: evita hash do caminho em cada fstat.
        ino: u64,
    },
    /// Diretório: entradas listadas na abertura e posição de leitura do getdents64.
    Dir {
        entries: Vec<(String, bool)>,
        pos: usize,
        name: String,
    },
    /// Arquivo em RAM (prefixo configurado em ELFO_TMPFS). `pos` é compartilhado entre
    /// duplicatas, como o cursor de um descritor no Linux.
    Ram {
        node: Node,
        pos: Arc<Mutex<u64>>,
        readable: bool,
        writable: bool,
        append: bool,
        ino: u64,
        name: String,
    },
    /// Arquivo virtual de /proc: conteúdo gerado na abertura.
    Mem {
        data: Vec<u8>,
        pos: usize,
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
    /// Arquivos em RAM, pela chave do caminho do convidado normalizado.
    ram: BTreeMap<String, Node>,
}

static TABLE: Mutex<Option<Table>> = Mutex::new(None);

/// Inicializa a tabela com stdin/stdout/stderr, a raiz do convidado e os prefixos em RAM.
pub fn init(root: PathBuf, tmpfs: &[String]) {
    let fds = vec![Some(Fd::Stdin), Some(Fd::Stdout), Some(Fd::Stderr)];
    let tmpfs = tmpfs.iter().filter_map(|p| norm(p)).collect();
    *TABLE.lock().expect("mutex de arquivos envenenado") = Some(Table {
        root,
        fds,
        tmpfs,
        ram: BTreeMap::new(),
    });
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
/// Devolve None se houver ".." ou prefixo de unidade (esses são recusados em `resolve`).
fn norm(guest: &str) -> Option<String> {
    let mut out = String::new();
    for comp in Path::new(guest).components() {
        match comp {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(name) => {
                out.push('/');
                out.push_str(&name.to_string_lossy());
            }
            Component::ParentDir | Component::Prefix(_) => return None,
        }
    }
    if out.is_empty() {
        out.push('/');
    }
    Some(out)
}

/// Chave em RAM se `guest` está em um prefixo configurado; None se é do disco.
fn ram_key(t: &Table, guest: &str) -> Option<String> {
    let key = norm(guest)?;
    let inside = t.tmpfs.iter().any(|pre| {
        key == *pre
            || (key.starts_with(pre.as_str()) && key.as_bytes().get(pre.len()) == Some(&b'/'))
    });
    inside.then_some(key)
}

/// Diretório em RAM: é um prefixo, ou algum arquivo em RAM está abaixo dele.
fn ram_is_dir(t: &Table, key: &str) -> bool {
    t.tmpfs.iter().any(|pre| pre == key)
        || t.ram
            .keys()
            .any(|k| k.starts_with(key) && k.as_bytes().get(key.len()) == Some(&b'/'))
}

/// Entradas diretas de um diretório em RAM (subdiretórios implícitos, arquivos).
fn ram_list(t: &Table, key: &str) -> Vec<(String, bool)> {
    let prefix = if key == "/" {
        "/".to_string()
    } else {
        format!("{key}/")
    };
    let mut names: BTreeMap<String, bool> = BTreeMap::new();
    for k in t.ram.keys() {
        if let Some(rest) = k.strip_prefix(&prefix) {
            match rest.split_once('/') {
                Some((dir, _)) => {
                    names.entry(dir.to_string()).or_insert(true);
                }
                None => {
                    names.insert(rest.to_string(), false);
                }
            }
        }
    }
    let mut entries = vec![(".".to_string(), true), ("..".to_string(), true)];
    entries.extend(names);
    entries
}

fn with<T>(f: impl FnOnce(&mut Table) -> T) -> T {
    let mut g = TABLE.lock().expect("mutex de arquivos envenenado");
    f(g.as_mut().expect("files::init nao foi chamado"))
}

/// Converte um caminho do convidado em caminho do Windows dentro da raiz.
pub fn resolve(root: &Path, guest: &str) -> Result<PathBuf, i64> {
    let mut out = root.to_path_buf();
    for comp in Path::new(guest).components() {
        match comp {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(name) => out.push(name),
            Component::ParentDir | Component::Prefix(_) => return Err(-EACCES),
        }
    }
    Ok(out)
}

/// Caminho do host de um caminho do convidado (usado pelo loader para o interpretador).
pub fn host_path(guest: &str) -> Result<PathBuf, String> {
    let root = with(|t| t.root.clone());
    resolve(&root, guest).map_err(|e| format!("caminho {guest} recusado (errno {e})"))
}

fn io_errno(e: &io::Error) -> i64 {
    match e.kind() {
        io::ErrorKind::NotFound => -ENOENT,
        io::ErrorKind::PermissionDenied => -EACCES,
        io::ErrorKind::AlreadyExists => -EEXIST,
        _ => -EINVAL,
    }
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

/// Metadados de um caminho do convidado: (é diretório, tamanho, identidade).
pub fn stat_path(guest: &str) -> Result<(bool, u64, u64), i64> {
    if is_proc(guest) {
        return stat_proc(guest);
    }
    if let Some(key) = with(|t| ram_key(t, guest)) {
        return with(|t| match t.ram.get(&key) {
            Some(n) => Ok((false, n.size(), ident(Path::new(&key)))),
            None if ram_is_dir(t, &key) => Ok((true, 0, ident(Path::new(&key)))),
            None => Err(-ENOENT),
        });
    }
    let path = with(|t| resolve(&t.root, guest))?;
    match std::fs::metadata(&path) {
        Ok(m) => Ok((m.is_dir(), m.len(), ident(&path))),
        Err(e) => Err(io_errno(&e)),
    }
}

/// open(guest, flags): arquivo, diretório (só leitura) ou arquivo de /proc (só leitura).
/// Flags de escrita (O_WRONLY, O_RDWR, O_CREAT, O_EXCL, O_TRUNC, O_APPEND) vão para o host.
pub fn open(guest: &str, flags: u64) -> i64 {
    let acc = flags & O_ACCMODE;
    if is_proc(guest) {
        return open_proc(guest, flags);
    }
    if let Some(key) = with(|t| ram_key(t, guest)) {
        return open_ram(&key, flags);
    }
    with(|t| {
        let path = match resolve(&t.root, guest) {
            Ok(p) => p,
            Err(e) => return e,
        };
        let writing = acc != 0;
        let mut o = OpenOptions::new();
        o.read(acc != O_WRONLY);
        if writing {
            if flags & O_CREAT != 0 {
                if flags & O_EXCL != 0 {
                    o.create_new(true);
                } else {
                    o.create(true);
                }
            }
            o.write(true)
                .truncate(flags & O_TRUNC != 0)
                .append(flags & O_APPEND != 0);
        }
        match o.open(&path) {
            Ok(f) => {
                let ino = ident(&path);
                let name = nome_guest(guest);
                install(&mut t.fds, Fd::File { f, path, name, ino })
            }
            // Diretório não abre como arquivo no Windows: só se consulta is_dir após a falha,
            // para não pagar um stat extra em cada open de arquivo comum.
            Err(_) if path.is_dir() => {
                if acc != 0 {
                    return -EISDIR;
                }
                match list_dir(&path) {
                    Ok(entries) => install(
                        &mut t.fds,
                        Fd::Dir {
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
    })
}

/// Abertura de um caminho em RAM (ver `ram_key`).
fn open_ram(key: &str, flags: u64) -> i64 {
    let acc = flags & O_ACCMODE;
    let writing = acc != 0;
    let ino = ident(Path::new(key));
    with(|t| {
        let existing = t.ram.get(key).cloned();
        let node = match existing {
            Some(n) => {
                if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
                    return -EEXIST;
                }
                n
            }
            None if ram_is_dir(t, key) => {
                if writing {
                    return -EISDIR;
                }
                let entries = ram_list(t, key);
                return install(
                    &mut t.fds,
                    Fd::Dir {
                        entries,
                        pos: 0,
                        name: key.to_string(),
                    },
                );
            }
            None => {
                if flags & O_CREAT == 0 {
                    return -ENOENT;
                }
                let n: Node = RamNode::new();
                t.ram.insert(key.to_string(), Arc::clone(&n));
                n
            }
        };
        if writing && flags & O_TRUNC != 0 {
            let _ = node.set_len(0);
        }
        install(
            &mut t.fds,
            Fd::Ram {
                node,
                pos: Arc::new(Mutex::new(0)),
                readable: acc != O_WRONLY,
                writable: writing,
                append: flags & O_APPEND != 0,
                ino,
                name: key.to_string(),
            },
        )
    })
}

/// Lê de um arquivo em RAM a partir de `*pos` e avança o cursor.
fn ram_read(node: &Node, pos: &Mutex<u64>, buf: &mut [u8]) -> i64 {
    let mut p = pos.lock().expect("mutex de cursor envenenado");
    let n = node.read_at(*p, buf);
    *p += n as u64;
    n as i64
}

/// unlink(guest): remove um arquivo (não diretório) da raiz do convidado.
pub fn unlink(guest: &str) -> i64 {
    if is_proc(guest) {
        return -EACCES;
    }
    if let Some(key) = with(|t| ram_key(t, guest)) {
        return with(|t| {
            if t.ram.remove(&key).is_some() {
                0
            } else if ram_is_dir(t, &key) {
                -EISDIR
            } else {
                -ENOENT
            }
        });
    }
    with(|t| {
        let path = match resolve(&t.root, guest) {
            Ok(p) => p,
            Err(e) => return e,
        };
        if path.is_dir() {
            return -EISDIR;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => 0,
            Err(e) => io_errno(&e),
        }
    })
}

/// Lista um diretório com "." e ".." primeiro (como o Linux), depois por nome.
fn list_dir(path: &Path) -> io::Result<Vec<(String, bool)>> {
    let mut names = Vec::new();
    for e in std::fs::read_dir(path)? {
        let e = e?;
        let is_dir = e.file_type()?.is_dir();
        names.push((e.file_name().to_string_lossy().into_owned(), is_dir));
    }
    names.sort();
    let mut entries = vec![(".".to_string(), true), ("..".to_string(), true)];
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
                let (name, is_dir) = &entries[*pos];
                let reclen = (19 + name.len() + 1 + 7) & !7;
                if off + reclen > buf.len() {
                    break;
                }
                let rec = &mut buf[off..off + reclen];
                rec.fill(0);
                rec[0..8].copy_from_slice(&((*pos + 1) as u64).to_le_bytes()); // d_ino
                rec[8..16].copy_from_slice(&((*pos + 1) as i64).to_le_bytes()); // d_off
                rec[16..18].copy_from_slice(&(reclen as u16).to_le_bytes());
                rec[18] = if *is_dir { 4 } else { 8 }; // DT_DIR / DT_REG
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

pub fn close(fd: u64) -> i64 {
    with(|t| match t.fds.get_mut(fd as usize) {
        Some(slot @ Some(_)) => {
            *slot = None;
            0
        }
        _ => -EBADF,
    })
}

/// Executa `f` sobre o descritor `fd`. Erro -EBADF se o descritor não existir.
pub fn with_fd<T>(fd: u64, f: impl FnOnce(&mut Fd) -> T) -> Result<T, i64> {
    with(|t| match t.fds.get_mut(fd as usize) {
        Some(Some(entry)) => Ok(f(entry)),
        _ => Err(-EBADF),
    })
}

/// read(fd, buf, n).
pub fn read(fd: u64, buf: &mut [u8]) -> i64 {
    with_fd(fd, |entry| match entry {
        Fd::Stdin => io::stdin().read(buf).map_or(-EBADF, |n| n as i64),
        Fd::File { f, .. } => f.read(buf).map_or(-EINVAL, |n| n as i64),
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
        Fd::Ram { .. } => -EBADF,
        Fd::Stdout | Fd::Stderr | Fd::Dir { .. } => -EBADF,
    })
    .unwrap_or_else(|e| e)
}

/// write(fd, data) para arquivos do host (stdout/stderr são tratados em sys::io).
pub fn write(fd: u64, data: &[u8]) -> i64 {
    with_fd(fd, |entry| match entry {
        Fd::File { f, .. } => f.write(data).map_or(-EINVAL, |n| n as i64),
        Fd::Ram {
            node,
            pos,
            writable: true,
            append,
            ..
        } => {
            let mut p = pos.lock().expect("mutex de cursor envenenado");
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
        _ => -EBADF,
    })
    .unwrap_or_else(|e| e)
}

/// pwrite: grava em `off` sem mexer na posição do descritor.
pub fn pwrite(fd: u64, off: u64, data: &[u8]) -> Result<usize, i64> {
    with_fd(fd, |entry| match entry {
        Fd::File { f, .. } => f.seek_write(data, off).map_err(|e| io_errno(&e)),
        Fd::Ram {
            node,
            writable: true,
            ..
        } => node.write_at(off, data),
        _ => Err(-EBADF),
    })?
}

/// ftruncate: redimensiona um arquivo aberto para gravação.
pub fn truncate(fd: u64, len: u64) -> i64 {
    with_fd(fd, |entry| match entry {
        Fd::File { f, .. } => f.set_len(len).map_or_else(|e| io_errno(&e), |()| 0),
        Fd::Ram {
            node,
            writable: true,
            ..
        } => match node.set_len(len) {
            Ok(()) => 0,
            Err(e) => e,
        },
        _ => -EINVAL,
    })
    .unwrap_or_else(|e| e)
}

const FALLOC_KEEP_SIZE: u64 = 1;
const FALLOC_PUNCH_HOLE: u64 = 2;

/// fallocate: modo 0 estende o arquivo; `PUNCH_HOLE|KEEP_SIZE` devolve a memória do trecho (só
/// arquivo em RAM). `KEEP_SIZE` sozinho é reserva antecipada, que aqui não muda nada.
pub fn fallocate(fd: u64, mode: u64, off: u64, len: u64) -> i64 {
    if (off as i64) < 0 || (len as i64) <= 0 {
        return -EINVAL;
    }
    let fura = mode == FALLOC_PUNCH_HOLE | FALLOC_KEEP_SIZE;
    if !(fura || mode == 0 || mode == FALLOC_KEEP_SIZE) {
        return -EOPNOTSUPP;
    }
    let fim = off.saturating_add(len);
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
        Fd::File { .. } if fura => -EOPNOTSUPP,
        Fd::File { f, .. } => match f.metadata() {
            Ok(m) if mode == 0 && fim > m.len() => {
                f.set_len(fim).map_or_else(|e| io_errno(&e), |()| 0)
            }
            Ok(_) => 0,
            Err(e) => io_errno(&e),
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
        Fd::File { name, .. }
        | Fd::Dir { name, .. }
        | Fd::Ram { name, .. }
        | Fd::Mem { name, .. } => name.clone(),
    }
}

/// Nome do convidado do descritor `n`; None se ele não estiver aberto.
pub fn fd_guest_name(n: u64) -> Option<String> {
    with(|t| match t.fds.get(n as usize) {
        Some(Some(e)) => Some(nome_de(e)),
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
fn stat_proc(guest: &str) -> Result<(bool, u64, u64), i64> {
    match procfs::lookup(guest) {
        Some(procfs::Entry::File(d)) => Ok((false, d.len() as u64, ident(Path::new(guest)))),
        Some(procfs::Entry::Dir(_)) => Ok((true, 0, ident(Path::new(guest)))),
        Some(procfs::Entry::Link(alvo)) if !is_proc(&alvo) => stat_path(&alvo),
        Some(procfs::Entry::Fd(n)) => fstat_info(n),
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

/// Metadados de um descritor: (é diretório, tamanho, identidade). Sem clonar o caminho.
pub fn fstat_info(fd: u64) -> Result<(bool, u64, u64), i64> {
    with_fd(fd, |entry| match entry {
        Fd::File { f, ino, .. } => f
            .metadata()
            .map(|m| (m.is_dir(), m.len(), *ino))
            .map_err(|_| -EINVAL),
        Fd::Ram { node, ino, .. } => Ok((false, node.size(), *ino)),
        Fd::Mem { data, .. } => Ok((false, data.len() as u64, 0)),
        Fd::Dir { .. } => Ok((true, 0, 0)),
        Fd::Stdin | Fd::Stdout | Fd::Stderr => Ok((false, 0, 0)),
    })?
}

/// Fonte de um mapeamento de arquivo: seção NT do próprio arquivo, ou o nó do temp FS.
#[derive(Clone)]
pub enum MapSrc {
    File(Arc<Section>),
    Ram(Arc<RamNode>),
}

/// Fonte de mapeamento para um descritor aberto. Arquivo do disco vira seção do próprio arquivo
/// (`shared && writable` exige acesso de escrita, como no Linux: EACCES se faltar).
pub fn map_source(fd: u64, shared: bool, writable: bool) -> Result<MapSrc, i64> {
    with_fd(fd, |entry| match entry {
        Fd::File { f, .. } => {
            let prot = section::file_prot(shared, writable);
            section::create_for_file(f.as_raw_handle() as HANDLE, prot)
                .map(|s| MapSrc::File(Arc::new(s)))
        }
        Fd::Ram { node, .. } => Ok(MapSrc::Ram(Arc::clone(node))),
        _ => Err(-EBADF),
    })?
}

/// pread: lê em `off` sem mexer na posição do descritor (usado pelo mmap de arquivo).
pub fn pread(fd: u64, off: u64, buf: &mut [u8]) -> Result<usize, i64> {
    with_fd(fd, |entry| match entry {
        Fd::File { f, .. } => f.seek_read(buf, off).map_err(|e| io_errno(&e)),
        Fd::Ram {
            node,
            readable: true,
            ..
        } => Ok(node.read_at(off, buf)),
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
        Fd::File { f, .. } => {
            let pos = match whence {
                0 => SeekFrom::Start(off.max(0) as u64),
                1 => SeekFrom::Current(off),
                2 => SeekFrom::End(off),
                _ => return -EINVAL,
            };
            f.seek(pos).map_or(-EINVAL, |p| p as i64)
        }
        Fd::Ram { node, pos, .. } => {
            let mut p = pos.lock().expect("mutex de cursor envenenado");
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
        _ => -EINVAL,
    })
    .unwrap_or_else(|e| e)
}

/// Cópia de um descritor (dup). Arquivos do host compartilham o cursor, como no Linux.
fn clone_entry(e: &Fd) -> io::Result<Fd> {
    Ok(match e {
        Fd::Stdin => Fd::Stdin,
        Fd::Stdout => Fd::Stdout,
        Fd::Stderr => Fd::Stderr,
        Fd::File { f, path, name, ino } => Fd::File {
            f: f.try_clone()?,
            path: path.clone(),
            name: name.clone(),
            ino: *ino,
        },
        Fd::Dir { entries, pos, name } => Fd::Dir {
            entries: entries.clone(),
            pos: *pos,
            name: name.clone(),
        },
        Fd::Mem { data, pos, name } => Fd::Mem {
            data: data.clone(),
            pos: *pos,
            name: name.clone(),
        },
        Fd::Ram {
            node,
            pos,
            readable,
            writable,
            append,
            ino,
            name,
        } => Fd::Ram {
            node: Arc::clone(node),
            pos: Arc::clone(pos),
            readable: *readable,
            writable: *writable,
            append: *append,
            ino: *ino,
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
            t.fds[i] = Some(copy);
            return i as i64;
        }
        let i = min.max(t.fds.len());
        if i >= MAX_FDS {
            return -EMFILE;
        }
        t.fds.resize_with(i, || None);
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

/// Permite ao chamador saber se o descritor foi aberto para escrita (usado por fcntl).
pub fn is_writable(fd: u64) -> bool {
    with_fd(fd, |entry| {
        matches!(entry, Fd::File { .. } | Fd::Stdout | Fd::Stderr)
            || matches!(entry, Fd::Ram { writable: true, .. })
    })
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tabela(prefixos: &[&str]) -> Table {
        Table {
            root: PathBuf::from("raiz"),
            fds: Vec::new(),
            tmpfs: prefixos.iter().filter_map(|p| norm(p)).collect(),
            ram: BTreeMap::new(),
        }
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

    fn conteudo_ram(bytes: &[u8]) -> Node {
        let n = RamNode::new();
        n.write_at(0, bytes).expect("escrita de teste");
        n
    }

    #[test]
    fn diretorio_em_ram_aparece_pelos_arquivos_abaixo() {
        let mut t = tabela(&["/tmp"]);
        t.ram.insert("/tmp/a/b.txt".into(), conteudo_ram(&[1]));
        t.ram.insert("/tmp/c".into(), RamNode::new());
        assert!(ram_is_dir(&t, "/tmp"));
        assert!(ram_is_dir(&t, "/tmp/a"));
        assert!(!ram_is_dir(&t, "/tmp/c"));
        let nomes: Vec<_> = ram_list(&t, "/tmp").into_iter().map(|e| e.0).collect();
        assert_eq!(nomes, [".", "..", "a", "c"]);
    }

    #[test]
    fn escrita_em_ram_estende_com_zeros_e_le_de_volta() {
        let n = RamNode::new();
        assert_eq!(n.write_at(2, b"ab"), Ok(2));
        assert_eq!(n.size(), 4);
        let mut buf = [0u8; 4];
        assert_eq!(n.read_at(0, &mut buf), 4);
        assert_eq!(buf, [0, 0, b'a', b'b']);
        let pos = Mutex::new(3u64);
        let mut um = [0u8; 4];
        assert_eq!(ram_read(&n, &pos, &mut um), 1);
        assert_eq!(um[0], b'b');
        assert_eq!(*pos.lock().unwrap(), 4);
    }
}
