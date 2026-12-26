//! Table of Linux (x86-64) syscalls translated to Windows.
//! Arguments: rdi, rsi, rdx, r10, r8, r9. Return value in rax (negative = -errno).

use crate::{exec, futex, mm, process, signals, threads, tree};
pub use fs::chmod_at;
pub use random::random;

use crate::files::ops::AT_FDCWD;
use crate::ptrace::tracee;

mod aio;
mod fs;
pub(crate) mod info;
mod io;
mod misc;
mod narrow;
pub(crate) mod pointers;
pub mod proc;

/// What `uname` reports.
pub const KERNEL_RELEASE: &str = "6.1.0-elfo";
pub const KERNEL_VERSION: &str = "#1 elfo";
mod random;
pub mod sched;
pub(crate) mod wait;
pub use proc::{clock, getpid};
pub(crate) mod network;

use crate::trace;
use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT;

pub mod errno {
    /// Internal: the syscall was interrupted and restarts if the handler asks for SA_RESTART.
    pub const ERESTART: i64 = 512;
    /// It is done again unless a handler runs, and by [`super::SYS_RESTART`] the last one. Only in
    /// threads that are traced.
    pub const ERESTARTNOHAND: i64 = 514;
    pub const ERESTART_RESTARTBLOCK: i64 = 516;
    pub const EOPNOTSUPP: i64 = 95;
    pub const ENOENT: i64 = 2;
    pub const EROFS: i64 = 30;
    pub const EDEADLK: i64 = 35;
    pub const EOVERFLOW: i64 = 75;
    pub const ENOLCK: i64 = 37;
    pub const EEXIST: i64 = 17;
    pub const EISDIR: i64 = 21;
    pub const ENOTDIR: i64 = 20;
    pub const EIO: i64 = 5;
    pub const EACCES: i64 = 13;
    pub const ENODEV: i64 = 19;
    pub const EBADF: i64 = 9;
    pub const EBADFD: i64 = 77;
    pub const EFAULT: i64 = 14;
    pub const ENOMEM: i64 = 12;
    pub const EINVAL: i64 = 22;
    pub const EINTR: i64 = 4;
    pub const E2BIG: i64 = 7;
    pub const ENOEXEC: i64 = 8;
    pub const ENFILE: i64 = 23;
    pub const EMFILE: i64 = 24;
    pub const ENXIO: i64 = 6;
    pub const ERANGE: i64 = 34;
    pub const ENOTTY: i64 = 25;
    pub const ENOSYS: i64 = 38;
    pub const EPERM: i64 = 1;
    pub const EAGAIN: i64 = 11;
    pub const ETIMEDOUT: i64 = 110;
    pub const ESRCH: i64 = 3;
    pub const ECHILD: i64 = 10;
    pub const ENODATA: i64 = 61;
    pub const EBUSY: i64 = 16;
    pub const EXDEV: i64 = 18;
    pub const ENOSPC: i64 = 28;
    pub const EFBIG: i64 = 27;
    pub const EIDRM: i64 = 43;
    pub const ENOMSG: i64 = 42;
    pub const ESPIPE: i64 = 29;
    pub const EPIPE: i64 = 32;
    pub const ENAMETOOLONG: i64 = 36;
    pub const ENOTEMPTY: i64 = 39;
    pub const ELOOP: i64 = 40;
    pub const ECONNABORTED: i64 = 103;
    pub const ECONNRESET: i64 = 104;
    pub const EINPROGRESS: i64 = 115;
    pub const EALREADY: i64 = 114;
    pub const EHOSTUNREACH: i64 = 113;
    pub const ENETUNREACH: i64 = 101;
    pub const ECONNREFUSED: i64 = 111;
    pub const EADDRINUSE: i64 = 98;
    pub const EADDRNOTAVAIL: i64 = 99;
    pub const EISCONN: i64 = 106;
    pub const ENOBUFS: i64 = 105;
    pub const ENOTCONN: i64 = 107;
    pub const EAFNOSUPPORT: i64 = 97;
    pub const ESOCKTNOSUPPORT: i64 = 94;
    pub const EPROTONOSUPPORT: i64 = 93;
    pub const ENOPROTOOPT: i64 = 92;
    pub const EDESTADDRREQ: i64 = 89;
    pub const EMSGSIZE: i64 = 90;
    pub const ENOTSOCK: i64 = 88;
    pub const EMLINK: i64 = 31;
    pub const ESTALE: i64 = 116;
}

