//! Syscalls de arquivo: abrir, ler, `stat`, diretórios, nomes, atributos e tempos.

use super::errno::{EACCES, EFAULT, EINVAL, ENODATA, ENOTTY, EOPNOTSUPP, ERANGE};
use super::io;
use crate::files::ops::{self, AT_FDCWD, Change};
use crate::files::{self, S_IFMT, S_IFREG, Stat, Time};
use crate::mem;

const CHUNK: usize = 64 << 10;

const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const AT_REMOVEDIR: u64 = 0x200;
const AT_SYMLINK_FOLLOW: u64 = 0x400;
const AT_EMPTY_PATH: u64 = 0x1000;
const RENAME_NOREPLACE: u64 = 1;
const F_DUPFD: u64 = 0;
const F_GETFD: u64 = 1;
const F_SETFD: u64 = 2;
const F_GETFL: u64 = 3;
const F_SETFL: u64 = 4;
const F_GETLK: u64 = 5;
const F_SETLK: u64 = 6;
const F_SETLKW: u64 = 7;
const F_OFD_GETLK: u64 = 36;
const F_OFD_SETLK: u64 = 37;
const F_OFD_SETLKW: u64 = 38;
const F_DUPFD_CLOEXEC: u64 = 1030;
const F_ADD_SEALS: u64 = 1033;
const F_GET_SEALS: u64 = 1034;
const FD_CLOEXEC: u64 = 1;
const X_OK: u64 = 1;
const UTIME_NOW: i64 = 0x3fff_ffff;
const UTIME_OMIT: i64 = 0x3fff_fffe;
const STAT_SIZE: usize = 144;

/// Lê o caminho C do convidado, rejeitando ponteiro nulo.
pub(super) fn guest_path(addr: u64) -> Result<String, i64> {
    if addr == 0 {
        return Err(-EFAULT);
    }
    // SAFETY: o convidado passa um ponteiro para string terminada em NUL (limitada a 4096).
    Ok(unsafe { mem::cstr(addr, 4096) })
}

/// Converte o resultado interno no valor de retorno da syscall.
fn ret(r: Result<(), i64>) -> i64 {
    r.map_or_else(|e| e, |()| 0)
}

fn with_path(path: u64, f: impl FnOnce(&str) -> Result<(), i64>) -> i64 {
    ret(guest_path(path).and_then(|p| f(&p)))
}

fn with_two(a: u64, b: u64, f: impl FnOnce(&str, &str) -> Result<(), i64>) -> i64 {
    ret(guest_path(a).and_then(|a| f(&a, &guest_path(b)?)))
}

pub fn openat(dirfd: u64, path: u64, flags: u64, mode: u64) -> i64 {
    match guest_path(path) {
        Ok(p) => files::open_at(dirfd, &p, flags, mode as u32),
        Err(e) => e,
    }
}

