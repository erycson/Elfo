//! eventfd, timerfd, memfd, pidfd, splice and other small syscalls.

use super::errno::*;
use crate::files::{self, O_CLOEXEC, O_NONBLOCK, Object, Stat, ops};
use crate::{mem, mm, process, procfs, signals, tree, vmaccess};
use std::sync::Arc;

const CHUNK: usize = 64 << 10;
const NS: u64 = 1_000_000_000;

fn install(o: Result<Arc<Object>, i64>, cloexec: bool) -> i64 {
    o.map_or_else(|e| e, |o| files::install_object(o, cloexec))
}

pub fn eventfd(initial: u64, flags: u64) -> i64 {
    const EFD_SEMAPHORE: u64 = 1;
    if flags & !(EFD_SEMAPHORE | O_NONBLOCK | O_CLOEXEC) != 0 {
        return -EINVAL;
    }
    let o = Object::event(
        initial & 0xffff_ffff,
        flags & EFD_SEMAPHORE != 0,
        flags & O_NONBLOCK != 0,
    );
    install(o, flags & O_CLOEXEC != 0)
}

/// The POSIX queue opened on `fd`.
fn queue_of(fd: u64) -> Result<Arc<Object>, i64> {
    files::object(fd)
        .filter(|o| o.queue_mq().is_some())
        .ok_or(-EBADF)
}

pub fn mq_open(name: u64, oflag: u64, attr: u64) -> i64 {
    // SAFETY: the guest's C name.
    let n = unsafe { mem::cstr(name, 256) };
    let nb = oflag & O_NONBLOCK != 0;
    crate::sysv::mq_open(&n, oflag, attr).map_or_else(
        |e| e,
        |q| files::install_object(Object::mq(q, nb), oflag & O_CLOEXEC != 0),
    )
}

pub fn mq_unlink(name: u64) -> i64 {
    // SAFETY: the guest's C name.
    crate::sysv::mq_unlink(&unsafe { mem::cstr(name, 256) })
}

pub fn mq_timedsend(fd: u64, msg: u64, len: u64, prio: u64, ts: u64) -> i64 {
    match queue_of(fd) {
        Ok(o) => o.queue_mq().map_or(-EBADF, |q| {
            q.send(
                msg,
                len,
                prio,
                ts,
                o.without_wait.load(std::sync::atomic::Ordering::Relaxed),
            )
        }),
        Err(e) => e,
    }
}

pub fn mq_timedreceive(fd: u64, buf: u64, len: u64, prio: u64, ts: u64) -> i64 {
    match queue_of(fd) {
        Ok(o) => o.queue_mq().map_or(-EBADF, |q| {
            q.receive(
                buf,
                len,
                prio,
                ts,
                o.without_wait.load(std::sync::atomic::Ordering::Relaxed),
            )
        }),
        Err(e) => e,
    }
}

pub fn mq_notify(fd: u64, sev: u64) -> i64 {
    match queue_of(fd) {
        Ok(o) => o.queue_mq().map_or(-EBADF, |q| q.notify(sev)),
        Err(e) => e,
    }
}

pub fn mq_getsetattr(fd: u64, new: u64, stale: u64) -> i64 {
    match queue_of(fd) {
        Ok(o) => o
            .queue_mq()
            .map_or(-EBADF, |q| q.attributes(new, stale, &o.without_wait)),
        Err(e) => e,
    }
}

pub fn inotify_init(flags: u64) -> i64 {
    const IN_NONBLOCK: u64 = 0o4000;
    const IN_CLOEXEC: u64 = 0o2000000;
    if flags & !(IN_NONBLOCK | IN_CLOEXEC) != 0 {
        return -EINVAL;
    }
    install(
        Object::inotify(flags & IN_NONBLOCK != 0),
        flags & IN_CLOEXEC != 0,
    )
}