const SYS_MMAP: u64 = 9;
const SYS_PREAD64: u64 = 17;
const SYS_MADVISE: u64 = 28;
const SYS_FALLOCATE: u64 = 285;
const SYS_PWRITE64: u64 = 18;
const SYS_MSYNC: u64 = 26;
const SYS_MINCORE: u64 = 27;
const SYS_DUP: u64 = 32;
const SYS_GETRANDOM: u64 = 318;
const SYS_GETTID: u64 = 186;
const SYS_READV: u64 = 19;
const SYS_MREMAP: u64 = 25;
const SYS_DUP2: u64 = 33;
const SYS_DUP3: u64 = 292;
const SYS_FTRUNCATE: u64 = 77;
const SYS_UNLINK: u64 = 87;
const SYS_UNLINKAT: u64 = 263;
const SYS_MPROTECT: u64 = 10;
const SYS_MUNMAP: u64 = 11;
const SYS_BRK: u64 = 12;
const SYS_READ: u64 = 0;
const SYS_STAT: u64 = 4;
const SYS_READLINK: u64 = 89;
const SYS_READLINKAT: u64 = 267;
const SYS_LSTAT: u64 = 6;
const SYS_RT_SIGACTION: u64 = 13;
const SYS_RT_SIGPROCMASK: u64 = 14;
const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const SYS_GETTIMEOFDAY: u64 = 96;
const SYS_GETDENTS64: u64 = 217;
const SYS_CLOCK_GETTIME: u64 = 228;
const SYS_CLOCK_GETRES: u64 = 229;
const SYS_SENDFILE: u64 = 40;
const SYS_UNAME: u64 = 63;
const SYS_PERSONALITY: u64 = 135;
const SYS_WRITE: u64 = 1;
const SYS_OPEN: u64 = 2;
const SYS_CLOSE: u64 = 3;
const SYS_FSTAT: u64 = 5;
const SYS_LSEEK: u64 = 8;
const SYS_FCNTL: u64 = 72;
const SYS_GETCWD: u64 = 79;
const SYS_OPENAT: u64 = 257;
const SYS_OPENAT2: u64 = 437;
const SYS_NEWFSTATAT: u64 = 262;
const SYS_IOCTL: u64 = 16;
const SYS_WRITEV: u64 = 20;
const SYS_PREADV: u64 = 295;
const SYS_PWRITEV: u64 = 296;
const SYS_PREADV2: u64 = 327;
const SYS_PWRITEV2: u64 = 328;
const SYS_EXIT: u64 = 60;
const SYS_GETPID: u64 = 39;
const SYS_GETUID: u64 = 102;
const SYS_GETGID: u64 = 104;
const SYS_GETEUID: u64 = 107;
const SYS_GETEGID: u64 = 108;
const SYS_GETPPID: u64 = 110;
const SYS_ARCH_PRCTL: u64 = 158;
const SYS_PRCTL: u64 = 157;
const SYS_ACCESS: u64 = 21;
const SYS_GETRLIMIT: u64 = 97;
const SYS_SETRLIMIT: u64 = 160;
const SYS_CAPGET: u64 = 125;
const SYS_CAPSET: u64 = 126;
const SYS_PRLIMIT64: u64 = 302;
const SYS_SET_TID_ADDRESS: u64 = 218;
const SYS_EXIT_GROUP: u64 = 231;
const SYS_FUTEX: u64 = 202;
const SYS_WAIT4: u64 = 61;
const SYS_GETRUSAGE: u64 = 98;
const SYS_TIMES: u64 = 100;
const SYS_COPY_FILE_RANGE: u64 = 326;
const SYS_WAITID: u64 = 247;
const SYS_FLOCK: u64 = 73;
const SYS_FSYNC: u64 = 74;
const SYS_FDATASYNC: u64 = 75;
const SYS_TRUNCATE: u64 = 76;
const SYS_CHDIR: u64 = 80;
const SYS_CHROOT: u64 = 161;
const SYS_FCHDIR: u64 = 81;
const SYS_RENAME: u64 = 82;
const SYS_MKDIR: u64 = 83;
const SYS_RMDIR: u64 = 84;
const SYS_CREAT: u64 = 85;
const SYS_LINK: u64 = 86;
const SYS_SYMLINK: u64 = 88;
const SYS_CHMOD: u64 = 90;
const SYS_FCHMOD: u64 = 91;
const SYS_CHOWN: u64 = 92;
const SYS_FCHOWN: u64 = 93;
const SYS_LCHOWN: u64 = 94;
const SYS_UMASK: u64 = 95;
const SYS_SYSINFO: u64 = 99;
const SYS_SYSLOG: u64 = 103;
const SYS_SETUID: u64 = 105;
const SYS_SETGID: u64 = 106;
const SYS_SETPGID: u64 = 109;
const SYS_GETPGRP: u64 = 111;
const SYS_SETSID: u64 = 112;
const SYS_SETREUID: u64 = 113;
const SYS_SETREGID: u64 = 114;
const SYS_GETGROUPS: u64 = 115;
const SYS_SETGROUPS: u64 = 116;
const SYS_SETRESUID: u64 = 117;
const SYS_GETRESUID: u64 = 118;
const SYS_SETRESGID: u64 = 119;
const SYS_GETRESGID: u64 = 120;
const SYS_SETFSUID: u64 = 122;
const SYS_SETFSGID: u64 = 123;
const SYS_GETPGID: u64 = 121;
const SYS_GETSID: u64 = 124;
const SYS_UTIME: u64 = 132;
const SYS_MKNOD: u64 = 133;
const SYS_STATFS: u64 = 137;
const SYS_FSTATFS: u64 = 138;
const SYS_GETPRIORITY: u64 = 140;
const SYS_SETPRIORITY: u64 = 141;
const SYS_SYNC: u64 = 162;
const SYS_NANOSLEEP: u64 = 35;
const SYS_RESTART: u64 = 219;
const SYS_SCHED_YIELD: u64 = 24;
const SYS_SCHED_SETPARAM: u64 = 142;
const SYS_SCHED_GETPARAM: u64 = 143;
const SYS_SCHED_SETSCHEDULER: u64 = 144;
const SYS_SCHED_GETSCHEDULER: u64 = 145;
const SYS_SCHED_GET_PRIORITY_MAX: u64 = 146;
const SYS_SCHED_GET_PRIORITY_MIN: u64 = 147;
const SYS_SCHED_GETAFFINITY: u64 = 204;
const SYS_SCHED_SETAFFINITY: u64 = 203;
const SYS_GETCPU: u64 = 309;
const SYS_MBIND: u64 = 237;
const SYS_SET_MEMPOLICY: u64 = 238;
const SYS_GET_MEMPOLICY: u64 = 239;
const SYS_CLOCK_NANOSLEEP: u64 = 230;
const SYS_UTIMES: u64 = 235;
const SYS_MKDIRAT: u64 = 258;
const SYS_MKNODAT: u64 = 259;
const SYS_FCHOWNAT: u64 = 260;
const SYS_FUTIMESAT: u64 = 261;
const SYS_RENAMEAT: u64 = 264;
const SYS_LINKAT: u64 = 265;
const SYS_SYMLINKAT: u64 = 266;
const SYS_FCHMODAT: u64 = 268;
const SYS_FACCESSAT: u64 = 269;
const SYS_UTIMENSAT: u64 = 280;
const SYS_SYNCFS: u64 = 306;
const SYS_RENAMEAT2: u64 = 316;
const SYS_FACCESSAT2: u64 = 439;
const SYS_FCHMODAT2: u64 = 452;
const SYS_PIPE: u64 = 22;
const SYS_CLONE: u64 = 56;
const SYS_FORK: u64 = 57;
const SYS_VFORK: u64 = 58;
const SYS_EXECVE: u64 = 59;
const SYS_PIPE2: u64 = 293;
const SYS_EXECVEAT: u64 = 322;
const SYS_IO_URING_SETUP: u64 = 425;
const SYS_IO_URING_REGISTER: u64 = 427;
const SYS_CLONE3: u64 = 435;
const SYS_SCHED_SETATTR: u64 = 314;
const SYS_SCHED_GETATTR: u64 = 315;
const SYS_LANDLOCK_CREATE_RULESET: u64 = 444;
const SYS_LANDLOCK_RESTRICT_SELF: u64 = 446;
const SYS_PAUSE: u64 = 34;
const SYS_SOCKET: u64 = 41;
const SYS_CONNECT: u64 = 42;
const SYS_ACCEPT: u64 = 43;
const SYS_SENDTO: u64 = 44;
const SYS_RECVFROM: u64 = 45;
const SYS_SENDMSG: u64 = 46;
const SYS_RECVMSG: u64 = 47;
const SYS_SHUTDOWN: u64 = 48;
const SYS_BIND: u64 = 49;
const SYS_LISTEN: u64 = 50;
const SYS_GETSOCKNAME: u64 = 51;
const SYS_GETPEERNAME: u64 = 52;
const SYS_SOCKETPAIR: u64 = 53;
const SYS_SHMGET: u64 = 29;
const SYS_SHMAT: u64 = 30;
const SYS_SHMCTL: u64 = 31;
const SYS_SEMGET: u64 = 64;
const SYS_SEMOP: u64 = 65;
const SYS_SEMCTL: u64 = 66;
const SYS_SHMDT: u64 = 67;
const SYS_MSGGET: u64 = 68;
const SYS_MSGSND: u64 = 69;
const SYS_MSGRCV: u64 = 70;
const SYS_MSGCTL: u64 = 71;
const SYS_SEMTIMEDOP: u64 = 220;
const SYS_SETSOCKOPT: u64 = 54;
const SYS_GETSOCKOPT: u64 = 55;
const SYS_ACCEPT4: u64 = 288;
const SYS_RECVMMSG: u64 = 299;
const SYS_SENDMMSG: u64 = 307;
const SYS_POLL: u64 = 7;
const SYS_SELECT: u64 = 23;
const SYS_EPOLL_CREATE: u64 = 213;
const SYS_SIGNALFD: u64 = 282;
const SYS_SIGNALFD4: u64 = 289;
const SYS_EPOLL_WAIT: u64 = 232;
const SYS_EPOLL_CTL: u64 = 233;
const SYS_PSELECT6: u64 = 270;
const SYS_PPOLL: u64 = 271;
const SYS_EPOLL_PWAIT: u64 = 281;
const SYS_EPOLL_CREATE1: u64 = 291;
const SYS_KILL: u64 = 62;
const SYS_RT_SIGPENDING: u64 = 127;
const SYS_RT_SIGSUSPEND: u64 = 130;
const SYS_TKILL: u64 = 200;
const SYS_SET_ROBUST_LIST: u64 = 273;
const SYS_GET_ROBUST_LIST: u64 = 274;
const SYS_TIME: u64 = 201;
const SYS_IO_SETUP: u64 = 206;
const SYS_IO_DESTROY: u64 = 207;
const SYS_IO_GETEVENTS: u64 = 208;
const SYS_IO_SUBMIT: u64 = 209;
const SYS_IO_CANCEL: u64 = 210;
const SYS_FADVISE64: u64 = 221;
const SYS_SYNC_FILE_RANGE: u64 = 277;
const SYS_MEMBARRIER: u64 = 324;
const SYS_PTRACE: u64 = 101;
const SYS_PERF_EVENT_OPEN: u64 = 298;
const SYS_RSEQ: u64 = 334;
const SYS_PKEY_ALLOC: u64 = 330;
/// The overlay a container's root is on makes no handles, unless it is mounted with `nfs_export`.
const SYS_NAME_TO_HANDLE_AT: u64 = 303;
const SYS_TGKILL: u64 = 234;
const SYS_ALARM: u64 = 37;
const SYS_SETITIMER: u64 = 38;
const SYS_GETITIMER: u64 = 36;
const SYS_RT_SIGTIMEDWAIT: u64 = 128;
const SYS_RT_SIGQUEUEINFO: u64 = 129;
const SYS_TIMER_CREATE: u64 = 222;
const SYS_TIMER_SETTIME: u64 = 223;
const SYS_TIMER_GETTIME: u64 = 224;
const SYS_TIMER_GETOVERRUN: u64 = 225;
const SYS_TIMER_DELETE: u64 = 226;
const SYS_RT_TGSIGQUEUEINFO: u64 = 297;

