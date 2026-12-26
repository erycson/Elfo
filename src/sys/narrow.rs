//! The arguments the kernel declares with 32 bits (`int`, `unsigned int`, `pid_t`, `mode_t`).
//! Only the lower half of their register is defined: a compiler that loads a descriptor out of a
//! larger structure leaves the neighbouring field in the upper one, and Linux does not look at it.

/// A bit for each of the six arguments of `nr` that has 32 bits, the first one in bit 0.
const fn mask(nr: u64) -> u8 {
    const A: u8 = 1;
    const B: u8 = 2;
    const C: u8 = 4;
    const D: u8 = 8;
    const E: u8 = 16;
    const F: u8 = 32;
    match nr {
        // read, write, close, fstat, pread64, pwrite64, readv, writev, dup, accept, getsockname
        // and getpeername.
        0 | 1 | 3 | 5 | 17 | 18 | 19 | 20 | 32 | 43 | 51 | 52 => A,
        // open, poll and lseek.
        2 | 7 => B | C,
        8 => A | C,
        // mmap: the descriptor.
        9 => E,
        // rt_sigaction, rt_sigprocmask, select, getitimer, alarm and setitimer.
        13 | 14 | 23 | 36 | 37 | 38 => A,
        // ioctl, dup2, sendfile, shutdown, listen, kill, fcntl and flock.
        16 | 33 | 40 | 48 | 50 | 62 | 72 | 73 => A | B,
        // access, mkdir, creat and chmod: the mode.
        21 | 83 | 85 | 90 => B,
        // madvise.
        28 => C,
        // shmget, shmat, connect, sendmsg, recvmsg, bind, wait4 and semop.
        29 | 30 | 42 | 46 | 47 | 49 | 61 | 65 => A | C,
        // shmctl, msgget and msgctl.
        31 | 68 | 71 => A | B,
        // socket, socketpair, getsockopt, semget and semctl.
        41 | 53 | 55 | 64 | 66 => A | B | C,
        // sendto and recvfrom.
        44 => A | D | F,
        45 => A | D,
        // setsockopt.
        54 => A | B | C | E,
        // exit, fsync, fdatasync, ftruncate, fchdir and umask.
        60 | 74 | 75 | 77 | 81 | 95 => A,
        // msgsnd and msgrcv.
        69 => A | D,
        70 => A | E,
        // fchmod; chown and lchown; fchown.
        91 => A | B,
        92 | 94 => B | C,
        93 => A | B | C,
        // getrlimit, getrusage, setuid, setgid, setgroups, getpgid, setfsuid, setfsgid, getsid.
        97 | 98 | 105 | 106 | 116 | 121..=124 => A,
        // sched_setattr and sched_getattr.
        314 => A | C,
        315 => A | C | D,
        // setpgid, setreuid, setregid; setresuid and setresgid; rt_sigqueueinfo.
        109 | 113 | 114 | 129 => A | B,
        117 | 119 => A | B | C,
        // mknod.
        133 => B | C,
        // personality.
        135 => A,
        // fstatfs; getpriority; setpriority.
        138 => A,
        140 => A | B,
        141 => A | B | C,
        // sched_setparam, sched_getparam, sched_getscheduler, sched_get_priority_max and _min.
        142 | 143 | 145 | 146 | 147 => A,
        // sched_setscheduler.
        144 => A | B,
        // mlockall, prctl, arch_prctl and setrlimit.
        151 | 157 | 158 | 160 => A,
        // fsetxattr, fgetxattr, flistxattr and fremovexattr.
        190 => A | E,
        193 | 196 | 199 => A,
        // tkill, sched_setaffinity and sched_getaffinity.
        200 | 203 | 204 => A | B,
        // futex: the operation and both values.
        202 => B | C | F,
        // io_setup, epoll_create, getdents64, semtimedop and fadvise64.
        206 | 213 => A,
        217 | 220 => A | C,
        221 => A | D,
        // The POSIX clocks and timers.
        222 | 224..=229 | 287 => A,
        223 | 230 | 283 | 286 => A | B,
        // exit_group.
        231 => A,
        // epoll_wait and epoll_pwait; epoll_ctl and tgkill.
        232 | 281 => A | C | D,
        233 | 234 => A | B | C,
        // mq_open, mq_timedsend, mq_timedreceive, mq_notify and mq_getsetattr.
        240 => B | C,
        242 => A | D,
        243..=245 => A,
        // waitid.
        247 => A | B | D,
        // inotify_add_watch and inotify_rm_watch.
        254 => A | C,
        255 => A | B,
        // openat; mkdirat, unlinkat, fchmodat, faccessat, renameat; mknodat; fchownat.
        257 | 259 => A | C | D,
        258 | 263 | 264 | 268 | 269 => A | C,
        260 => A | C | D | E,
        // futimesat; newfstatat, readlinkat and utimensat; linkat; symlinkat.
        261 => A,
        262 | 267 | 280 => A | D,
        265 => A | C | E,
        266 => B,
        // pselect6 and ppoll.
        270 => A,
        271 => B,
        // splice and sync_file_range.
        275 => A | C | F,
        277 => A | D,
        // signalfd, eventfd, epoll_create1, inotify_init1, syncfs and process_vm_*.
        282 | 284 | 291 | 294 | 306 | 310 | 311 => A,
        // fallocate, eventfd2 and prlimit64; accept4 and signalfd4; dup3; pipe2.
        285 | 290 | 302 => A | B,
        288 | 289 => A | D,
        292 => A | B | C,
        293 => B,
        // preadv, pwritev, and their second versions.
        295 | 296 => A,
        327 | 328 => A | F,
        // rt_tgsigqueueinfo; recvmmsg and sendmmsg.
        297 => A | B | C,
        299 | 307 => A | C | D,
        // renameat2, seccomp, getrandom, memfd_create and execveat.
        316 => A | C | E,
        317 => A | B,
        318 => C,
        319 => B,
        322 => A | E,
        // membarrier, mlock2, copy_file_range and statx.
        324 => A | B | C,
        325 => C,
        326 => A | C | F,
        332 => A | C | D,
        // pidfd_send_signal, pidfd_open, close_range, openat2, faccessat2 and fchmodat2.
        424 => A | B | D,
        434 => A | B,
        436 => A | B | C,
        437 => A,
        439 | 452 => A | C | D,
        // epoll_pwait2.
        441 => A | C,
        _ => 0,
    }
}

/// The arguments as the kernel receives them.
pub fn arguments(nr: u64, mut a: [u64; 6]) -> [u64; 6] {
    let mask = mask(nr);
    for (i, v) in a.iter_mut().enumerate() {
        if mask >> i & 1 == 1 {
            *v &= 0xffff_ffff;
        }
    }
    a
}

#[cfg(test)]
mod tests {
    use super::arguments;

    #[test]
    fn only_the_arguments_of_32_bits_lose_the_upper_half() {
        let all = [0x24_0000_0022; 6];
        // mmap: the descriptor, but not the length nor the offset.
        let of = arguments(9, all);
        assert_eq!(of[4], 0x22);
        assert_eq!([of[0], of[1], of[2], of[3], of[5]], [0x24_0000_0022; 5]);
        assert_eq!(arguments(0, all)[..2], [0x22, 0x24_0000_0022]);
        assert_eq!(arguments(39, all), all);
    }
}