pub fn inotify_add_watch(fd: u64, path: u64, mask: u64) -> i64 {
    use files::inotify::{IN_DONT_FOLLOW, IN_ISDIR, IN_ONLYDIR};
    let Some(o) = files::object(fd) else {
        return -EBADF;
    };
    let Some(i) = o.watch() else {
        return -EINVAL;
    };
    let mask = mask as u32;
    let r = super::fs::guest_path(path).and_then(|p| {
        let follow = mask & IN_DONT_FOLLOW == 0;
        let g = ops::with_path(ops::AT_FDCWD, &p, follow, |g| {
            ops::stat_guest(g).map(|s| (g.to_string(), s.is_dir()))
        })?;
        if mask & IN_ONLYDIR != 0 && !g.1 {
            return Err(-ENOTDIR);
        }
        i.add(&g.0, mask & !IN_ISDIR)
    });
    r.map_or_else(|e| e, i64::from)
}

pub fn inotify_rm_watch(fd: u64, wd: u64) -> i64 {
    let Some(o) = files::object(fd) else {
        return -EBADF;
    };
    o.watch()
        .map_or(-EINVAL, |v| v.remove(wd as i32).map_or_else(|e| e, |()| 0))
}

pub fn timerfd_create(clock: u64, flags: u64) -> i64 {
    if flags & !(O_NONBLOCK | O_CLOEXEC) != 0 {
        return -EINVAL;
    }
    install(
        Object::clock(clock, flags & O_NONBLOCK != 0),
        flags & O_CLOEXEC != 0,
    )
}

/// A `struct itimerspec`: (interval, value) in ns.
fn read_itimerspec(ptr: u64) -> Result<(u64, u64), i64> {
    if ptr == 0 {
        return Err(-EFAULT);
    }
    // SAFETY: the guest's struct of 4 longs.
    let v: [u64; 4] = std::array::from_fn(|i| unsafe { mem::read(ptr + 8 * i as u64, 8) });
    if v[1] >= NS || v[3] >= NS || (v[0] as i64) < 0 || (v[2] as i64) < 0 {
        return Err(-EINVAL);
    }
    let ns = |s: u64, n: u64| s.saturating_mul(NS).saturating_add(n);
    Ok((ns(v[0], v[1]), ns(v[2], v[3])))
}

fn write_itimerspec(ptr: u64, (interval, value): (u64, u64)) {
    for (i, x) in [interval / NS, interval % NS, value / NS, value % NS]
        .into_iter()
        .enumerate()
    {
        // SAFETY: the guest's struct of 4 longs.
        unsafe { mem::write(ptr + 8 * i as u64, 8, x) };
    }
}

pub fn timerfd_settime(fd: u64, flags: u64, new: u64, stale: u64) -> i64 {
    let Some(o) = files::object(fd) else {
        return -EINVAL;
    };
    let r = read_itimerspec(new).and_then(|(i, v)| o.arm(flags, i, v));
    match r {
        Ok(before) => {
            if stale != 0 {
                write_itimerspec(stale, before);
            }
            0
        }
        Err(e) => e,
    }
}

pub fn timerfd_gettime(fd: u64, ptr: u64) -> i64 {
    let Some(o) = files::object(fd) else {
        return -EINVAL;
    };
    match o.query() {
        Ok(v) if ptr != 0 => {
            write_itimerspec(ptr, v);
            0
        }
        Ok(_) => -EFAULT,
        Err(e) => e,
    }
}

pub fn memfd_create(name: u64, flags: u64) -> i64 {
    const CLOEXEC: u64 = 1;
    const ALLOW_SEALING: u64 = 2;
    // HUGETLB does not change what the program sees.
    if flags & !(CLOEXEC | ALLOW_SEALING | 4 | (0x3f << 26)) != 0 {
        return -EINVAL;
    }
    match super::fs::guest_path(name) {
        Ok(n) if n.len() <= 249 => {
            files::memfd(&n, flags & CLOEXEC != 0, flags & ALLOW_SEALING != 0)
        }
        Ok(_) => -EINVAL,
        Err(e) => e,
    }
}

pub fn pidfd_open(pid: u64, flags: u64) -> i64 {
    if flags & !O_NONBLOCK != 0 || pid as i32 <= 0 {
        return -EINVAL;
    }
    let Some(pid) = tree::real(pid as u32) else {
        return -ESRCH;
    };
    if pid != std::process::id() && !tree::pids().contains(&pid) {
        return -ESRCH;
    }
    install(Object::process(pid, flags & O_NONBLOCK != 0), true)
}

