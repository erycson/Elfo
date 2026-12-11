//! Syscalls de arquivo: openat, read, close, lseek, fstat, newfstatat, fcntl, getcwd.

use super::errno::{EBADF, EFAULT, EINVAL, ERANGE};
use super::io;
use crate::files;
use crate::mem;
use crate::procfs;

const CHUNK: usize = 64 << 10;

const AT_EMPTY_PATH: u64 = 0x1000;
const O_RDONLY: u64 = 0;
const O_RDWR: u64 = 2;
const F_DUPFD: u64 = 0;
const F_GETFD: u64 = 1;
const F_DUPFD_CLOEXEC: u64 = 1030;
const F_SETFD: u64 = 2;
const F_GETFL: u64 = 3;
const F_SETFL: u64 = 4;
const S_IFCHR: u32 = 0o020000;
const S_IFREG: u32 = 0o100000;
const S_IFDIR: u32 = 0o040000;
const STAT_SIZE: usize = 144;

/// Lê o caminho C do convidado, rejeitando ponteiro nulo.
fn guest_path(addr: u64) -> Result<String, i64> {
    if addr == 0 {
        return Err(-EFAULT);
    }
    // SAFETY: o convidado passa um ponteiro para string terminada em NUL (limitada a 4096).
    Ok(unsafe { mem::cstr(addr, 4096) })
}

/// openat: `dirfd` é ignorado; todo caminho é relativo à raiz do convidado.
pub fn openat(_dirfd: u64, path: u64, flags: u64) -> i64 {
    match guest_path(path) {
        Ok(p) => files::open(&p, flags),
        Err(e) => e,
    }
}

/// pread64(fd, buf, count, off): lê sem mudar a posição do descritor.
pub fn pread64(fd: u64, buf: u64, count: u64, off: u64) -> i64 {
    if count == 0 {
        return 0;
    }
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: buf/count vêm do convidado, que deve passar um intervalo gravável.
    let data = unsafe { mem::slice_mut(buf, count as usize) };
    match files::pread(fd, off, data) {
        Ok(n) => n as i64,
        Err(e) => e,
    }
}

/// pwrite64(fd, buf, count, off): grava sem mudar a posição do descritor.
pub fn pwrite64(fd: u64, buf: u64, count: u64, off: u64) -> i64 {
    if count == 0 {
        return 0;
    }
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: buf/count vêm do convidado, que deve passar um intervalo legível.
    let data = unsafe { mem::slice(buf, count as usize) };
    match files::pwrite(fd, off, data) {
        Ok(n) => n as i64,
        Err(e) => e,
    }
}

pub fn ftruncate(fd: u64, len: u64) -> i64 {
    files::truncate(fd, len)
}

pub fn unlink(path: u64) -> i64 {
    match guest_path(path) {
        Ok(p) => files::unlink(&p),
        Err(e) => e,
    }
}

/// unlinkat: só remove arquivos (sem AT_REMOVEDIR); o dirfd é ignorado como no openat.
pub fn unlinkat(_dirfd: u64, path: u64, flags: u64) -> i64 {
    if flags != 0 {
        return -EINVAL;
    }
    unlink(path)
}

pub fn read(fd: u64, buf: u64, count: u64) -> i64 {
    if count == 0 {
        return 0;
    }
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: buf/count vêm do convidado, que deve passar um intervalo gravável.
    let dst = unsafe { mem::slice_mut(buf, count as usize) };
    files::read(fd, dst)
}

/// readv(fd, iov, cnt): lê em cada bloco do vetor, parando na primeira leitura curta.
pub fn readv(fd: u64, iov: u64, cnt: u64) -> i64 {
    let mut total = 0i64;
    for i in 0..cnt {
        // SAFETY: o array iov do convidado tem cnt entradas de 16 bytes (base, len).
        let (base, len) = unsafe { (mem::read(iov + i * 16, 8), mem::read(iov + i * 16 + 8, 8)) };
        let r = read(fd, base, len);
        if r < 0 {
            return if total == 0 { r } else { total };
        }
        total += r;
        if (r as u64) < len {
            break;
        }
    }
    total
}

pub fn getdents64(fd: u64, buf: u64, count: u64) -> i64 {
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: buf/count vêm do convidado, que deve passar um intervalo gravável.
    let dst = unsafe { mem::slice_mut(buf, count as usize) };
    files::getdents64(fd, dst)
}

pub fn close(fd: u64) -> i64 {
    files::close(fd)
}

pub fn lseek(fd: u64, off: u64, whence: u64) -> i64 {
    files::lseek(fd, off as i64, whence)
}

/// fstat(fd, statbuf). Stdio é tratado como dispositivo de caracteres.
pub fn fstat(fd: u64, statbuf: u64) -> i64 {
    if fd <= 2 {
        return write_stat(statbuf, S_IFCHR | 0o620, 0, fd + 1);
    }
    match files::fstat_info(fd) {
        Ok((is_dir, size, ino)) => write_stat(statbuf, mode_of(is_dir), size, ino),
        Err(e) => e,
    }
}

