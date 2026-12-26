//! File syscalls: open, read, `stat`, directories, names, attributes and times.

use super::errno::{EACCES, EBADF, EFAULT, EINVAL, ENODATA, ENOTTY, EOPNOTSUPP, ERANGE, ESPIPE};
use super::io;
use super::network::{join, spread};
use crate::files::ops::{self, AT_FDCWD, Change};
use crate::files::{self, S_IFMT, S_IFREG, Stat, Time};
use crate::mem;

const CHUNK: usize = 64 << 10;

const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const AT_REMOVEDIR: u64 = 0x200;
const AT_SYMLINK_FOLLOW: u64 = 0x400;
const AT_EMPTY_PATH: u64 = 0x1000;
const RENAME_NOREPLACE: u64 = 1;
const RENAME_EXCHANGE: u64 = 2;
const F_DUPFD: u64 = 0;
const F_GETFD: u64 = 1;
const F_SETFD: u64 = 2;
const F_GETFL: u64 = 3;
const F_SETFL: u64 = 4;
const F_SETOWN: u64 = 8;
const F_GETOWN: u64 = 9;
const F_SETSIG: u64 = 10;
const F_GETSIG: u64 = 11;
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

/// Reads the guest's C path, rejecting a null pointer.
pub(super) fn guest_path(addr: u64) -> Result<String, i64> {
    if addr == 0 {
        return Err(-EFAULT);
    }
    // SAFETY: the guest passes a pointer to a NUL-terminated string (limited to 4096).
    Ok(unsafe { mem::cstr(addr, 4096) })
}

/// Converts the internal result into the syscall's return value.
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

/// creat(path, mode) = open with O_WRONLY|O_CREAT|O_TRUNC.
pub fn creat(path: u64, mode: u64) -> i64 {
    openat(AT_FDCWD, path, 0o1101, mode)
}

/// pread64(fd, buf, count, off): reads without changing the descriptor's position.
pub fn pread64(fd: u64, buf: u64, count: u64, off: u64) -> i64 {
    if count == 0 {
        return 0;
    }
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: buf/count come from the guest, which must pass a writable range.
    let data = unsafe { mem::slice_mut(buf, count as usize) };
    match files::pread(fd, off, data) {
        Ok(n) => n as i64,
        Err(e) => e,
    }
}

/// pwrite64(fd, buf, count, off): writes without changing the descriptor's position.
pub fn pwrite64(fd: u64, buf: u64, count: u64, off: u64) -> i64 {
    if count == 0 {
        return 0;
    }
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: buf/count come from the guest, which must pass a readable range.
    let data = unsafe { mem::slice(buf, count as usize) };
    match files::pwrite(fd, off, data) {
        Ok(n) => n as i64,
        Err(e) => e,
    }
}

/// Most bytes that a vector moves through a single buffer, for each block after the first: what
/// takes as long to copy as the call to Windows it saves.
const JOINED: u64 = 32 << 10;

/// The blocks (base, size) of a vector to move in one operation, as Linux does: one call to
/// Windows instead of one per block, a `writev` that reaches a pipe in one piece, and a `readv`
/// that does not wait for more once it has something. None for what goes block by block: a single
/// block, one that is not there, or too much to copy.
pub fn joined(iov: u64, cnt: u64) -> Option<Vec<(u64, u64)>> {
    let (v, total) = blocks_of(iov, cnt)?;
    (total <= JOINED * (v.len() as u64 - 1)).then_some(v)
}

/// The vector of a file that goes block by block, at the place its position gives for all of it:
/// nobody else who has the description gets in between. None for what has no such place.
pub fn claimed(fd: u64, iov: u64, cnt: u64, write: bool) -> Option<i64> {
    let (v, total) = blocks_of(iov, cnt)?;
    if write && files::appends(fd) {
        return Some(super::io::write_bytes(fd, &join(&v)));
    }
    let at = match files::claim(fd, total, write) {
        Ok(at) => at?,
        Err(e) => return Some(e),
    };
    let r = vector_at(fd, iov, cnt, at, 0, write, false);
    if write && r.max(0) < total as i64 {
        files::lseek(fd, r.max(0) - total as i64, 1);
    }
    Some(r)
}