fn pid_of(fd: u64) -> Result<u32, i64> {
    files::object(fd).and_then(|o| o.pid()).ok_or(-EBADF)
}

pub fn pidfd_send_signal(fd: u64, signal: u64) -> i64 {
    pid_of(fd).map_or_else(|e| e, |p| signals::kill(u64::from(tree::virt(p)), signal))
}

/// waitid, with `P_PIDFD`.
pub fn waitid(kind: u64, id: u64, info: u64, options: u64, rusage: u64) -> i64 {
    const P_PID: u64 = 1;
    const P_PIDFD: u64 = 3;
    if kind != P_PIDFD {
        return process::waitid(kind, id, info, options, rusage);
    }
    pid_of(id).map_or_else(
        |e| e,
        |p| process::waitid(P_PID, u64::from(tree::virt(p)), info, options, rusage),
    )
}

pub fn close_range(first: u64, last: u64, flags: u64) -> i64 {
    const UNSHARE: u64 = 2;
    const CLOEXEC: u64 = 4;
    if flags & !(UNSHARE | CLOEXEC) != 0 || first > last {
        return -EINVAL;
    }
    for fd in files::fd_numbers() {
        if (first..=last).contains(&fd) {
            if flags & CLOEXEC != 0 {
                files::mark_cloexec(fd, true);
            } else {
                files::close(fd);
            }
        }
    }
    0
}

pub fn openat2(dirfd: u64, path: u64, how: u64, size: u64) -> i64 {
    if how == 0 || size < 24 {
        return -EINVAL;
    }
    // SAFETY: the guest's struct open_how.
    let [flags, mode, resolve] =
        std::array::from_fn(|i| unsafe { mem::read(how + 8 * i as u64, 8) });
    // Without the resolution restrictions, the caller falls back to openat.
    if resolve != 0 {
        return -ENOSYS;
    }
    super::fs::openat(dirfd, path, flags, mode)
}

pub fn statx(dirfd: u64, path: u64, flags: u64, buf: u64) -> i64 {
    const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
    const AT_EMPTY_PATH: u64 = 0x1000;
    const BASIC: u64 = 0x7ff;
    let p = match super::fs::guest_path(path) {
        Ok(p) => p,
        Err(_) if path == 0 && flags & AT_EMPTY_PATH != 0 => String::new(),
        Err(e) => return e,
    };
    let s: Result<Stat, i64> = if p.is_empty() && flags & AT_EMPTY_PATH != 0 {
        if dirfd as u32 == ops::AT_FDCWD as u32 {
            ops::stat_at(dirfd, ".", true)
        } else {
            files::fstat(dirfd)
        }
    } else {
        ops::stat_at(dirfd, &p, flags & AT_SYMLINK_NOFOLLOW == 0)
    };
    let s = match s {
        Ok(s) => s,
        Err(e) => return e,
    };
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: the guest's 256-byte struct statx.
    let d = unsafe { mem::slice_mut(buf, 256) };
    d.fill(0);
    let mut put = |off: usize, v: &[u8]| d[off..off + v.len()].copy_from_slice(v);
    put(0, &(BASIC as u32).to_le_bytes());
    put(4, &4096u32.to_le_bytes());
    put(16, &(s.nlink as u32).to_le_bytes());
    put(20, &s.uid.to_le_bytes());
    put(24, &s.gid.to_le_bytes());
    put(28, &(s.mode as u16).to_le_bytes());
    put(32, &s.ino.to_le_bytes());
    put(40, &s.size.to_le_bytes());
    put(48, &s.blocks.to_le_bytes());
    for (off, t) in [(64, s.atime), (96, s.ctime), (112, s.mtime)] {
        put(off, &t.seg.to_le_bytes());
        put(off + 8, &(t.nano as u32).to_le_bytes());
    }
    // st_rdev in the Linux format (major:minor).
    put(128, &((s.rdev >> 8) as u32 & 0xfff).to_le_bytes());
    put(132, &(s.rdev as u32 & 0xff).to_le_bytes());
    let dev = s.dev.max(1);
    put(136, &((dev >> 8) as u32).to_le_bytes());
    put(140, &((dev & 0xff) as u32).to_le_bytes());
    0
}

