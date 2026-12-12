//! Tabela de syscalls Linux (x86-64) traduzidas para o Windows.
//! Argumentos: rdi, rsi, rdx, r10, r8, r9. Retorno em rax (negativo = -errno).

use crate::{arvore, exec, futex, mm, processo, sinais, threads};

use crate::files::ops::AT_FDCWD;

mod diversos;
mod espera;
mod fs;
mod info;
mod io;
mod proc;
pub use proc::relogio;
mod rede;

use crate::trace;
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};
use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT;

pub mod errno {
    /// Interno: a syscall foi interrompida e recomeça se o handler pedir SA_RESTART.
    pub const ERESTART: i64 = 512;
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
    pub const ECONNREFUSED: i64 = 111;
    pub const EADDRINUSE: i64 = 98;
    pub const EAFNOSUPPORT: i64 = 97;
    pub const ESOCKTNOSUPPORT: i64 = 94;
    pub const EPROTONOSUPPORT: i64 = 93;
    pub const ENOPROTOOPT: i64 = 92;
    pub const EMSGSIZE: i64 = 90;
    pub const ENOTSOCK: i64 = 88;
}

const SYS_MMAP: u64 = 9;
const SYS_PREAD64: u64 = 17;
const SYS_MADVISE: u64 = 28;
const SYS_FALLOCATE: u64 = 285;
const SYS_PWRITE64: u64 = 18;
const SYS_MSYNC: u64 = 26;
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
const SYS_WRITE: u64 = 1;
const SYS_OPEN: u64 = 2;
const SYS_CLOSE: u64 = 3;
const SYS_FSTAT: u64 = 5;
const SYS_LSEEK: u64 = 8;
const SYS_FCNTL: u64 = 72;
const SYS_GETCWD: u64 = 79;
const SYS_OPENAT: u64 = 257;
const SYS_NEWFSTATAT: u64 = 262;
const SYS_IOCTL: u64 = 16;
const SYS_WRITEV: u64 = 20;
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
const SYS_PRLIMIT64: u64 = 302;
const SYS_SET_TID_ADDRESS: u64 = 218;
const SYS_EXIT_GROUP: u64 = 231;
const SYS_FUTEX: u64 = 202;
const SYS_WAIT4: u64 = 61;
const SYS_GETRUSAGE: u64 = 98;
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
const SYS_SCHED_YIELD: u64 = 24;
const SYS_SCHED_GETAFFINITY: u64 = 204;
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
const SYS_CLONE3: u64 = 435;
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
const SYS_MEMBARRIER: u64 = 324;
const SYS_PTRACE: u64 = 101;
const SYS_RSEQ: u64 = 334;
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

/// Preenche `dst` com bytes aleatórios do sistema (BCryptGenRandom).
pub fn aleatorio(dst: &mut [u8]) {
    // SAFETY: dst é uma fatia válida; com BCRYPT_USE_SYSTEM_PREFERRED_RNG o handle é nulo.
    let st = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            dst.as_mut_ptr(),
            dst.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    assert_eq!(st, 0, "BCryptGenRandom falhou");
}

/// clone com CLONE_THREAD precisa de todos os registradores, então só existe no caminho do int3.
pub fn clone_de_thread(c: &CONTEXT, retorno: u64) -> Option<i64> {
    const CLONE_THREAD: u64 = 0x0001_0000;
    (c.Rax == SYS_CLONE && c.Rdi & CLONE_THREAD != 0)
        .then(|| threads::cria(c, retorno, c.Rdi, c.Rsi, c.Rdx, c.R10, c.R8))
}

/// Executa a syscall descrita pelo contexto (rax = número) e devolve o valor para rax.
pub fn dispatch(c: &CONTEXT) -> i64 {
    chama(c.Rax, [c.Rdi, c.Rsi, c.Rdx, c.R10, c.R8, c.R9])
}