/// The blocks of a vector that has several, all of them there, and the bytes in them.
fn blocks_of(iov: u64, cnt: u64) -> Option<(Vec<(u64, u64)>, u64)> {
    if !(2..=1024).contains(&cnt) || iov == 0 {
        return None;
    }
    let mut total = 0u64;
    let mut v = Vec::with_capacity(cnt as usize);
    for i in 0..cnt {
        // SAFETY: the guest's array of struct iovec.
        let (base, len) = unsafe { (mem::read(iov + 16 * i, 8), mem::read(iov + 16 * i + 8, 8)) };
        total = total.saturating_add(len);
        if base == 0 && len != 0 {
            return None;
        }
        if len != 0 {
            v.push((base, len));
        }
    }
    (v.len() > 1).then_some((v, total))
}

/// preadv, pwritev and their `2` forms: `off` -1 (only in the `2` forms) is the current position.
pub fn vector_at(fd: u64, iov: u64, cnt: u64, off: u64, flags: u64, write: bool, two: bool) -> i64 {
    const RWF_DSYNC: u64 = 2;
    const RWF_SYNC: u64 = 4;
    const RWF_APPEND: u64 = 0x10;
    const RWF_ALL: u64 = 0x1f;
    if flags & !RWF_ALL != 0 {
        return -EOPNOTSUPP;
    }
    if cnt > 1024 {
        return -EINVAL;
    }
    let total = if two && off as i64 == -1 {
        if write {
            super::io::writev(fd, iov, cnt)
        } else {
            readv(fd, iov, cnt)
        }
    } else if (off as i64) < 0 {
        -EINVAL
    } else {
        let mut at = off;
        if write && flags & RWF_APPEND != 0 {
            match files::fstat(fd) {
                Ok(s) => at = s.size,
                Err(e) => return e,
            }
        }
        let mut total = 0u64;
        let blocks = joined(iov, cnt);
        if let Some(v) = &blocks {
            let r = if write {
                files::pwrite(fd, at, &join(v))
            } else {
                read_joined(v, |data| files::pread(fd, at, data))
            };
            match r {
                Ok(n) => total = n as u64,
                Err(e) => return e,
            }
        }
        for i in 0..if blocks.is_some() { 0 } else { cnt } {
            // SAFETY: the guest's array of struct iovec.
            let (base, len) =
                unsafe { (mem::read(iov + 16 * i, 8), mem::read(iov + 16 * i + 8, 8)) };
            let here = at.wrapping_add(total);
            let r = if write {
                pwrite64(fd, base, len, here)
            } else {
                pread64(fd, base, len, here)
            };
            if r < 0 {
                if total == 0 {
                    return r;
                }
                break;
            }
            total += r as u64;
            if (r as u64) < len {
                break;
            }
        }
        total as i64
    };
    if write && total > 0 && flags & (RWF_DSYNC | RWF_SYNC) != 0 {
        let r = files::fsync(fd, flags & RWF_SYNC == 0);
        if r < 0 {
            return r;
        }
    }
    total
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
    // SAFETY: buf/count come from the guest, which must pass a writable range.
    let dst = unsafe { mem::slice_mut(buf, count as usize) };
    files::read(fd, dst)
}

/// Reads into one buffer with `read` and spreads what came across the blocks.
fn read_joined(
    v: &[(u64, u64)],
    read: impl FnOnce(&mut [u8]) -> Result<usize, i64>,
) -> Result<usize, i64> {
    let mut data = vec![0u8; v.iter().map(|b| b.1 as usize).sum()];
    let n = read(&mut data)?;
    spread(v, &data[..n]);
    Ok(n)
}

/// readv(fd, iov, cnt): reads into each block of the vector, stopping at the first short read.
pub fn readv(fd: u64, iov: u64, cnt: u64) -> i64 {
    if let Some(s) = files::socket(fd) {
        return super::network::readv(&s, iov, cnt);
    }
    if let Some(v) = joined(iov, cnt) {
        let r = read_joined(&v, |data| match files::read(fd, data) {
            n if n < 0 => Err(n),
            n => Ok(n as usize),
        });
        return r.map_or_else(|e| e, |n| n as i64);
    }
    if let Some(r) = claimed(fd, iov, cnt, false) {
        return r;
    }
    let mut total = 0i64;
    for i in 0..cnt {
        // SAFETY: the guest's iov array has cnt entries of 16 bytes (base, len).
        let (base, len) = unsafe { (mem::read(iov + i * 16, 8), mem::read(iov + i * 16 + 8, 8)) };
        let r = read(fd, base, len);
        if r < 0 {
            return if total == 0 { r } else { total };
        }
        total += r;
        // A pipe may have nothing more: Linux gives what there was instead of waiting.
        if (r as u64) < len || (r > 0 && files::pipe_ino(fd).is_some()) {
            break;
        }
    }
    total
}

