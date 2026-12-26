//! Bad pointers: Linux answers `EFAULT` to a structure it cannot read or write in the program,
//! and programs count on it (some programs check that way that a page is read-only). The loader reads
//! and writes the guest's memory as its own, so the pointers of a call are tried before it runs.
//!
//! The try is one instruction whose fault the exception handler knows ([`recover`]): it costs
//! nothing when the pointer is good, and the pages that are still to be mapped are, as with any
//! other access.

use std::arch::global_asm;

global_asm!(
    ".globl elfo_try_read",
    ".globl elfo_try_write",
    ".globl elfo_try_failed",
    "elfo_try_read:",
    "mov al, byte ptr [rcx]",
    "xor eax, eax",
    "ret",
    // Changes nothing, even with another thread writing there.
    "elfo_try_write:",
    "lock or byte ptr [rcx], 0",
    "xor eax, eax",
    "ret",
    "elfo_try_failed:",
    "mov eax, 1",
    "ret",
);

unsafe extern "win64" {
    fn elfo_try_read(addr: u64) -> u32;
    fn elfo_try_write(addr: u64) -> u32;
    fn elfo_try_failed(addr: u64) -> u32;
}

/// Where to go on after a fault at `rip` that nothing resolved, if it is one of a try.
pub fn recover(rip: u64) -> Option<u64> {
    let of = |f: unsafe extern "win64" fn(u64) -> u32| f as *const () as u64;
    (rip == of(elfo_try_read) || rip == of(elfo_try_write)).then(|| of(elfo_try_failed))
}

/// What a call does with one of its arguments.
#[derive(Clone, Copy)]
enum Use {
    /// Reads a structure of so many bytes, or a text or a buffer from its first byte on.
    Reads(usize, u64),
    /// Writes a structure of so many bytes, or a buffer from its first byte on.
    Writes(usize, u64),
}
use Use::{Reads, Writes};