/// creat(path, mode) = open com O_WRONLY|O_CREAT|O_TRUNC.
pub fn creat(path: u64, mode: u64) -> i64 {
    openat(AT_FDCWD, path, 0o1101, mode)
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

pub fn truncate(path: u64, len: u64) -> i64 {
    if (len as i64) < 0 {
        return -EINVAL;
    }
    with_path(path, |p| ops::truncate_path(p, len))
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
    if let Some(s) = files::socket(fd) {
        return super::network::readv(&s, iov, cnt);
    }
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

pub fn fstat(fd: u64, statbuf: u64) -> i64 {
    match files::fstat(fd) {
        Ok(s) => write_stat(statbuf, &s),
        Err(e) => e,
    }
}

/// newfstatat(dirfd, path, statbuf, flags); também serve stat e lstat.
pub fn newfstatat(dirfd: u64, path: u64, statbuf: u64, flags: u64) -> i64 {
    let p = match guest_path(path) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let r = if p.is_empty() && flags & AT_EMPTY_PATH != 0 {
        if dirfd as u32 != AT_FDCWD as u32 {
            return fstat(dirfd, statbuf);
        }
        ops::stat_at(dirfd, ".", true)
    } else {
        ops::stat_at(dirfd, &p, flags & AT_SYMLINK_NOFOLLOW == 0)
    };
    match r {
        Ok(s) => write_stat(statbuf, &s),
        Err(e) => e,
    }
}

/// Preenche `struct stat` do x86-64 (144 bytes).
fn write_stat(buf: u64, s: &Stat) -> i64 {
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: buf aponta para uma struct stat de 144 bytes no convidado.
    let dst = unsafe { mem::slice_mut(buf, STAT_SIZE) };
    dst.fill(0);
    let mut put = |off: usize, v: u64| dst[off..off + 8].copy_from_slice(&v.to_le_bytes());
    put(0, s.dev.max(1)); // st_dev
    put(8, s.ino);
    put(16, s.nlink);
    put(24, u64::from(s.mode) | u64::from(s.uid) << 32);
    put(32, u64::from(s.gid));
    put(40, s.rdev);
    put(48, s.size);
    put(56, 4096); // st_blksize
    put(64, s.blocks);
    for (off, t) in [(72, s.atime), (88, s.mtime), (104, s.ctime)] {
        put(off, t.seg as u64);
        put(off + 8, t.nano as u64);
    }
    0
}

/// access/faccessat: existência; X_OK em arquivo comum exige algum bit de execução (o convidado é
/// root, que passa nas demais permissões).
pub fn faccessat(dirfd: u64, path: u64, mode: u64, flags: u64) -> i64 {
    with_path(path, |p| {
        let s = ops::stat_at(dirfd, p, flags & AT_SYMLINK_NOFOLLOW == 0)?;
        if mode & X_OK != 0 && s.mode & S_IFMT == S_IFREG && s.mode & 0o111 == 0 {
            return Err(-EACCES);
        }
        if !crate::cred::access(&s, (mode & 7) as u32) {
            return Err(-EACCES);
        }
        Ok(())
    })
}

pub fn readlinkat(dirfd: u64, path: u64, buf: u64, size: u64) -> i64 {
    let target = match guest_path(path).and_then(|p| ops::readlink(dirfd, &p)) {
        Ok(a) => a,
        Err(e) => return e,
    };
    let n = target.len().min(size as usize);
    if n == 0 {
        return -EINVAL;
    }
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: buf/size vêm do convidado, que deve passar um intervalo gravável.
    unsafe { mem::slice_mut(buf, n) }.copy_from_slice(&target.as_bytes()[..n]);
    n as i64
}

pub fn mkdirat(dirfd: u64, path: u64, mode: u64) -> i64 {
    with_path(path, |p| ops::mkdir(dirfd, p, mode as u32))
}

pub fn rmdir(path: u64) -> i64 {
    with_path(path, |p| ops::remove(AT_FDCWD, p, true))
}

pub fn unlinkat(dirfd: u64, path: u64, flags: u64) -> i64 {
    if flags & !AT_REMOVEDIR != 0 {
        return -EINVAL;
    }
    with_path(path, |p| ops::remove(dirfd, p, flags == AT_REMOVEDIR))
}

pub fn renameat2(from_fd: u64, from: u64, para_fd: u64, para: u64, flags: u64) -> i64 {
    // RENAME_EXCHANGE e RENAME_WHITEOUT não são suportados (como em sistemas de arquivos que
    // não os implementam).
    if flags & !RENAME_NOREPLACE != 0 {
        return -EINVAL;
    }
    with_two(from, para, |a, b| {
        ops::rename(from_fd, a, para_fd, b, flags == RENAME_NOREPLACE)
    })
}

pub fn linkat(from_fd: u64, from: u64, para_fd: u64, para: u64, flags: u64) -> i64 {
    with_two(from, para, |a, b| {
        if flags & AT_SYMLINK_FOLLOW != 0 {
            let real = ops::absolute_with_links(from_fd, a, true)?;
            ops::link(AT_FDCWD, &real, para_fd, b)
        } else {
            ops::link(from_fd, a, para_fd, b)
        }
    })
}

pub fn symlinkat(target: u64, dirfd: u64, path: u64) -> i64 {
    with_two(target, path, |a, p| ops::symlink(a, dirfd, p))
}

pub fn mknodat(dirfd: u64, path: u64, mode: u64) -> i64 {
    with_path(path, |p| ops::mknod(dirfd, p, mode as u32))
}

pub fn chdir(path: u64) -> i64 {
    with_path(path, ops::chdir)
}

pub fn chroot(path: u64) -> i64 {
    with_path(path, ops::chroot)
}

pub fn fchdir(fd: u64) -> i64 {
    ret(ops::fchdir(fd))
}

pub fn getcwd(buf: u64, size: u64) -> i64 {
    let mut cwd = ops::cwd().into_bytes();
    cwd.push(0);
    if (size as usize) < cwd.len() {
        return -ERANGE;
    }
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: buf/size vêm do convidado e o intervalo é gravável.
    unsafe { mem::slice_mut(buf, cwd.len()) }.copy_from_slice(&cwd);
    cwd.len() as i64
}

pub fn chmod_at(dirfd: u64, path: u64, mode: u64) -> i64 {
    with_path(path, |p| {
        ops::change_at(dirfd, p, true, Change::Mode(mode as u32))
    })
}

pub fn fchmod(fd: u64, mode: u64) -> i64 {
    ret(ops::change_fd(fd, Change::Mode(mode as u32)))
}

pub fn chown_at(dirfd: u64, path: u64, uid: u64, gid: u64, flags: u64) -> i64 {
    let change = Change::Owner(uid as u32, gid as u32);
    let p = match guest_path(path) {
        Ok(p) => p,
        Err(e) => return e,
    };
    if p.is_empty() && flags & AT_EMPTY_PATH != 0 {
        return ret(ops::change_fd(dirfd, change));
    }
    let follow = flags & AT_SYMLINK_NOFOLLOW == 0;
    ret(ops::change_at(dirfd, &p, follow, change))
}

pub fn fchown(fd: u64, uid: u64, gid: u64) -> i64 {
    ret(ops::change_fd(fd, Change::Owner(uid as u32, gid as u32)))
}

/// Aplica tempos a (dirfd, path); `path` nulo age sobre o descritor, como no futimens.
fn change_times(dirfd: u64, path: u64, follow: bool, a: Option<Time>, m: Option<Time>) -> i64 {
    let change = Change::Times(a, m);
    if path == 0 {
        return ret(ops::change_fd(dirfd, change));
    }
    with_path(path, |p| ops::change_at(dirfd, p, follow, change))
}

/// Dois pares (segundos, fração) no endereço dado.
fn read_pairs(addr: u64) -> [(i64, i64); 2] {
    let um = |a: u64| {
        // SAFETY: o convidado passa duas estruturas de 16 bytes.
        unsafe { (mem::read(a, 8) as i64, mem::read(a + 8, 8) as i64) }
    };
    [um(addr), um(addr + 16)]
}

/// utimensat(dirfd, path, struct timespec[2], flags).
pub fn utimensat(dirfd: u64, path: u64, times: u64, flags: u64) -> i64 {
    let now = Time::now();
    let (a, m) = if times == 0 {
        (Some(now), Some(now))
    } else {
        let pair = read_pairs(times);
        let um = |(seg, nano): (i64, i64)| match nano {
            UTIME_NOW => Ok(Some(now)),
            UTIME_OMIT => Ok(None),
            0..1_000_000_000 => Ok(Some(Time { seg, nano })),
            _ => Err(-EINVAL),
        };
        match (um(pair[0]), um(pair[1])) {
            (Ok(a), Ok(m)) => (a, m),
            _ => return -EINVAL,
        }
    };
    change_times(dirfd, path, flags & AT_SYMLINK_NOFOLLOW == 0, a, m)
}

/// utimes e futimesat: struct timeval[2] (microssegundos).
pub fn futimesat(dirfd: u64, path: u64, times: u64) -> i64 {
    let (a, m) = if times == 0 {
        let t = Time::now();
        (t, t)
    } else {
        let p = read_pairs(times);
        if p.iter().any(|(_, us)| !(0..1_000_000).contains(us)) {
            return -EINVAL;
        }
        let t = |(seg, us): (i64, i64)| Time {
            seg,
            nano: us * 1000,
        };
        (t(p[0]), t(p[1]))
    };
    change_times(dirfd, path, true, Some(a), Some(m))
}

/// utime(path, struct utimbuf { actime, modtime }).
pub fn utime(path: u64, times: u64) -> i64 {
    let (a, m) = if times == 0 {
        let t = Time::now();
        (t, t)
    } else {
        // SAFETY: struct utimbuf do convidado, 16 bytes.
        let (a, m) = unsafe { (mem::read(times, 8) as i64, mem::read(times + 8, 8) as i64) };
        (Time { seg: a, nano: 0 }, Time { seg: m, nano: 0 })
    };
    change_times(AT_FDCWD, path, true, Some(a), Some(m))
}

pub fn umask(mask: u64) -> i64 {
    i64::from(ops::umask(mask as u32))
}

pub fn flock(fd: u64, op: u64) -> i64 {
    files::flock(fd, op)
}

pub fn fsync(fd: u64) -> i64 {
    files::fsync(fd)
}

/// Atributos estendidos: nenhum objeto os tem. Listar devolve vazio, ler devolve ENODATA e
/// gravar devolve EOPNOTSUPP, como num sistema de arquivos sem suporte a eles.
pub fn xattr(nr: u64, target: u64) -> i64 {
    let (set, get) = (matches!(nr, 188..=190 | 197..=199), matches!(nr, 191..=193));
    // Variantes f* recebem descritor; l* não seguem o link final.
    let exist = if matches!(nr, 190 | 193 | 196 | 199) {
        files::fstat(target).map(drop)
    } else {
        let follow = !matches!(nr, 189 | 192 | 195 | 198);
        guest_path(target).and_then(|p| ops::stat_at(AT_FDCWD, &p, follow).map(drop))
    };
    match exist {
        Err(e) => e,
        Ok(()) if set => -EOPNOTSUPP,
        Ok(()) if get => -ENODATA,
        Ok(()) => 0,
    }
}

/// copy_file_range(in, off_in, out, off_out, len, flags).
pub fn copy_file_range(a: [u64; 6]) -> i64 {
    let [in_fd, off_in, out_fd, off_out, count, flags] = a;
    if flags != 0 {
        return -EINVAL;
    }
    copy(in_fd, off_in, out_fd, off_out, count)
}

/// sendfile(out, in, offset, count).
pub fn sendfile(out_fd: u64, in_fd: u64, offset: u64, count: u64) -> i64 {
    copy(in_fd, offset, out_fd, 0, count)
}

/// Posição apontada pelo convidado (off_t), se o ponteiro não for nulo.
fn read_pos(addr: u64) -> Option<u64> {
    // SAFETY: off_t do convidado.
    (addr != 0).then(|| unsafe { mem::read(addr, 8) })
}

/// Copia entre descritores por um buffer no host. Com ponteiro de posição, a operação começa
/// nela, não move o descritor e o novo valor é devolvido; sem ele, usa a posição do descritor.
fn copy(in_fd: u64, off_in: u64, out_fd: u64, off_out: u64, count: u64) -> i64 {
    let mut pos = read_pos(off_in);
    let mut dest = read_pos(off_out);
    let mut buf = vec![0u8; (count as usize).min(CHUNK)];
    let mut total = 0i64;
    let mut left = count as usize;
    let mut error = None;
    while left > 0 {
        let want = left.min(buf.len());
        let n = match pos {
            Some(p) => files::pread(in_fd, p, &mut buf[..want]).map_or_else(|e| e, |n| n as i64),
            None => files::read(in_fd, &mut buf[..want]),
        };
        if n <= 0 {
            error = (n < 0).then_some(n);
            break;
        }
        let read = &buf[..n as usize];
        let w = match dest {
            Some(p) => files::pwrite(out_fd, p, read).map_or_else(|e| e, |n| n as i64),
            None => io::write_bytes(out_fd, read),
        };
        if w < 0 {
            error = Some(w);
            break;
        }
        pos = pos.map(|p| p + w as u64);
        dest = dest.map(|p| p + w as u64);
        total += w;
        left -= n as usize;
    }
    for (addr, value) in [(off_in, pos), (off_out, dest)] {
        if let Some(p) = value {
            // SAFETY: o mesmo off_t do convidado.
            unsafe { mem::write(addr, 8, p) };
        }
    }
    match error {
        Some(e) if total == 0 => e,
        _ => total,
    }
}

pub fn dup(fd: u64) -> i64 {
    files::dup(fd, 0)
}

pub fn dup2(old: u64, new: u64) -> i64 {
    if old == new {
        return files::getfl(old).map_or_else(|e| e, |_| new as i64);
    }
    files::dup2(old, new)
}

pub fn dup3(old: u64, new: u64, flags: u64) -> i64 {
    if old == new || flags & !files::O_CLOEXEC != 0 {
        return -EINVAL;
    }
    let r = files::dup2(old, new);
    if r >= 0 && flags != 0 {
        files::mark_cloexec(new, true);
    }
    r
}

/// pipe/pipe2: grava os dois descritores (leitura, escrita) em `output`.
pub fn pipe2(output: u64, flags: u64) -> i64 {
    if output == 0 {
        return -EFAULT;
    }
    match files::create_pipe(flags) {
        Ok((r, w)) => {
            // SAFETY: int pipefd[2] do convidado.
            unsafe {
                mem::write(output, 4, r);
                mem::write(output + 4, 4, w);
            }
            0
        }
        Err(e) => e,
    }
}

pub fn fcntl(fd: u64, cmd: u64, arg: u64) -> i64 {
    let flags = match files::getfl(fd) {
        Ok(f) => f,
        Err(e) => return e,
    };
    match cmd {
        F_ADD_SEALS => files::seals(fd, Some(arg)),
        F_GET_SEALS => files::seals(fd, None),
        F_DUPFD => files::dup(fd, arg),
        F_DUPFD_CLOEXEC => {
            let new = files::dup(fd, arg);
            if new >= 0 {
                files::mark_cloexec(new as u64, true);
            }
            new
        }
        F_GETFD => files::cloexec(fd).map_or_else(|e| e, i64::from),
        F_SETFD => {
            files::mark_cloexec(fd, arg & FD_CLOEXEC != 0);
            0
        }
        F_SETFL => files::setfl(fd, arg),
        F_GETFL => flags as i64,
        F_SETLK | F_SETLKW | F_OFD_SETLK | F_OFD_SETLKW | F_GETLK | F_OFD_GETLK => {
            if arg == 0 {
                return -EFAULT;
            }
            let ofd = cmd >= F_OFD_GETLK;
            let ptr = arg as *mut files::Flock;
            // SAFETY: struct flock do convidado.
            let mut f = unsafe { ptr.read_unaligned() };
            if cmd == F_GETLK || cmd == F_OFD_GETLK {
                let r = files::query_registry(fd, &mut f, ofd);
                if r == 0 {
                    // SAFETY: mesma struct, que o convidado dá como saída.
                    unsafe { ptr.write_unaligned(f) };
                }
                r
            } else {
                let run_blocking = cmd == F_SETLKW || cmd == F_OFD_SETLKW;
                files::lock_record(fd, f, ofd, run_blocking)
            }
        }
        _ => -EINVAL,
    }
}

/// ioctl: nenhum descritor é um terminal por enquanto.
pub fn ioctl(fd: u64, request: u64, arg: u64) -> i64 {
    const FIONREAD: u64 = 0x541B;
    const FIONBIO: u64 = 0x5421;
    let flags = match files::getfl(fd) {
        Ok(f) => f,
        Err(e) => return e,
    };
    if crate::files::netlink::and_interface_request(request) {
        // Valem em qualquer socket; em outro descritor, não.
        return if files::socket(fd).is_some() {
            crate::files::netlink::ioctl(request, arg)
        } else {
            -ENOTTY
        };
    }
    if !matches!(request, FIONREAD | FIONBIO) {
        return -ENOTTY;
    }
    if arg == 0 {
        return -EFAULT;
    }
    if request == FIONBIO {
        // SAFETY: int do convidado.
        let link = unsafe { mem::read(arg, 4) } != 0;
        let free_slot = if link { files::O_NONBLOCK } else { 0 };
        return files::setfl(fd, flags & !files::O_NONBLOCK | free_slot);
    }
    match files::available(fd) {
        Ok(n) => {
            // SAFETY: int do convidado.
            unsafe { mem::write(arg, 4, u64::from(n)) };
            0
        }
        Err(e) => e,
    }
}
