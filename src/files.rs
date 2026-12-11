//! Tabela de descritores de arquivo do convidado.
//! Caminhos do convidado são resolvidos dentro da pasta da imagem (a raiz "/" do convidado).
//! Componentes ".." e prefixos de unidade (C:) são recusados.

use crate::sys::errno::{EACCES, EBADF, EINVAL, EMFILE, ENOENT, ENOTDIR};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

const MAX_FDS: usize = 256;

pub enum Fd {
    Stdin,
    Stdout,
    Stderr,
    File(File),
    /// Diretório: entradas listadas na abertura e posição de leitura do getdents64.
    Dir {
        entries: Vec<(String, bool)>,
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

fn io_errno(e: &io::Error) -> i64 {
    match e.kind() {
        io::ErrorKind::NotFound => -ENOENT,
        io::ErrorKind::PermissionDenied => -EACCES,
        _ => -EINVAL,
    }
}

/// Metadados de um caminho do convidado: (é diretório, tamanho).
pub fn stat_path(guest: &str) -> Result<(bool, u64), i64> {
    let path = with(|t| resolve(&t.root, guest))?;
    match std::fs::metadata(&path) {
        Ok(m) => Ok((m.is_dir(), m.len())),
        Err(e) => Err(io_errno(&e)),
    }
}

/// Abre `guest` somente leitura (arquivo ou diretório). Devolve o novo fd.
pub fn open_read(guest: &str) -> i64 {
    with(|t| {
        let path = match resolve(&t.root, guest) {
            Ok(p) => p,
            Err(e) => return e,
        };
        let entry = if path.is_dir() {
            match list_dir(&path) {
                Ok(entries) => Fd::Dir { entries, pos: 0 },
                Err(e) => return io_errno(&e),
            }
        } else {
            match File::open(&path) {
                Ok(f) => Fd::File(f),
                Err(e) => return io_errno(&e),
            }
        };
        install(&mut t.fds, entry)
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

/// read(fd, buf, n) sobre arquivos e stdin.
pub fn read(fd: u64, buf: &mut [u8]) -> i64 {
    with_fd(fd, |entry| match entry {
        Fd::Stdin => io::stdin().read(buf).map_or(-EBADF, |n| n as i64),
        Fd::File(f) => f.read(buf).map_or(-EINVAL, |n| n as i64),
        Fd::Stdout | Fd::Stderr | Fd::Dir { .. } => -EBADF,
    })
    .unwrap_or_else(|e| e)
}

pub fn lseek(fd: u64, off: i64, whence: u64) -> i64 {
    let pos = match whence {
        0 => SeekFrom::Start(off.max(0) as u64),
        1 => SeekFrom::Current(off),
        2 => SeekFrom::End(off),
        _ => return -EINVAL,
    };
    with_fd(fd, |entry| match entry {
        Fd::File(f) => f.seek(pos).map_or(-EINVAL, |p| p as i64),
        _ => -EINVAL,
    })
    .unwrap_or_else(|e| e)
}