pub fn getdents64(fd: u64, buf: u64, count: u64) -> i64 {
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: buf/count come from the guest, which must pass a writable range.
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

/// newfstatat(dirfd, path, statbuf, flags); also serves stat and lstat.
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

/// Fills the x86-64 `struct stat` (144 bytes).
fn write_stat(buf: u64, s: &Stat) -> i64 {
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: buf points to a 144-byte struct stat in the guest.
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

/// access/faccessat: existence; X_OK on a regular file requires some execute bit (the guest is
/// root, which passes the other permission checks).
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
    // SAFETY: buf/size come from the guest, which must pass a writable range.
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

pub fn renameat2(from_fd: u64, from: u64, to_fd: u64, to: u64, flags: u64) -> i64 {
    // RENAME_WHITEOUT, for who implements overlay filesystems, is not supported.
    let taken = match flags {
        0 => ops::Taken::Replace,
        RENAME_NOREPLACE => ops::Taken::Refuse,
        RENAME_EXCHANGE => ops::Taken::Exchange,
        _ => return -EINVAL,
    };
    with_two(from, to, |a, b| ops::rename(from_fd, a, to_fd, b, taken))
}

pub fn linkat(from_fd: u64, from: u64, to_fd: u64, to: u64, flags: u64) -> i64 {
    if flags & !(AT_SYMLINK_FOLLOW | AT_EMPTY_PATH) != 0 {
        return -EINVAL;
    }
    with_two(from, to, |a, b| {
        if a.is_empty() && flags & AT_EMPTY_PATH != 0 {
            ops::link_descriptor(from_fd, to_fd, b)
        } else if flags & AT_SYMLINK_FOLLOW != 0 {
            ops::link_followed(from_fd, a, to_fd, b)
        } else {
            ops::link(from_fd, a, to_fd, b)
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
    if ops::cwd_removed() {
        return -crate::sys::errno::ENOENT;
    }
    cwd.push(0);
    if (size as usize) < cwd.len() {
        return -ERANGE;
    }
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: buf/size come from the guest and the range is writable.
    unsafe { mem::slice_mut(buf, cwd.len()) }.copy_from_slice(&cwd);
    cwd.len() as i64
}

pub fn chmod_at(dirfd: u64, path: u64, mode: u64) -> i64 {
    with_path(path, |p| {
        ops::change_at(dirfd, p, true, Change::Mode(mode as u32))
    })
}

/// fchmodat2(dirfd, path, mode, flags): `fchmodat` with the flags Linux 6.6 added.
pub fn fchmodat2(dirfd: u64, path: u64, mode: u64, flags: u64) -> i64 {
    change_with_flags(dirfd, path, flags, Change::Mode(mode as u32))
}

pub fn fchmod(fd: u64, mode: u64) -> i64 {
    ret(ops::change_open(fd, Change::Mode(mode as u32)))
}

/// The `*at` calls that take AT_SYMLINK_NOFOLLOW and AT_EMPTY_PATH.
fn change_with_flags(dirfd: u64, path: u64, flags: u64, change: Change) -> i64 {
    if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
        return -EINVAL;
    }
    with_path(path, |p| {
        if p.is_empty() && flags & AT_EMPTY_PATH != 0 {
            return ops::change_empty(dirfd, change);
        }
        let follow = flags & AT_SYMLINK_NOFOLLOW == 0;
        ops::change_at(dirfd, p, follow, change)
    })
}

pub fn chown_at(dirfd: u64, path: u64, uid: u64, gid: u64, flags: u64) -> i64 {
    change_with_flags(dirfd, path, flags, Change::Owner(uid as u32, gid as u32))
}

pub fn fchown(fd: u64, uid: u64, gid: u64) -> i64 {
    ret(ops::change_open(fd, Change::Owner(uid as u32, gid as u32)))
}

/// Applies times to (dirfd, path); a null `path` acts on the descriptor, as in futimens.
fn change_times(dirfd: u64, path: u64, flags: u64, a: Option<Time>, m: Option<Time>) -> i64 {
    let change = Change::Times(a, m);
    if path == 0 {
        return ret(ops::change_open(dirfd, change));
    }
    change_with_flags(dirfd, path, flags, change)
}

/// Two (seconds, fraction) pairs at the given address.
fn read_pairs(addr: u64) -> [(i64, i64); 2] {
    let one = |a: u64| {
        // SAFETY: the guest passes two 16-byte structures.
        unsafe { (mem::read(a, 8) as i64, mem::read(a + 8, 8) as i64) }
    };
    [one(addr), one(addr + 16)]
}

/// utimensat(dirfd, path, struct timespec[2], flags).
pub fn utimensat(dirfd: u64, path: u64, times: u64, flags: u64) -> i64 {
    let now = Time::now();
    let (a, m) = if times == 0 {
        (Some(now), Some(now))
    } else {
        let pair = read_pairs(times);
        let one = |(seg, nano): (i64, i64)| match nano {
            UTIME_NOW => Ok(Some(now)),
            UTIME_OMIT => Ok(None),
            0..1_000_000_000 => Ok(Some(Time { seg, nano })),
            _ => Err(-EINVAL),
        };
        match (one(pair[0]), one(pair[1])) {
            (Ok(a), Ok(m)) => (a, m),
            _ => return -EINVAL,
        }
    };
    change_times(dirfd, path, flags, a, m)
}

/// utimes and futimesat: struct timeval[2] (microseconds).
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
    change_times(dirfd, path, 0, Some(a), Some(m))
}

/// utime(path, struct utimbuf { actime, modtime }).
pub fn utime(path: u64, times: u64) -> i64 {
    let (a, m) = if times == 0 {
        let t = Time::now();
        (t, t)
    } else {
        // SAFETY: the guest's struct utimbuf, 16 bytes.
        let (a, m) = unsafe { (mem::read(times, 8) as i64, mem::read(times + 8, 8) as i64) };
        (Time { seg: a, nano: 0 }, Time { seg: m, nano: 0 })
    };
    change_times(AT_FDCWD, path, 0, Some(a), Some(m))
}

pub fn umask(mask: u64) -> i64 {
    i64::from(ops::umask(mask as u32))
}

pub fn flock(fd: u64, op: u64) -> i64 {
    files::flock(fd, op)
}

pub fn fsync(fd: u64, data_only: bool) -> i64 {
    files::fsync(fd, data_only)
}

/// `sync_file_range`: starting the writeback is a hint (Windows does it on its own); waiting for
/// it to finish is a flush.
pub fn sync_file_range(fd: u64, flags: u64) -> i64 {
    const WAIT_AFTER: u64 = 4;
    if flags > 7 {
        return -EINVAL;
    }
    if flags & WAIT_AFTER != 0 {
        return files::fsync(fd, true);
    }
    files::getfl(fd).map_or_else(|e| e, |_| 0)
}

/// Extended attributes: no object has them. Listing returns empty, reading returns ENODATA and
/// writing returns EOPNOTSUPP, as on a filesystem without support for them.
pub fn xattr(nr: u64, target: u64) -> i64 {
    let (set, get) = (matches!(nr, 188..=190 | 197..=199), matches!(nr, 191..=193));
    // f* variants take a descriptor; l* do not follow the final link.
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
    // Only from what has a position, or the end of the input of a terminal would be lost: it
    // comes once, and here after what was read before it.
    if files::lseek(in_fd, 0, 1) == -ESPIPE {
        return -EINVAL;
    }
    let Some(size) = files::discardable(out_fd, in_fd) else {
        return copy(in_fd, offset, out_fd, 0, count);
    };
    let pos = match read_pos(offset) {
        Some(p) => p as i64,
        None => files::lseek(in_fd, 0, 1),
    };
    if pos < 0 {
        return pos;
    }
    let n = count.min(MAX_RW).min(size.saturating_sub(pos as u64));
    if offset == 0 {
        files::lseek(in_fd, pos + n as i64, 0);
    } else {
        // SAFETY: the guest's off_t.
        unsafe { mem::write(offset, 8, pos as u64 + n) };
    }
    n as i64
}

/// The most Linux moves in one call.
const MAX_RW: u64 = 0x7fff_f000;

/// Position pointed to by the guest (off_t), if the pointer is not null.
fn read_pos(addr: u64) -> Option<u64> {
    // SAFETY: the guest's off_t.
    (addr != 0).then(|| unsafe { mem::read(addr, 8) })
}

/// Copies between descriptors through a host buffer. With a position pointer, the operation starts
/// there, does not move the descriptor and the new value is returned; without it, it uses the descriptor's position.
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
            // SAFETY: the same guest off_t.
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

/// pipe/pipe2: writes the two descriptors (read, write) to `output`.
pub fn pipe2(output: u64, flags: u64) -> i64 {
    if output == 0 {
        return -EFAULT;
    }
    match files::create_pipe(flags) {
        Ok((r, w)) => {
            // SAFETY: the guest's int pipefd[2].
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
    // What an O_PATH descriptor takes: only what is about the descriptor itself.
    if flags & files::O_PATH != 0
        && !matches!(cmd, F_DUPFD | F_DUPFD_CLOEXEC | F_GETFD | F_SETFD | F_GETFL)
    {
        return -EBADF;
    }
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
        F_SETOWN => {
            files::sigio::set_owner(fd, arg as i32);
            0
        }
        F_GETOWN => i64::from(files::sigio::owner(fd)),
        F_SETSIG if arg > 64 => -EINVAL,
        F_SETSIG => {
            files::sigio::set_signal(fd, arg as u32);
            0
        }
        F_GETSIG => i64::from(files::sigio::signal(fd)),
        F_SETLK | F_SETLKW | F_OFD_SETLK | F_OFD_SETLKW | F_GETLK | F_OFD_GETLK => {
            if arg == 0 {
                return -EFAULT;
            }
            let ofd = cmd >= F_OFD_GETLK;
            let ptr = arg as *mut files::Flock;
            // SAFETY: the guest's struct flock.
            let mut f = unsafe { ptr.read_unaligned() };
            if cmd == F_GETLK || cmd == F_OFD_GETLK {
                let r = files::query_registry(fd, &mut f, ofd);
                if r == 0 {
                    // SAFETY: same struct, which the guest provides as output.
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

/// ioctl: no descriptor is a terminal for now.
pub fn ioctl(fd: u64, request: u64, arg: u64) -> i64 {
    const FIONREAD: u64 = 0x541B;
    const FIONBIO: u64 = 0x5421;
    // The command is an unsigned int to the kernel: musl sends it with the sign extended.
    let request = u64::from(request as u32);
    let flags = match files::getfl(fd) {
        Ok(f) => f,
        Err(e) => return e,
    };
    if flags & files::O_PATH != 0 {
        return -EBADF;
    }
    if crate::files::netlink::and_interface_request(request) {
        // Valid on any socket; on another descriptor, not.
        return if files::socket(fd).is_some() {
            crate::files::netlink::ioctl(request, arg)
        } else {
            -ENOTTY
        };
    }
    if matches!(request, FIOSETOWN | SIOCSPGRP | FIOGETOWN | SIOCGPGRP) {
        if arg == 0 {
            return -EFAULT;
        }
        // SAFETY: the guest's pid_t.
        unsafe {
            if matches!(request, FIOSETOWN | SIOCSPGRP) {
                files::sigio::set_owner(fd, mem::read(arg, 4) as i32);
            } else {
                mem::write(arg, 4, files::sigio::owner(fd) as u64);
            }
        }
        return 0;
    }
    if let Some(p) = files::pty_of(fd)
        && let Some(r) = files::pty::ioctl(&p, request, arg)
    {
        return r;
    }
    if files::is_dxg(fd) {
        return crate::gpu::dxg::ioctl(request, arg);
    }
    if let Some(o) = files::object(fd)
        && let Some(device) = o.device()
        && !matches!(request, FIONBIO | FIONREAD)
    {
        return device.ioctl(request, arg, flags & files::O_NONBLOCK != 0);
    }
    if let Some(r) = crate::input::ioctl(fd, request, arg) {
        return r;
    }
    const FIOASYNC: u64 = 0x5452;
    const FIOSETOWN: u64 = 0x8901;
    const SIOCSPGRP: u64 = 0x8902;
    const FIOGETOWN: u64 = 0x8903;
    const SIOCGPGRP: u64 = 0x8904;
    if !matches!(request, FIONREAD | FIONBIO | FIOASYNC) {
        return -ENOTTY;
    }
    if arg == 0 {
        return -EFAULT;
    }
    if matches!(request, FIONBIO | FIOASYNC) {
        let bit = if request == FIONBIO {
            files::O_NONBLOCK
        } else {
            files::O_ASYNC
        };
        // SAFETY: the guest's int.
        let link = unsafe { mem::read(arg, 4) } != 0;
        let free_slot = if link { bit } else { 0 };
        return files::setfl(fd, flags & !bit | free_slot);
    }
    match files::available(fd) {
        Ok(n) => {
            // SAFETY: the guest's int.
            unsafe { mem::write(arg, 4, u64::from(n)) };
            0
        }
        Err(e) => e,
    }
}
