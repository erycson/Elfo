//! Tabela de descritores de arquivo do convidado.
//! Caminhos do convidado são resolvidos dentro da pasta da imagem (a raiz "/" do convidado).
//! Componentes ".." e prefixos de unidade (C:) são recusados. /proc é virtual (src/procfs.rs).
//! Arquivos são gravados no disco de verdade: a RAM só guarda o que o convidado mapeou.

use crate::procfs;
use crate::sys::errno::{EACCES, EBADF, EEXIST, EINVAL, EISDIR, EMFILE, ENOENT, ENOTDIR};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::FileExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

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
        /// Identidade (st_ino) calculada na abertura: evita hash do caminho em cada fstat.
        ino: u64,
    },
    /// Diretório: entradas listadas na abertura e posição de leitura do getdents64.
    Dir {
        entries: Vec<(String, bool)>,
        pos: usize,
    },
    /// Arquivo virtual de /proc: conteúdo gerado na abertura.
    Mem {
        data: Vec<u8>,
        pos: usize,
    },
}

struct Table {
    root: PathBuf,
    fds: Vec<Option<Fd>>,
}

static TABLE: Mutex<Option<Table>> = Mutex::new(None);

/// Inicializa a tabela com stdin/stdout/stderr e a raiz do convidado.
pub fn init(root: PathBuf) {
    let fds = vec![Some(Fd::Stdin), Some(Fd::Stdout), Some(Fd::Stderr)];
    *TABLE.lock().expect("mutex de arquivos envenenado") = Some(Table { root, fds });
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
        return match procfs::content(guest) {
            Some(data) => Ok((false, data.len() as u64, ident(Path::new(guest)))),
            None => Err(-ENOENT),
        };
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
        if acc != 0 {
            return -EACCES;
        }
        return match procfs::content(guest) {
            Some(data) => with(|t| install(&mut t.fds, Fd::Mem { data, pos: 0 })),
            None => -ENOENT,
        };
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
                install(&mut t.fds, Fd::File { f, path, ino })
            }
            // Diretório não abre como arquivo no Windows: só se consulta is_dir após a falha,
            // para não pagar um stat extra em cada open de arquivo comum.
            Err(_) if path.is_dir() => {
                if acc != 0 {
                    return -EISDIR;
                }
                match list_dir(&path) {
                    Ok(entries) => install(&mut t.fds, Fd::Dir { entries, pos: 0 }),
                    Err(e) => io_errno(&e),
                }
            }
            Err(e) => io_errno(&e),
        }
    })
}

/// unlink(guest): remove um arquivo (não diretório) da raiz do convidado.
pub fn unlink(guest: &str) -> i64 {
    if is_proc(guest) {
        return -EACCES;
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
        Fd::Dir { entries, pos } => {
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
        Fd::Mem { data, pos } => {
            let n = buf.len().min(data.len().saturating_sub(*pos));
            buf[..n].copy_from_slice(&data[*pos..*pos + n]);
            *pos += n;
            n as i64
        }
        Fd::Stdout | Fd::Stderr | Fd::Dir { .. } => -EBADF,
    })
    .unwrap_or_else(|e| e)
}

/// write(fd, data) para arquivos do host (stdout/stderr são tratados em sys::io).
pub fn write(fd: u64, data: &[u8]) -> i64 {
    with_fd(fd, |entry| match entry {
        Fd::File { f, .. } => f.write(data).map_or(-EINVAL, |n| n as i64),
        _ => -EBADF,
    })
    .unwrap_or_else(|e| e)
}

/// pwrite: grava em `off` sem mexer na posição do descritor.
pub fn pwrite(fd: u64, off: u64, data: &[u8]) -> Result<usize, i64> {
    with_fd(fd, |entry| match entry {
        Fd::File { f, .. } => f.seek_write(data, off).map_err(|e| io_errno(&e)),
        _ => Err(-EBADF),
    })?
}

/// ftruncate: redimensiona um arquivo aberto para gravação.
pub fn truncate(fd: u64, len: u64) -> i64 {
    with_fd(fd, |entry| match entry {
        Fd::File { f, .. } => f.set_len(len).map_or_else(|e| io_errno(&e), |()| 0),
        _ => -EINVAL,
    })
    .unwrap_or_else(|e| e)
}

/// Metadados de um descritor: (é diretório, tamanho, identidade). Sem clonar o caminho.
pub fn fstat_info(fd: u64) -> Result<(bool, u64, u64), i64> {
    with_fd(fd, |entry| match entry {
        Fd::File { f, ino, .. } => f
            .metadata()
            .map(|m| (m.is_dir(), m.len(), *ino))
            .map_err(|_| -EINVAL),
        Fd::Mem { data, .. } => Ok((false, data.len() as u64, 0)),
        Fd::Dir { .. } => Ok((true, 0, 0)),
        Fd::Stdin | Fd::Stdout | Fd::Stderr => Ok((false, 0, 0)),
    })?
}

/// Caminho do host de um descritor de arquivo (None se não for arquivo do host).
pub fn host_file_path(fd: u64) -> Option<PathBuf> {
    with_fd(fd, |entry| match entry {
        Fd::File { path, .. } => Some(path.clone()),
        _ => None,
    })
    .ok()
    .flatten()
}

/// pread: lê em `off` sem mexer na posição do descritor (usado pelo mmap de arquivo).
pub fn pread(fd: u64, off: u64, buf: &mut [u8]) -> Result<usize, i64> {
    with_fd(fd, |entry| match entry {
        Fd::File { f, .. } => f.seek_read(buf, off).map_err(|e| io_errno(&e)),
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
        Fd::Mem { data, pos } => {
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
        Fd::File { f, path, ino } => Fd::File {
            f: f.try_clone()?,
            path: path.clone(),
            ino: *ino,
        },
        Fd::Dir { entries, pos } => Fd::Dir {
            entries: entries.clone(),
            pos: *pos,
        },
        Fd::Mem { data, pos } => Fd::Mem {
            data: data.clone(),
            pos: *pos,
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
    })
    .unwrap_or(false)
}