/// access(path, mode): existência do caminho. O Windows não tem bits de permissão POSIX aqui,
/// então F_OK/R_OK/W_OK/X_OK valem só para "o caminho existe".
pub fn access(path: u64, _mode: u64) -> i64 {
    let p = match guest_path(path) {
        Ok(p) => p,
        Err(e) => return e,
    };
    match files::stat_path(&p) {
        Ok(_) => 0,
        Err(e) => e,
    }
}

/// readlink(path, buf, size): só os links de /proc são suportados.
pub fn readlink(path: u64, buf: u64, size: u64) -> i64 {
    let p = match guest_path(path) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let Some(target) = procfs::link(&p) else {
        return -EINVAL;
    };
    let n = target.len().min(size as usize);
    if n > 0 && buf == 0 {
        return -EFAULT;
    }
    // SAFETY: buf/size vêm do convidado, que deve passar um intervalo gravável.
    unsafe { mem::slice_mut(buf, n) }.copy_from_slice(&target.as_bytes()[..n]);
    n as i64
}

/// newfstatat(dirfd, path, statbuf, flags): com AT_EMPTY_PATH age como fstat sobre dirfd.
pub fn newfstatat(dirfd: u64, path: u64, statbuf: u64, flags: u64) -> i64 {
    if flags & AT_EMPTY_PATH != 0 {
        return fstat(dirfd, statbuf);
    }
    let p = match guest_path(path) {
        Ok(p) => p,
        Err(e) => return e,
    };
    match files::stat_path(&p) {
        Ok((is_dir, size, ino)) => write_stat(statbuf, mode_of(is_dir), size, ino),
        Err(e) => e,
    }
}

fn mode_of(is_dir: bool) -> u32 {
    if is_dir {
        S_IFDIR | 0o755
    } else {
        S_IFREG | 0o644
    }
}

/// Preenche `struct stat` do x86-64 (144 bytes): st_mode em 24 e st_size em 48.
fn write_stat(buf: u64, mode: u32, size: u64, ino: u64) -> i64 {
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: buf aponta para uma struct stat de 144 bytes no convidado.
    let dst = unsafe { mem::slice_mut(buf, STAT_SIZE) };
    dst.fill(0);
    dst[0..8].copy_from_slice(&1u64.to_le_bytes()); // st_dev: um único volume lógico
    dst[8..16].copy_from_slice(&ino.to_le_bytes()); // st_ino: identidade do arquivo
    dst[16..24].copy_from_slice(&1u64.to_le_bytes()); // st_nlink
    dst[24..28].copy_from_slice(&mode.to_le_bytes());
    dst[48..56].copy_from_slice(&size.to_le_bytes());
    dst[56..64].copy_from_slice(&4096u64.to_le_bytes()); // st_blksize
    0
}

/// sendfile(out, in, offset, count): copia de `in` para `out` por um buffer no host.
/// Só `offset` nulo é suportado (o descritor de entrada avança normalmente).
pub fn sendfile(out_fd: u64, in_fd: u64, offset: u64, count: u64) -> i64 {
    if offset != 0 {
        return -EINVAL;
    }
    let mut buf = vec![0u8; (count as usize).min(CHUNK)];
    let mut total = 0i64;
    let mut left = count as usize;
    while left > 0 {
        let want = left.min(buf.len());
        let n = files::read(in_fd, &mut buf[..want]);
        if n < 0 {
            return if total == 0 { n } else { total };
        }
        if n == 0 {
            break;
        }
        let w = io::write_bytes(out_fd, &buf[..n as usize]);
        if w < 0 {
            return if total == 0 { w } else { total };
        }
        total += w;
        left -= n as usize;
    }
    total
}

pub fn dup(fd: u64) -> i64 {
    files::dup(fd, 0)
}

pub fn dup2(old: u64, new: u64) -> i64 {
    files::dup2(old, new)
}

pub fn fcntl(fd: u64, cmd: u64, arg: u64) -> i64 {
    match cmd {
        F_DUPFD | F_DUPFD_CLOEXEC => files::dup(fd, arg),
        F_GETFD | F_SETFD | F_SETFL => 0,
        F_GETFL => {
            if files::with_fd(fd, |_| ()).is_err() {
                -EBADF
            } else if files::is_writable(fd) {
                O_RDWR as i64
            } else {
                O_RDONLY as i64
            }
        }
        _ => -EINVAL,
    }
}

/// getcwd(buf, size): o diretório corrente do convidado é sempre "/".
pub fn getcwd(buf: u64, size: u64) -> i64 {
    if size < 2 {
        return -ERANGE;
    }
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: buf/size vêm do convidado e devem ser gravável.
    let dst = unsafe { mem::slice_mut(buf, 2) };
    dst.copy_from_slice(b"/\0");
    2
}