/// splice(fd_in, off_in, fd_out, off_out, len, flags): one block per call, as Linux may do.
pub fn splice(a: [u64; 6]) -> i64 {
    const NONBLOCK: u64 = 2;
    let [enter, off_in, leave, off_out, len, flags] = a;
    let mut buf = vec![0u8; (len as usize).min(CHUNK)];
    if buf.is_empty() {
        return 0;
    }
    // SAFETY: the guest's loff_t, when not null.
    let read_off = |p: u64| (p != 0).then(|| unsafe { mem::read(p, 8) });
    let (pi, po) = (read_off(off_in), read_off(off_out));
    let n = match pi {
        Some(o) => match files::pread(enter, o, &mut buf) {
            Ok(n) => n as i64,
            Err(e) => return e,
        },
        None => {
            if flags & NONBLOCK != 0 && files::wait::readiness(enter) & 1 == 0 {
                return -EAGAIN;
            }
            files::read(enter, &mut buf)
        }
    };
    if n <= 0 {
        return n;
    }
    let mut done = 0;
    while done < n as usize {
        let data = &buf[done..n as usize];
        let w = match po {
            Some(o) => files::pwrite(leave, o + done as u64, data).map_or_else(|e| e, |n| n as i64),
            None => super::io::write_bytes(leave, data),
        };
        if w <= 0 {
            if done == 0 {
                return w;
            }
            break;
        }
        done += w as usize;
    }
    for (p, before) in [(off_in, pi), (off_out, po)] {
        if let Some(o) = before {
            // SAFETY: the same loff_t.
            unsafe { mem::write(p, 8, o + done as u64) };
        }
    }
    done as i64
}

/// pkey_alloc: there are no protection keys, as on a processor without them.
pub fn pkey_alloc(flags: u64, rights: u64) -> i64 {
    const DISABLE_ACCESS_AND_WRITE: u64 = 3;
    if flags != 0 || rights & !DISABLE_ACCESS_AND_WRITE != 0 {
        return -EINVAL;
    }
    -ENOSPC
}

/// process_vm_readv/writev: on the process itself or on another one in the tree.
pub fn process_vm(a: [u64; 6], write: bool) -> i64 {
    let [pid, local, n_local, remote, n_remote, flags] = a;
    if flags != 0 || n_local > 1024 || n_remote > 1024 {
        return -EINVAL;
    }
    let iov = |p: u64, n: u64| -> Result<(Vec<(u64, usize)>, u64), i64> {
        if mm::reach(p, 16 * n, false) < 16 * n {
            return Err(-EFAULT);
        }
        let mut total = 0u64;
        let list = (0..n)
            .map(|i| {
                // SAFETY: the guest's iovec vector, just seen to be readable.
                let (base, len) =
                    unsafe { (mem::read(p + 16 * i, 8), mem::read(p + 16 * i + 8, 8)) };
                total = total.saturating_add(len);
                (base, len as usize)
            })
            .collect();
        // Linux's lengths add up to a ssize_t.
        match i64::try_from(total) {
            Ok(_) => Ok((list, total)),
            Err(_) => Err(-EINVAL),
        }
    };
    // In Linux's order: with nothing to move the process is not even looked for.
    let local = match iov(local, n_local) {
        Ok((_, 0)) => return 0,
        Ok((list, _)) => list,
        Err(e) => return e,
    };
    let remote = match iov(remote, n_remote) {
        Ok((_, 0)) => return 0,
        Ok((list, _)) => list,
        Err(e) => return e,
    };
    let Some(real) = tree::real(pid as u32) else {
        return -ESRCH;
    };
    if real != std::process::id() {
        if !tree::pids().contains(&real) {
            return -ESRCH;
        }
        if !procfs::may_attach(pid as u32) {
            return -EPERM;
        }
    }
    vmaccess::copy(real, &local, &remote, write)
}