/// Entrada dos trampolins: os stubs chamam esta função com o número e os seis argumentos.
/// ABI Win64 (é chamada de código gerado), por isso `extern "win64"`.
pub extern "win64" fn fast(nr: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> i64 {
    let ret = chama(nr, [a0, a1, a2, a3, a4, a5]);
    if let Some(destino) = desvio(nr, ret) {
        threads::vai_para_o_host(destino);
    }
    ret
}

/// A syscall mais os efeitos que o kernel faz na volta.
fn chama(nr: u64, a: [u64; 6]) -> i64 {
    loop {
        let ret = {
            let _d = threads::entra();
            dispatch_nr(nr, a)
        };
        const MSG_NOSIGNAL: u64 = 0x4000;
        let gera_sigpipe = match nr {
            SYS_WRITE | SYS_WRITEV | SYS_PWRITE64 | SYS_SENDFILE => true,
            SYS_SENDTO | SYS_SENDMMSG => a[3] & MSG_NOSIGNAL == 0,
            SYS_SENDMSG => a[2] & MSG_NOSIGNAL == 0,
            _ => false,
        };
        if ret == -errno::EPIPE && gera_sigpipe {
            sinais::tkill(u64::from(threads::gettid()), u64::from(sinais::SIGPIPE));
        }
        if threads::termina_agora() {
            return ret;
        }
        let entregar = {
            let _d = threads::entra();
            sinais::entrega()
        };
        // Sem handler para rodar, a syscall interrompida só recomeça.
        if ret == -errno::ERESTART && !entregar {
            continue;
        }
        // A entrega precisa de todos os registradores: o int3 depois da syscall a faz.
        if entregar {
            sinais::interrompida(nr);
            sinais::entrega::marca(true);
        }
        return ret;
    }
}

/// A syscall não volta ao programa: um execve que deu certo, ou o fim da thread.
pub fn desvio(nr: u64, ret: i64) -> Option<extern "win64" fn() -> !> {
    if threads::termina_agora() {
        Some(threads::fim)
    } else if matches!(nr, SYS_EXECVE | SYS_EXECVEAT) && ret == 0 {
        Some(exec::troca)
    } else {
        None
    }
}

fn dispatch_nr(nr: u64, a: [u64; 6]) -> i64 {
    let r = executa(nr, a);
    // Arquivo que encolhe leva junto as views dele (o que cresce é montado na falha de acesso).
    if matches!(
        nr,
        SYS_FALLOCATE | SYS_FTRUNCATE | SYS_TRUNCATE | SYS_OPEN | SYS_OPENAT | SYS_CREAT
    ) {
        crate::mm::acompanha();
    }
    r
}

fn executa(nr: u64, a: [u64; 6]) -> i64 {
    trace!("syscall {nr} args={:x?}", &a[..3]);
    match nr {
        SYS_WRITE => io::write(a[0], a[1], a[2]),
        SYS_READ => fs::read(a[0], a[1], a[2]),
        SYS_STAT => fs::newfstatat(AT_FDCWD, a[0], a[1], 0),
        SYS_LSTAT => fs::newfstatat(AT_FDCWD, a[0], a[1], AT_SYMLINK_NOFOLLOW),
        SYS_RT_SIGACTION => sinais::rt_sigaction(a[0], a[1], a[2]),
        SYS_RT_SIGPENDING => sinais::rt_sigpending(a[0]),
        SYS_RT_SIGSUSPEND => sinais::suspende(Some(a[0])),
        SYS_PAUSE => sinais::suspende(None),
        SYS_RT_SIGTIMEDWAIT => sinais::rt_sigtimedwait(a[0], a[1], a[2]),
        SYS_RT_SIGQUEUEINFO => sinais::sigqueue(a[0], None, a[1], a[2]),
        SYS_RT_TGSIGQUEUEINFO => sinais::sigqueue(a[0], Some(a[1]), a[2], a[3]),
        SYS_ALARM => sinais::relogios::alarm(a[0]),
        SYS_SETITIMER => sinais::relogios::setitimer(a[0], a[1], a[2]),
        SYS_GETITIMER => sinais::relogios::getitimer(a[0], a[1]),
        SYS_TIMER_CREATE => sinais::relogios::timer_create(a[0], a[1], a[2]),
        SYS_TIMER_SETTIME => sinais::relogios::timer_settime(a[0], a[1], a[2], a[3]),
        SYS_TIMER_GETTIME => sinais::relogios::timer_gettime(a[0], a[1]),
        SYS_TIMER_GETOVERRUN => sinais::relogios::timer_getoverrun(a[0]),
        SYS_TIMER_DELETE => sinais::relogios::timer_delete(a[0]),
        SYS_SOCKET => rede::socket(a[0], a[1], a[2]),
        SYS_SOCKETPAIR => rede::socketpair(a[0], a[1], a[2], a[3]),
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
        SYS_BIND => rede::bind(a[0], a[1], a[2]),
        SYS_CONNECT => rede::connect(a[0], a[1], a[2]),
        SYS_LISTEN => rede::listen(a[0], a[1]),
        SYS_ACCEPT => rede::accept(a[0], a[1], a[2], 0),
        SYS_ACCEPT4 => rede::accept(a[0], a[1], a[2], a[3]),
        SYS_SHUTDOWN => rede::shutdown(a[0], a[1]),
        SYS_GETSOCKNAME => rede::getsockname(a[0], a[1], a[2]),
        SYS_GETPEERNAME => rede::getpeername(a[0], a[1], a[2]),
        SYS_SENDTO => rede::sendto(a[0], a[1], a[2], a[3], a[4], a[5]),
        SYS_RECVFROM => rede::recvfrom(a[0], a[1], a[2], a[3], a[4], a[5]),
        SYS_SENDMSG => rede::sendmsg(a[0], a[1], a[2]),
        SYS_RECVMSG => rede::recvmsg(a[0], a[1], a[2]),
        SYS_SENDMMSG => rede::sendmmsg(a[0], a[1], a[2], a[3]),
        SYS_RECVMMSG => rede::recvmmsg(a[0], a[1], a[2], a[3]),
        SYS_SETSOCKOPT => rede::setsockopt(a[0], a[1], a[2], a[3], a[4]),
        SYS_GETSOCKOPT => rede::getsockopt(a[0], a[1], a[2], a[3], a[4]),
        SYS_POLL => espera::poll(a[0], a[1], a[2]),
        SYS_PPOLL => espera::ppoll(a[0], a[1], a[2], a[3]),
        SYS_SELECT => espera::select(a[0], a[1], a[2], a[3], a[4]),
        SYS_PSELECT6 => espera::pselect6(a[0], a[1], a[2], a[3], a[4], a[5]),
        // signalfd(fd, máscara, tamanho[, flags]).
        SYS_SIGNALFD => crate::files::signalfd(a[0], a[1], 0),
        SYS_SIGNALFD4 => crate::files::signalfd(a[0], a[1], a[3]),
        284 => diversos::eventfd(a[0], 0),
        240 => diversos::mq_open(a[0], a[1], a[3]),
        241 => diversos::mq_unlink(a[0]),
        242 => diversos::mq_timedsend(a[0], a[1], a[2], a[3], a[4]),
        243 => diversos::mq_timedreceive(a[0], a[1], a[2], a[3], a[4]),
        244 => diversos::mq_notify(a[0], a[1]),
        245 => diversos::mq_getsetattr(a[0], a[1], a[2]),
        253 => diversos::inotify_init(0),
        294 => diversos::inotify_init(a[0]),
        254 => diversos::inotify_add_watch(a[0], a[1], a[2]),
        255 => diversos::inotify_rm_watch(a[0], a[1]),
        290 => diversos::eventfd(a[0], a[1]),
        283 => diversos::timerfd_create(a[0], a[1]),
        286 => diversos::timerfd_settime(a[0], a[1], a[2], a[3]),
        287 => diversos::timerfd_gettime(a[0], a[1]),
        319 => diversos::memfd_create(a[0], a[1]),
        434 => diversos::pidfd_open(a[0], a[1]),
        424 => diversos::pidfd_send_signal(a[0], a[1]),
        436 => diversos::close_range(a[0], a[1], a[2]),
        437 => diversos::openat2(a[0], a[1], a[2], a[3]),
        332 => diversos::statx(a[0], a[1], a[2], a[4]),
        275 => diversos::splice(a),
        310 => diversos::process_vm(a, false),
        311 => diversos::process_vm(a, true),
        // mlock, munlock, mlockall, munlockall e mlock2: nada sai da memória por causa deles.
        149..=152 | 325 => 0,
        SYS_EPOLL_CREATE => crate::files::espera::cria(0),
        SYS_EPOLL_CREATE1 => crate::files::espera::cria(a[0]),
        SYS_EPOLL_CTL => espera::epoll_ctl(a[0], a[1], a[2], a[3]),
        SYS_EPOLL_WAIT => espera::epoll_wait(a[0], a[1], a[2], a[3], 0),
        SYS_EPOLL_PWAIT => espera::epoll_wait(a[0], a[1], a[2], a[3], a[4]),
        SYS_KILL => sinais::kill(a[0], a[1]),
        SYS_TKILL => sinais::tkill(a[0], a[1]),
        SYS_TGKILL => sinais::tkill(a[1], a[2]),
        SYS_RT_SIGPROCMASK => sinais::rt_sigprocmask(a[0], a[1], a[2]),
        SYS_GETDENTS64 => fs::getdents64(a[0], a[1], a[2]),
        SYS_GETTIMEOFDAY => proc::gettimeofday(a[0]),
        SYS_CLOCK_GETTIME => proc::clock_gettime(a[0], a[1]),
        SYS_CLOCK_GETRES => proc::clock_getres(a[0], a[1]),
        SYS_SENDFILE => fs::sendfile(a[0], a[1], a[2], a[3]),
        SYS_UNAME => proc::uname(a[0]),
        SYS_OPEN => fs::openat(AT_FDCWD, a[0], a[1], a[2]),
        SYS_OPENAT => fs::openat(a[0], a[1], a[2], a[3]),
        SYS_CLOSE => fs::close(a[0]),
        SYS_FSTAT => fs::fstat(a[0], a[1]),
        SYS_NEWFSTATAT => fs::newfstatat(a[0], a[1], a[2], a[3]),
        SYS_LSEEK => fs::lseek(a[0], a[1], a[2]),
        SYS_FCNTL => fs::fcntl(a[0], a[1], a[2]),
        SYS_DUP => fs::dup(a[0]),
        SYS_GETRANDOM => proc::getrandom(a[0], a[1]),
        SYS_GETTID => i64::from(threads::gettid()),
        SYS_READV => fs::readv(a[0], a[1], a[2]),
        SYS_MREMAP => mm::mremap(a[0], a[1], a[2], a[3], a[4]),
        SYS_DUP2 => fs::dup2(a[0], a[1]),
        SYS_DUP3 => fs::dup3(a[0], a[1], a[2]),
        SYS_GETCWD => fs::getcwd(a[0], a[1]),
        SYS_BRK => mm::brk(a[0]),
        SYS_MMAP => mm::mmap(a[0], a[1], a[2], a[3], a[4], a[5]),
        SYS_READLINK => fs::readlinkat(AT_FDCWD, a[0], a[1], a[2]),
        SYS_READLINKAT => fs::readlinkat(a[0], a[1], a[2], a[3]),
        SYS_MUNMAP => threads::munmap(a[0], a[1]),
        SYS_MSYNC => mm::msync(a[0], a[1]),
        SYS_MADVISE => mm::madvise(a[0], a[1], a[2]),
        SYS_FALLOCATE => crate::files::fallocate(a[0], a[1], a[2], a[3]),
        SYS_PREAD64 => fs::pread64(a[0], a[1], a[2], a[3]),
        SYS_PWRITE64 => fs::pwrite64(a[0], a[1], a[2], a[3]),
        SYS_FTRUNCATE => fs::ftruncate(a[0], a[1]),
        SYS_UNLINK => fs::unlinkat(AT_FDCWD, a[0], 0),
        SYS_UNLINKAT => fs::unlinkat(a[0], a[1], a[2]),
        SYS_MPROTECT => mm::mprotect(a[0], a[1], a[2]),
        SYS_WRITEV => io::writev(a[0], a[1], a[2]),
        SYS_IOCTL => fs::ioctl(a[0], a[1], a[2]),
        SYS_GETPID => proc::getpid(),
        SYS_GETPPID => proc::getppid(),
        SYS_GETUID => i64::from(crate::cred::ids()[0]),
        SYS_GETEUID => i64::from(crate::cred::ids()[1]),
        SYS_GETGID => i64::from(crate::cred::ids()[3]),
        SYS_GETEGID => i64::from(crate::cred::ids()[4]),
        SYS_ARCH_PRCTL => proc::arch_prctl(a[0], a[1]),
        SYS_PRCTL => proc::prctl(a[0], a[1]),
        SYS_GETRLIMIT => proc::getrlimit(a[0], a[1]),
        SYS_PRLIMIT64 => proc::prlimit64(a[1], a[2], a[3]),
        SYS_ACCESS => fs::faccessat(AT_FDCWD, a[0], a[1], 0),
        SYS_SET_TID_ADDRESS => threads::set_tid_address(a[0]),
        SYS_SET_ROBUST_LIST => threads::set_robust_list(a[0], a[1]),
        // O musl e a glibc têm caminho próprio quando estes não existem.
        SYS_MEMBARRIER | SYS_RSEQ => -errno::ENOSYS,
        // Como um contêiner Docker sem CAP_SYS_PTRACE: a chamada existe e é negada.
        SYS_PTRACE => -errno::EPERM,
        SYS_FUTEX => futex::futex(a[0], a[1], a[2], a[3], a[4], a[5]),
        SYS_FLOCK => fs::flock(a[0], a[1]),
        SYS_FSYNC | SYS_FDATASYNC | SYS_SYNCFS => fs::fsync(a[0]),
        // Os dados já foram entregues ao cache do Windows a cada escrita.
        SYS_SYNC => 0,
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
        SYS_FCHMODAT | SYS_FCHMODAT2 => fs::chmod_at(a[0], a[1], a[2]),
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
        SYS_SCHED_GETAFFINITY => info::sched_getaffinity(a[0], a[1], a[2]),
        SYS_GETPRIORITY => info::getpriority(a[0], a[1]),
        SYS_SETPRIORITY => info::setpriority(a[0], a[1], a[2]),
        SYS_NANOSLEEP => info::nanosleep(a[0], a[1]),
        SYS_CLOCK_NANOSLEEP => info::clock_nanosleep(a[0], a[1], a[2], a[3]),
        SYS_GETGROUPS => crate::cred::getgroups(a[0], a[1]),
        SYS_SETGROUPS => crate::cred::setgroups(a[0], a[1]),
        SYS_SETUID | SYS_SETGID | SYS_SETREUID | SYS_SETREGID | SYS_SETRESUID | SYS_SETRESGID => {
            crate::cred::define(nr, [a[0], a[1], a[2]])
        }
        SYS_GETRESUID => crate::cred::le_res(false, [a[0], a[1], a[2]]),
        SYS_GETRESGID => crate::cred::le_res(true, [a[0], a[1], a[2]]),
        SYS_SETPGID => arvore::define_grupo(a[0] as u32, a[1] as u32),
        SYS_SETSID => arvore::nova_sessao(),
        SYS_GETPGRP => info::grupo(0),
        SYS_GETPGID => info::grupo(a[0]),
        SYS_GETSID => info::sessao(a[0]),
        188..=199 => fs::xattr(nr, a[0]),
        SYS_COPY_FILE_RANGE => fs::copy_file_range(a),
        SYS_GETRUSAGE => info::getrusage(a[0], a[1]),
        SYS_PIPE => fs::pipe2(a[0], 0),
        SYS_PIPE2 => fs::pipe2(a[0], a[1]),
        SYS_CLONE => processo::clone(a[0], a[1], a[2], a[3], a[4]),
        SYS_FORK | SYS_VFORK => processo::clone(0, 0, 0, 0, 0),
        // A glibc cai para o clone.
        SYS_CLONE3 => -errno::ENOSYS,
        SYS_EXECVE => exec::execve(AT_FDCWD, a[0], a[1], a[2], 0),
        SYS_EXECVEAT => exec::execve(a[0], a[1], a[2], a[3], a[4]),
        SYS_WAIT4 => processo::wait4(a[0], a[1], a[2], a[3]),
        SYS_WAITID => diversos::waitid(a[0], a[1], a[2], a[3], a[4]),
        SYS_EXIT => threads::sair(a[0]),
        SYS_EXIT_GROUP => processo::sair(a[0]),
        _ => {
            eprintln!(
                "[loader] syscall {nr} nao implementada, args={:x?}",
                &a[..3]
            );
            -errno::ENOSYS
        }
    }
}