/// clone with CLONE_THREAD needs all the registers, so it only exists on the int3 path.
pub fn thread_clone(c: &CONTEXT, result_value: u64) -> Option<i64> {
    const CLONE_THREAD: u64 = 0x0001_0000;
    (c.Rax == SYS_CLONE && c.Rdi & CLONE_THREAD != 0)
        .then(|| threads::create(c, result_value, c.Rdi, c.Rsi, c.Rdx, c.R10, c.R8))
}

/// Runs the syscall described by the context (rax = number) and returns the value for rax.
pub fn dispatch(c: &CONTEXT) -> i64 {
    call(c.Rax, [c.Rdi, c.Rsi, c.Rdx, c.R10, c.R8, c.R9])
}

/// Trampoline entry: the stubs call this function with the number and the six arguments.
/// Win64 ABI (it is called from generated code), hence `extern "win64"`.
pub extern "win64" fn fast(nr: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> i64 {
    if tracee::active() && tracee::defer() {
        return nr as i64;
    }
    let ret = call(nr, [a0, a1, a2, a3, a4, a5]);
    if let Some(destination) = detour(nr, ret) {
        threads::goes_for_host(destination);
    }
    ret
}

/// The system call to do in place of `nr`, which answered `ret` as a signal cut it, if no handler runs.
pub fn again(nr: u64, ret: i64) -> Option<u64> {
    match -ret {
        errno::ERESTART | errno::ERESTARTNOHAND => Some(nr),
        errno::ERESTART_RESTARTBLOCK => Some(SYS_RESTART),
        _ => None,
    }
}

/// The syscall plus the effects the kernel performs on the way back.
fn call(mut nr: u64, a: [u64; 6]) -> i64 {
    loop {
        let ret = {
            let _d = threads::enter();
            dispatch_nr(nr, a)
        };
        const MSG_NOSIGNAL: u64 = 0x4000;
        let generate_sigpipe = match nr {
            SYS_WRITE | SYS_WRITEV | SYS_PWRITE64 | SYS_PWRITEV2 | SYS_SENDFILE => true,
            SYS_SENDTO | SYS_SENDMMSG => a[3] & MSG_NOSIGNAL == 0,
            SYS_SENDMSG => a[2] & MSG_NOSIGNAL == 0,
            _ => false,
        };
        if ret == -errno::EPIPE && generate_sigpipe {
            signals::tkill(u64::from(threads::gettid()), u64::from(signals::SIGPIPE));
        }
        if threads::end_now() {
            return ret;
        }
        let deliver = {
            let _d = threads::enter();
            signals::delivery()
        };
        // With no handler to run, the interrupted syscall just restarts.
        if !deliver && let Some(next) = again(nr, ret) {
            // The one with a mask of its own puts it back when it is done again.
            if let Some(m) = signals::mask_previous() {
                signals::define_mask(m);
            }
            nr = next;
            continue;
        }
        // Delivery needs all the registers: the int3 after the syscall does it.
        if deliver {
            signals::interrupted(nr);
            signals::delivery::mark(true);
        }
        return ret;
    }
}

/// The syscall does not return to the program: a successful execve, or the end of the thread.
pub fn detour(nr: u64, ret: i64) -> Option<extern "win64" fn() -> !> {
    if threads::end_now() {
        Some(threads::end)
    } else if matches!(nr, SYS_EXECVE | SYS_EXECVEAT) && ret == 0 {
        Some(exec::swap)
    } else {
        None
    }
}

fn dispatch_nr(nr: u64, a: [u64; 6]) -> i64 {
    let a = narrow::arguments(nr, a);
    let start = crate::trace::start();
    let r = if pointers::usable(nr, &a) {
        match run(nr, a) {
            r if r == -errno::ERESTART_RESTARTBLOCK && nr != SYS_RESTART => {
                signals::hold(nr, a);
                r
            }
            r => r,
        }
    } else {
        -errno::EFAULT
    };
    crate::trace::call_done(nr, start);
    trace!(
        "{}.{} syscall {nr}({a:x?}){} = {r:#x}",
        tree::my(),
        threads::gettid(),
        path_of(nr, a)
    );
    if r > 0 {
        charge_read(nr, a, r as u64);
    }
    crate::files::tell_files(false);
    crate::iocount::count(nr, &a, r);
    // A file that shrinks takes its views with it (what grows is mapped on the access fault).
    const O_TRUNC: u64 = 0o1000;
    match nr {
        SYS_FALLOCATE | SYS_FTRUNCATE | SYS_TRUNCATE | SYS_CREAT => crate::mm::follow(),
        SYS_OPEN if a[1] & O_TRUNC != 0 => crate::mm::follow(),
        SYS_OPENAT if a[2] & O_TRUNC != 0 => crate::mm::follow(),
        SYS_OPENAT2 => crate::mm::follow(),
        SYS_OPEN | SYS_OPENAT => crate::mm::follow_others(),
        _ => {}
    }
    const O_CREAT: u64 = 0o100;
    match nr {
        SYS_OPEN if a[1] & O_CREAT == 0 => {}
        SYS_OPENAT if a[2] & O_CREAT == 0 => {}
        SYS_OPEN | SYS_OPENAT | SYS_OPENAT2 | SYS_CREAT | SYS_MKDIR | SYS_MKDIRAT | SYS_MKNOD
        | SYS_MKNODAT | SYS_LINK | SYS_LINKAT | SYS_SYMLINK | SYS_SYMLINKAT | SYS_BIND
        | SYS_UNLINK | SYS_UNLINKAT | SYS_RMDIR | SYS_RENAME | SYS_RENAMEAT | SYS_RENAMEAT2
            if r >= 0 =>
        {
            crate::files::follow::changed();
        }
        _ => {}
    }
    r
}

/// The path the call takes, for the trace.
fn path_of(nr: u64, a: [u64; 6]) -> String {
    let at = match nr {
        SYS_OPEN | SYS_STAT | SYS_LSTAT | SYS_ACCESS | SYS_READLINK | SYS_EXECVE | SYS_UNLINK
        | SYS_STATFS | SYS_MKDIR => a[0],
        SYS_OPENAT | SYS_NEWFSTATAT | SYS_READLINKAT | SYS_FACCESSAT | SYS_FACCESSAT2
        | SYS_UNLINKAT | 254 | 332 => a[1],
        _ => return String::new(),
    };
    if at == 0 || !pointers::usable(nr, &a) {
        return String::new();
    }
    // SAFETY: the guest's C string, which the call has just read.
    format!(" {:?}", unsafe { crate::mem::cstr(at, 256) })
}

/// The data a `read` puts in the guest's memory is charged to it, zeros included.
fn charge_read(nr: u64, a: [u64; 6], n: u64) {
    match nr {
        // recvfrom with MSG_TRUNC reports more than the buffer took.
        SYS_READ | SYS_PREAD64 | SYS_RECVFROM => crate::charge::wrote(a[1], n.min(a[2])),
        SYS_READV | SYS_PREADV | SYS_PREADV2 => {
            let mut left = n;
            for i in 0..a[2] {
                if left == 0 {
                    break;
                }
                // SAFETY: the guest's iovec array, which the call just used.
                let (base, len) = unsafe {
                    (
                        crate::mem::read(a[1] + 16 * i, 8),
                        crate::mem::read(a[1] + 16 * i + 8, 8),
                    )
                };
                crate::charge::wrote(base, len.min(left));
                left -= len.min(left);
            }
        }
        _ => {}
    }
}

/// The calls on the file of the descriptor in their first argument, which an O_PATH descriptor
/// does not give. The others refuse it where they check the access asked for at open.
fn on_the_file(nr: u64) -> bool {
    matches!(
        nr,
        SYS_FTRUNCATE
            | SYS_FALLOCATE
            | SYS_LSEEK
            | SYS_GETDENTS64
            | SYS_FLOCK
            | SYS_FSYNC
            | SYS_FDATASYNC
            | SYS_SYNCFS
            | SYS_SYNC_FILE_RANGE
            | SYS_FADVISE64
            // fsetxattr, fgetxattr, flistxattr and fremovexattr.
            | 190 | 193 | 196 | 199
    )
}

fn run(nr: u64, a: [u64; 6]) -> i64 {
    trace!(
        "{}.{} call {nr}({a:x?}){}",
        tree::my(),
        threads::gettid(),
        path_of(nr, a)
    );
    if on_the_file(nr) && crate::files::is_path(a[0]) {
        return -errno::EBADF;
    }
    match nr {
        crate::gpu::SYS_ELFO_VULKAN => crate::gpu::syscall(a[0], a[1], a[2]),
        SYS_WRITE => io::write(a[0], a[1], a[2]),
        SYS_READ => fs::read(a[0], a[1], a[2]),
        SYS_STAT => fs::newfstatat(AT_FDCWD, a[0], a[1], 0),
        SYS_LSTAT => fs::newfstatat(AT_FDCWD, a[0], a[1], AT_SYMLINK_NOFOLLOW),
        SYS_RT_SIGACTION => signals::rt_sigaction(a[0], a[1], a[2]),
        SYS_RT_SIGPENDING => signals::rt_sigpending(a[0]),
        SYS_RT_SIGSUSPEND => signals::suspend(Some(a[0])),
        SYS_PAUSE => signals::suspend(None),
        SYS_RT_SIGTIMEDWAIT => signals::rt_sigtimedwait(a[0], a[1], a[2]),
        SYS_RT_SIGQUEUEINFO => signals::sigqueue(a[0], None, a[1], a[2]),
        SYS_RT_TGSIGQUEUEINFO => signals::sigqueue(a[0], Some(a[1]), a[2], a[3]),
        SYS_ALARM => signals::clocks::alarm(a[0]),
        SYS_SETITIMER => signals::clocks::setitimer(a[0], a[1], a[2]),
        SYS_GETITIMER => signals::clocks::getitimer(a[0], a[1]),
        SYS_TIMER_CREATE => signals::clocks::timer_create(a[0], a[1], a[2]),
        SYS_TIMER_SETTIME => signals::clocks::timer_settime(a[0], a[1], a[2], a[3]),
        SYS_TIMER_GETTIME => signals::clocks::timer_gettime(a[0], a[1]),
        SYS_TIMER_GETOVERRUN => signals::clocks::timer_getoverrun(a[0]),
        SYS_TIMER_DELETE => signals::clocks::timer_delete(a[0]),
        SYS_SOCKET => network::socket(a[0], a[1], a[2]),
        SYS_SOCKETPAIR => network::socketpair(a[0], a[1], a[2], a[3]),
        170 => crate::sysv::define_uts(false, a[0], a[1]),
        171 => crate::sysv::define_uts(true, a[0], a[1]),
        272 => crate::sysv::unshare(a[0]),
        SYS_SHMGET => crate::sysv::shmget(a[0], a[1], a[2]),
        SYS_SHMAT => crate::sysv::shmat(a[0], a[1], a[2]),
        SYS_SHMCTL => crate::sysv::shmctl(a[0], a[1], a[2]),
        SYS_SHMDT => crate::sysv::shmdt(a[0]),
        SYS_SEMGET => crate::sysv::semget(a[0], a[1], a[2]),
        SYS_SEMOP => crate::sysv::semop(a[0], a[1], a[2]),
        SYS_SEMCTL => crate::sysv::semctl(a[0], a[1], a[2], a[3]),
        SYS_SEMTIMEDOP => crate::sysv::semtimedop(a[0], a[1], a[2], a[3]),
        SYS_MSGGET => crate::sysv::msgget(a[0], a[1]),
        SYS_MSGSND => crate::sysv::msgsnd(a[0], a[1], a[2], a[3]),
        SYS_MSGRCV => crate::sysv::msgrcv(a[0], a[1], a[2], a[3], a[4]),
        SYS_MSGCTL => crate::sysv::msgctl(a[0], a[1], a[2]),
        SYS_BIND => network::bind(a[0], a[1], a[2]),
        SYS_CONNECT => network::connect(a[0], a[1], a[2]),
        SYS_LISTEN => network::listen(a[0], a[1]),
        SYS_ACCEPT => network::accept(a[0], a[1], a[2], 0),
        SYS_ACCEPT4 => network::accept(a[0], a[1], a[2], a[3]),
        SYS_SHUTDOWN => network::shutdown(a[0], a[1]),
        SYS_GETSOCKNAME => network::getsockname(a[0], a[1], a[2]),
        SYS_GETPEERNAME => network::getpeername(a[0], a[1], a[2]),
        SYS_SENDTO => network::sendto(a[0], a[1], a[2], a[3], a[4], a[5]),
        SYS_RECVFROM => network::recvfrom(a[0], a[1], a[2], a[3], a[4], a[5]),
        SYS_SENDMSG => network::sendmsg(a[0], a[1], a[2]),
        SYS_RECVMSG => network::recvmsg(a[0], a[1], a[2]),
        SYS_SENDMMSG => network::sendmmsg(a[0], a[1], a[2], a[3]),
        SYS_RECVMMSG => network::recvmmsg(a[0], a[1], a[2], a[3]),
        SYS_SETSOCKOPT => network::setsockopt(a[0], a[1], a[2], a[3], a[4]),
        SYS_GETSOCKOPT => network::getsockopt(a[0], a[1], a[2], a[3], a[4]),
        SYS_POLL => wait::poll(a[0], a[1], a[2]),
        SYS_PPOLL => wait::ppoll(a[0], a[1], a[2], a[3]),
        SYS_SELECT => wait::select(a[0], a[1], a[2], a[3], a[4]),
        SYS_PSELECT6 => wait::pselect6(a[0], a[1], a[2], a[3], a[4], a[5]),
        // signalfd(fd, mask, size[, flags]).
        SYS_SIGNALFD => crate::files::signalfd(a[0], a[1], 0),
        SYS_SIGNALFD4 => crate::files::signalfd(a[0], a[1], a[3]),
        284 => misc::eventfd(a[0], 0),
        240 => misc::mq_open(a[0], a[1], a[3]),
        241 => misc::mq_unlink(a[0]),
        242 => misc::mq_timedsend(a[0], a[1], a[2], a[3], a[4]),
        243 => misc::mq_timedreceive(a[0], a[1], a[2], a[3], a[4]),
        244 => misc::mq_notify(a[0], a[1]),
        245 => misc::mq_getsetattr(a[0], a[1], a[2]),
        253 => misc::inotify_init(0),
        294 => misc::inotify_init(a[0]),
        254 => misc::inotify_add_watch(a[0], a[1], a[2]),
        255 => misc::inotify_rm_watch(a[0], a[1]),
        290 => misc::eventfd(a[0], a[1]),
        283 => misc::timerfd_create(a[0], a[1]),
        286 => misc::timerfd_settime(a[0], a[1], a[2], a[3]),
        287 => misc::timerfd_gettime(a[0], a[1]),
        319 => misc::memfd_create(a[0], a[1]),
        434 => misc::pidfd_open(a[0], a[1]),
        424 => misc::pidfd_send_signal(a[0], a[1]),
        436 => misc::close_range(a[0], a[1], a[2]),
        SYS_OPENAT2 => misc::openat2(a[0], a[1], a[2], a[3]),
        332 => misc::statx(a[0], a[1], a[2], a[4]),
        275 => misc::splice(a),
        310 => misc::process_vm(a, false),
        311 => misc::process_vm(a, true),
        // mlock, munlock, mlockall, munlockall and mlock2: nothing leaves memory because of them,
        // but what is locked is kept and shown.
        149 => mm::mlock(a[0], a[1], 0),
        325 => mm::mlock(a[0], a[1], a[2]),
        150 => mm::munlock(a[0], a[1]),
        151 => mm::mlockall(a[0]),
        152 => mm::munlockall(),
        SYS_EPOLL_CREATE => crate::files::wait::create(0),
        SYS_EPOLL_CREATE1 => crate::files::wait::create(a[0]),
        SYS_EPOLL_CTL => wait::epoll_ctl(a[0], a[1], a[2], a[3]),
        SYS_EPOLL_WAIT => wait::epoll_wait(a[0], a[1], a[2], a[3], 0),
        SYS_EPOLL_PWAIT => wait::epoll_wait(a[0], a[1], a[2], a[3], a[4]),
        SYS_KILL => signals::kill(a[0], a[1]),
        SYS_TKILL => signals::tkill(a[0], a[1]),
        SYS_TGKILL => signals::tkill(a[1], a[2]),
        SYS_RT_SIGPROCMASK => signals::rt_sigprocmask(a[0], a[1], a[2]),
        SYS_GETDENTS64 => fs::getdents64(a[0], a[1], a[2]),
        SYS_GETTIMEOFDAY => proc::gettimeofday(a[0]),
        SYS_CLOCK_GETTIME => proc::clock_gettime(a[0], a[1]),
        SYS_CLOCK_GETRES => proc::clock_getres(a[0], a[1]),
        SYS_SENDFILE => fs::sendfile(a[0], a[1], a[2], a[3]),
        SYS_UNAME => proc::uname(a[0]),
        SYS_PERSONALITY => proc::personality(a[0]),
        SYS_OPEN => fs::openat(AT_FDCWD, a[0], a[1], a[2]),
        SYS_OPENAT => fs::openat(a[0], a[1], a[2], a[3]),
        SYS_CLOSE => fs::close(a[0]),
        SYS_FSTAT => fs::fstat(a[0], a[1]),
        SYS_NEWFSTATAT => fs::newfstatat(a[0], a[1], a[2], a[3]),
        SYS_LSEEK => fs::lseek(a[0], a[1], a[2]),
        SYS_FCNTL => fs::fcntl(a[0], a[1], a[2]),
        SYS_DUP => fs::dup(a[0]),
        SYS_GETRANDOM => proc::getrandom(a[0], a[1], a[2]),
        SYS_GETTID => i64::from(threads::gettid()),
        SYS_READV => fs::readv(a[0], a[1], a[2]),
        SYS_MREMAP => mm::mremap(a[0], a[1], a[2], a[3], a[4]),
        SYS_DUP2 => fs::dup2(a[0], a[1]),
        SYS_DUP3 => fs::dup3(a[0], a[1], a[2]),
        SYS_GETCWD => fs::getcwd(a[0], a[1]),
        SYS_BRK => mm::brk(a[0]),
        SYS_MMAP => mm::mmap(a[0], a[1], proc::protection(a[2]), a[3], a[4], a[5]),
        SYS_READLINK => fs::readlinkat(AT_FDCWD, a[0], a[1], a[2]),
        SYS_READLINKAT => fs::readlinkat(a[0], a[1], a[2], a[3]),
        SYS_MUNMAP => threads::munmap(a[0], a[1]),
        SYS_MSYNC => mm::msync(a[0], a[1]),
        SYS_MINCORE => mm::mincore(a[0], a[1], a[2]),
        SYS_MADVISE => mm::madvise(a[0], a[1], a[2]),
        SYS_FALLOCATE => crate::files::fallocate(a[0], a[1], a[2], a[3]),
        SYS_PREAD64 => fs::pread64(a[0], a[1], a[2], a[3]),
        SYS_PWRITE64 => fs::pwrite64(a[0], a[1], a[2], a[3]),
        SYS_FTRUNCATE => fs::ftruncate(a[0], a[1]),
        SYS_UNLINK => fs::unlinkat(AT_FDCWD, a[0], 0),
        SYS_UNLINKAT => fs::unlinkat(a[0], a[1], a[2]),
        SYS_MPROTECT => mm::mprotect(a[0], a[1], proc::protection(a[2])),
        SYS_WRITEV => io::writev(a[0], a[1], a[2]),
        SYS_PREADV => fs::vector_at(a[0], a[1], a[2], a[3], 0, false, false),
        SYS_PWRITEV => fs::vector_at(a[0], a[1], a[2], a[3], 0, true, false),
        SYS_PREADV2 => fs::vector_at(a[0], a[1], a[2], a[3], a[5], false, true),
        SYS_PWRITEV2 => fs::vector_at(a[0], a[1], a[2], a[3], a[5], true, true),
        SYS_IOCTL => fs::ioctl(a[0], a[1], a[2]),
        SYS_GETPID => proc::getpid(),
        SYS_GETPPID => proc::getppid(),
        SYS_GETUID => i64::from(crate::cred::ids()[0]),
        SYS_GETEUID => i64::from(crate::cred::ids()[1]),
        SYS_GETGID => i64::from(crate::cred::ids()[3]),
        SYS_GETEGID => i64::from(crate::cred::ids()[4]),
        SYS_ARCH_PRCTL => proc::arch_prctl(a[0], a[1]),
        SYS_PRCTL => proc::prctl(a[0], a[1], a[2]),
        SYS_GETRLIMIT => proc::getrlimit(a[0], a[1]),
        SYS_SETRLIMIT => proc::setrlimit(a[0], a[1]),
        SYS_PRLIMIT64 => proc::prlimit64(a[1], a[2], a[3]),
        SYS_ACCESS => fs::faccessat(AT_FDCWD, a[0], a[1], 0),
        SYS_SET_TID_ADDRESS => threads::set_tid_address(a[0]),
        SYS_GET_ROBUST_LIST => threads::get_robust_list(a[0], a[1], a[2]),
        SYS_TIME => proc::time(a[0]),
        SYS_IO_SETUP => aio::setup(a[0], a[1]),
        SYS_IO_DESTROY => aio::destroy(a[0]),
        SYS_IO_GETEVENTS => aio::get_events(a[0], a[1], a[2], a[3], a[4]),
        SYS_IO_SUBMIT => aio::submit(a[0], a[1], a[2]),
        SYS_IO_CANCEL => aio::cancel(a[0]),
        // The advice only tunes the kernel's page cache; the descriptor still has to exist.
        SYS_FADVISE64 => crate::files::getfl(a[0]).map_or_else(|e| e, |_| 0),
        SYS_SET_ROBUST_LIST => threads::set_robust_list(a[0], a[1]),
        // musl and glibc have their own fallback path when these do not exist.
        SYS_MEMBARRIER => info::membarrier(a[0], a[1]),
        SYS_RSEQ => -errno::ENOSYS,
        // As a kernel built without Landlock (Docker's default seccomp profile lets these through).
        SYS_LANDLOCK_CREATE_RULESET..=SYS_LANDLOCK_RESTRICT_SELF => -errno::ENOSYS,
        SYS_SCHED_SETATTR => sched::sched_setattr(a[0], a[1], a[2]),
        SYS_SCHED_GETATTR => sched::sched_getattr(a[0], a[1], a[2], a[3]),
        SYS_PKEY_ALLOC => misc::pkey_alloc(a[0], a[1]),
        SYS_NAME_TO_HANDLE_AT => -errno::EOPNOTSUPP,
        SYS_PTRACE => crate::ptrace::tracer::ptrace(a[0], a[1], a[2], a[3]),
        // Like a Docker container without CAP_PERFMON: it exists and is denied.
        SYS_PERF_EVENT_OPEN => -errno::EPERM,
        SYS_FUTEX => futex::futex(a[0], a[1], a[2], a[3], a[4], a[5]),
        SYS_FLOCK => fs::flock(a[0], a[1]),
        SYS_FSYNC | SYS_SYNCFS => fs::fsync(a[0], false),
        SYS_FDATASYNC => fs::fsync(a[0], true),
        // The data was already handed to the Windows cache on each write.
        SYS_SYNC => 0,
        SYS_SYNC_FILE_RANGE => fs::sync_file_range(a[0], a[3]),
        SYS_TRUNCATE => fs::truncate(a[0], a[1]),
        SYS_CHDIR => fs::chdir(a[0]),
        SYS_CHROOT => fs::chroot(a[0]),
        SYS_FCHDIR => fs::fchdir(a[0]),
        SYS_RENAME => fs::renameat2(AT_FDCWD, a[0], AT_FDCWD, a[1], 0),
        SYS_RENAMEAT => fs::renameat2(a[0], a[1], a[2], a[3], 0),
        SYS_RENAMEAT2 => fs::renameat2(a[0], a[1], a[2], a[3], a[4]),
        SYS_MKDIR => fs::mkdirat(AT_FDCWD, a[0], a[1]),
        SYS_MKDIRAT => fs::mkdirat(a[0], a[1], a[2]),
        SYS_RMDIR => fs::rmdir(a[0]),
        SYS_CREAT => fs::creat(a[0], a[1]),
        SYS_LINK => fs::linkat(AT_FDCWD, a[0], AT_FDCWD, a[1], 0),
        SYS_LINKAT => fs::linkat(a[0], a[1], a[2], a[3], a[4]),
        SYS_SYMLINK => fs::symlinkat(a[0], AT_FDCWD, a[1]),
        SYS_SYMLINKAT => fs::symlinkat(a[0], a[1], a[2]),
        SYS_MKNOD => fs::mknodat(AT_FDCWD, a[0], a[1]),
        SYS_MKNODAT => fs::mknodat(a[0], a[1], a[2]),
        SYS_CHMOD => fs::chmod_at(AT_FDCWD, a[0], a[1]),
        SYS_FCHMOD => fs::fchmod(a[0], a[1]),
        SYS_FCHMODAT => fs::chmod_at(a[0], a[1], a[2]),
        SYS_FCHMODAT2 => fs::fchmodat2(a[0], a[1], a[2], a[3]),
        SYS_CHOWN => fs::chown_at(AT_FDCWD, a[0], a[1], a[2], 0),
        SYS_LCHOWN => fs::chown_at(AT_FDCWD, a[0], a[1], a[2], AT_SYMLINK_NOFOLLOW),
        SYS_FCHOWN => fs::fchown(a[0], a[1], a[2]),
        SYS_FCHOWNAT => fs::chown_at(a[0], a[1], a[2], a[3], a[4]),
        SYS_UTIME => fs::utime(a[0], a[1]),
        SYS_UTIMES => fs::futimesat(AT_FDCWD, a[0], a[1]),
        SYS_FUTIMESAT => fs::futimesat(a[0], a[1], a[2]),
        SYS_UTIMENSAT => fs::utimensat(a[0], a[1], a[2], a[3]),
        SYS_UMASK => fs::umask(a[0]),
        SYS_FACCESSAT => fs::faccessat(a[0], a[1], a[2], 0),
        SYS_FACCESSAT2 => fs::faccessat(a[0], a[1], a[2], a[3]),
        SYS_STATFS => info::statfs(a[0], a[1]),
        SYS_FSTATFS => info::fstatfs(a[0], a[1]),
        SYS_SYSINFO => info::sysinfo(a[0]),
        SYS_SYSLOG => info::syslog(a[0]),
        SYS_SCHED_YIELD => {
            std::thread::yield_now();
            0
        }
        SYS_SCHED_GETAFFINITY => sched::sched_getaffinity(a[0], a[1], a[2]),
        SYS_SCHED_SETAFFINITY => sched::sched_setaffinity(a[0], a[1], a[2]),
        SYS_GETCPU => info::getcpu(a[0], a[1]),
        SYS_MBIND | SYS_SET_MEMPOLICY => info::set_memory_policy(),
        SYS_GET_MEMPOLICY => info::get_memory_policy(a[0], a[1], a[2]),
        SYS_SCHED_SETPARAM => sched::sched_setscheduler(a[0], None, a[1]),
        SYS_SCHED_GETPARAM => sched::sched_getparam(a[0], a[1]),
        SYS_SCHED_SETSCHEDULER => sched::sched_setscheduler(a[0], Some(a[1]), a[2]),
        SYS_SCHED_GETSCHEDULER => sched::sched_getscheduler(a[0]),
        SYS_SCHED_GET_PRIORITY_MAX | SYS_SCHED_GET_PRIORITY_MIN => {
            sched::sched_priority_limit(a[0], nr == SYS_SCHED_GET_PRIORITY_MAX)
        }
        148 => sched::sched_rr_get_interval(a[0], a[1]),
        SYS_GETPRIORITY => sched::getpriority(a[0], a[1]),
        SYS_SETPRIORITY => sched::setpriority(a[0], a[1], a[2]),
        SYS_RESTART => signals::restart(run),
        SYS_NANOSLEEP => info::nanosleep(a[0], a[1]),
        SYS_CLOCK_NANOSLEEP => info::clock_nanosleep(a[0], a[1], a[2], a[3]),
        SYS_CAPGET => crate::caps::capget(a[0], a[1]),
        SYS_CAPSET => crate::caps::capset(a[0], a[1]),
        SYS_GETGROUPS => crate::cred::getgroups(a[0], a[1]),
        SYS_SETGROUPS => crate::cred::setgroups(a[0], a[1]),
        SYS_SETUID | SYS_SETGID | SYS_SETREUID | SYS_SETREGID | SYS_SETRESUID | SYS_SETRESGID => {
            crate::cred::define(nr, [a[0], a[1], a[2]])
        }
        SYS_SETFSUID | SYS_SETFSGID => crate::cred::define_fs(nr == SYS_SETFSGID, a[0] as u32),
        SYS_GETRESUID => crate::cred::read_res(false, [a[0], a[1], a[2]]),
        SYS_GETRESGID => crate::cred::read_res(true, [a[0], a[1], a[2]]),
        SYS_SETPGID => tree::define_group(a[0] as u32, a[1] as u32),
        SYS_SETSID => tree::new_session(),
        SYS_GETPGRP => info::group(0),
        SYS_GETPGID => info::group(a[0]),
        SYS_GETSID => info::session(a[0]),
        188..=199 => fs::xattr(nr, a[0]),
        SYS_COPY_FILE_RANGE => fs::copy_file_range(a),
        SYS_GETRUSAGE => info::getrusage(a[0], a[1]),
        SYS_TIMES => info::times(a[0]),
        SYS_PIPE => fs::pipe2(a[0], 0),
        SYS_PIPE2 => fs::pipe2(a[0], a[1]),
        SYS_CLONE | SYS_FORK | SYS_VFORK if sched::may_not_fork() => -errno::EAGAIN,
        SYS_CLONE => process::clone(a[0], a[1], a[2], a[3], a[4]),
        SYS_FORK | SYS_VFORK => process::clone(0, 0, 0, 0, 0),
        // As Docker's default seccomp profile since Docker 25 (moby/moby#46762): the programs that
        // know io_uring go on without it.
        SYS_IO_URING_SETUP..=SYS_IO_URING_REGISTER => -errno::EPERM,
        // glibc falls back to clone.
        SYS_CLONE3 => -errno::ENOSYS,
        SYS_EXECVE => exec::execve(AT_FDCWD, a[0], a[1], a[2], 0),
        SYS_EXECVEAT => exec::execve(a[0], a[1], a[2], a[3], a[4]),
        SYS_WAIT4 => process::wait4(a[0], a[1], a[2], a[3]),
        SYS_WAITID => misc::waitid(a[0], a[1], a[2], a[3], a[4]),
        SYS_EXIT => threads::exit(a[0]),
        SYS_EXIT_GROUP => process::exit(a[0]),
        _ => {
            // Linux says nothing of a call it does not have; the program gets the errno.
            if crate::trace::enabled() {
                eprintln!("[loader] syscall {nr} not implemented, args={:x?}", &a[..3]);
            }
            -errno::ENOSYS
        }
    }
}