/// The pointers of `nr`. A buffer counts by its first byte: Linux moves what fits before the bad
/// page. A null one is left for the call, where it often means "not given".
const fn pointers(nr: u64) -> &'static [Use] {
    match nr {
        // read, recvfrom, getdents64, getrandom and getcwd; write and sendto.
        0 | 17 | 45 | 217 => &[Writes(1, 1)],
        79 | 318 => &[Writes(0, 1)],
        1 | 18 | 44 => &[Reads(1, 1)],
        // The calls with one path: open, access, execve, truncate, chdir, mkdir, rmdir, creat,
        // unlink, chmod, chown, lchown, utime, mknod, chroot, mq_unlink and memfd_create.
        2 | 21 | 59 | 76 | 80 | 83 | 84 | 85 | 87 | 90 | 92 | 94 | 132 | 133 | 161 | 241 | 319 => {
            &[Reads(0, 1)]
        }
        // stat and lstat; fstat; newfstatat.
        4 | 6 => &[Reads(0, 1), Writes(1, 144)],
        5 => &[Writes(1, 144)],
        262 => &[Reads(1, 1), Writes(2, 144)],
        332 => &[Reads(1, 1), Writes(4, 256)],
        // rename, link and symlink.
        82 | 86 | 88 => &[Reads(0, 1), Reads(1, 1)],
        // readlink and readlinkat.
        89 => &[Reads(0, 1), Writes(1, 1)],
        267 => &[Reads(1, 1), Writes(2, 1)],
        // inotify_add_watch, openat, mkdirat, mknodat, fchownat, unlinkat, fchmodat, faccessat,
        // execveat and the later versions of these.
        254 | 257 | 258 | 259 | 260 | 263 | 268 | 269 | 322 | 439 | 452 => &[Reads(1, 1)],
        // renameat, linkat and renameat2; symlinkat.
        264 | 265 | 316 => &[Reads(1, 1), Reads(3, 1)],
        266 => &[Reads(0, 1), Reads(2, 1)],
        // poll and ppoll; the vectors.
        7 => &[Writes(0, 1)],
        271 => &[Writes(0, 1), Reads(2, 16), Reads(3, 8)],
        19 | 20 | 295 | 296 | 327 | 328 => &[Reads(1, 16)],
        // rt_sigaction, rt_sigprocmask, rt_sigpending and rt_sigsuspend.
        13 => &[Reads(1, 32), Writes(2, 32)],
        14 => &[Reads(1, 8), Writes(2, 8)],
        127 => &[Writes(0, 8)],
        130 => &[Reads(0, 8)],
        // pipe and pipe2; socketpair; accept and the names of sockets.
        22 | 293 => &[Writes(0, 8)],
        53 => &[Writes(3, 8)],
        42 | 49 => &[Reads(1, 1)],
        46 => &[Reads(1, 56)],
        47 => &[Writes(1, 56)],
        // setsockopt and getsockopt.
        54 => &[Reads(3, 1)],
        55 => &[Writes(4, 4)],
        // select.
        23 => &[Writes(1, 8), Writes(2, 8), Writes(3, 8), Reads(4, 16)],
        // nanosleep, clock_nanosleep and the timers.
        35 => &[Reads(0, 16)],
        230 => &[Reads(2, 16)],
        36 => &[Writes(1, 32)],
        38 => &[Reads(1, 32), Writes(2, 32)],
        223 | 286 => &[Reads(2, 32), Writes(3, 32)],
        224 | 287 => &[Writes(1, 32)],
        // uname, gettimeofday, sysinfo, times, statfs and fstatfs.
        63 => &[Writes(0, 390)],
        96 => &[Writes(0, 16)],
        99 => &[Writes(0, 112)],
        100 => &[Writes(0, 32)],
        137 => &[Reads(0, 1), Writes(1, 120)],
        138 => &[Writes(1, 120)],
        // getrlimit, setrlimit, prlimit64 and getrusage.
        97 => &[Writes(1, 16)],
        160 => &[Reads(1, 16)],
        302 => &[Reads(2, 16), Writes(3, 16)],
        98 => &[Writes(1, 144)],
        // wait4 and waitid.
        61 => &[Writes(1, 4), Writes(3, 144)],
        247 => &[Writes(2, 128)],
        // time, clock_gettime and clock_getres.
        201 => &[Writes(0, 8)],
        228 | 229 => &[Writes(1, 16)],
        // sched_setattr and sched_getattr.
        314 => &[Reads(1, 4)],
        315 => &[Writes(1, 48)],
        // sched_setaffinity and sched_getaffinity.
        203 => &[Reads(2, 1)],
        204 => &[Writes(2, 1)],
        // epoll_wait and epoll_pwait; epoll_ctl.
        232 | 281 => &[Writes(1, 12)],
        233 => &[Reads(3, 12)],
        // signalfd and signalfd4.
        282 | 289 => &[Reads(1, 8)],
        _ => &[],
    }
}

/// Whether the call says itself that it has nothing behind its pointers.
fn idle(nr: u64, a: &[u64; 6]) -> bool {
    match nr {
        // The bytes of a buffer, or how many vectors there are.
        0 | 1 | 17..=20 | 44 | 45 | 295 | 296 | 327 | 328 => a[2] == 0,
        // poll, ppoll and getrandom; select.
        7 | 271 | 318 => a[1] == 0,
        23 => a[0] == 0,
        // setsockopt; epoll_ctl to take a descriptor out.
        54 => a[4] == 0,
        233 => a[1] == 2,
        _ => false,
    }
}

/// Whether the byte at `addr` can be read (or written), after mapping it if that was still to be
/// done.
pub fn good(addr: u64, write: bool) -> bool {
    // SAFETY: the access is the first instruction of either, and the exception handler makes it
    // return 1 if it cannot be done.
    unsafe {
        if write {
            elfo_try_write(addr) == 0
        } else {
            elfo_try_read(addr) == 0
        }
    }
}

/// Whether the call can use the memory its arguments point to.
pub fn usable(nr: u64, a: &[u64; 6]) -> bool {
    let all = if idle(nr, a) { &[] } else { pointers(nr) };
    all.iter().all(|&p| {
        let (at, len, write) = match p {
            Reads(i, len) => (a[i], len, false),
            Writes(i, len) => (a[i], len, true),
        };
        // An address past the end of user memory is no address at all.
        const TOP: u64 = 0x7fff_ffff_f000;
        let last = at.wrapping_add(len - 1);
        at == 0
            || at < TOP
                && last < TOP
                && good(at, write)
                && (at >> 12 == last >> 12 || good(last, write))
    })
}
