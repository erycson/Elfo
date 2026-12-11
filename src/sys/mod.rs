//! Tabela de syscalls Linux (x86-64) traduzidas para o Windows.
//! Argumentos: rdi, rsi, rdx, r10, r8, r9. Retorno em rax (negativo = -errno).

use crate::mm;

const AT_FDCWD: u64 = (-100i64) as u64;

mod fs;
mod io;
mod proc;

use crate::trace;
use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT;

pub mod errno {
    pub const EOPNOTSUPP: i64 = 95;
    pub const ENOENT: i64 = 2;
    pub const EEXIST: i64 = 17;
    pub const EISDIR: i64 = 21;
    pub const ENOTDIR: i64 = 20;
    pub const EIO: i64 = 5;
    pub const EACCES: i64 = 13;
    pub const EBADF: i64 = 9;
    pub const EFAULT: i64 = 14;
    pub const ENOMEM: i64 = 12;
    pub const EINVAL: i64 = 22;
    pub const EMFILE: i64 = 24;
    pub const ERANGE: i64 = 34;
    pub const ENOTTY: i64 = 25;
    pub const ENOSYS: i64 = 38;
    pub const EPERM: i64 = 1;
    pub const EAGAIN: i64 = 11;
    pub const ETIMEDOUT: i64 = 110;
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

/// Executa a syscall descrita pelo contexto (rax = número) e devolve o valor para rax.
pub fn dispatch(c: &CONTEXT) -> i64 {
    dispatch_nr(c.Rax, [c.Rdi, c.Rsi, c.Rdx, c.R10, c.R8, c.R9])
}

/// Entrada dos trampolins: os stubs chamam esta função com o número e os seis argumentos.
/// ABI Win64 (é chamada de código gerado), por isso `extern "win64"`.
pub extern "win64" fn fast(nr: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> i64 {
    dispatch_nr(nr, [a0, a1, a2, a3, a4, a5])
}

fn dispatch_nr(nr: u64, a: [u64; 6]) -> i64 {
    trace!("syscall {nr} args={:x?}", &a[..3]);
    match nr {
        SYS_WRITE => io::write(a[0], a[1], a[2]),
        SYS_READ => fs::read(a[0], a[1], a[2]),
        SYS_STAT => fs::newfstatat(AT_FDCWD, a[0], a[1], 0),
        SYS_LSTAT => fs::newfstatat(AT_FDCWD, a[0], a[1], AT_SYMLINK_NOFOLLOW),
        SYS_RT_SIGACTION => proc::rt_sigaction(a[2]),
        SYS_RT_SIGPROCMASK => proc::rt_sigprocmask(a[2]),
        SYS_GETDENTS64 => fs::getdents64(a[0], a[1], a[2]),
        SYS_GETTIMEOFDAY => proc::gettimeofday(a[0]),
        SYS_CLOCK_GETTIME => proc::clock_gettime(a[1]),
        SYS_SENDFILE => fs::sendfile(a[0], a[1], a[2], a[3]),
        SYS_UNAME => proc::uname(a[0]),
        SYS_OPEN => fs::openat(AT_FDCWD, a[0], a[1]),
        SYS_OPENAT => fs::openat(a[0], a[1], a[2]),
        SYS_CLOSE => fs::close(a[0]),
        SYS_FSTAT => fs::fstat(a[0], a[1]),
        SYS_NEWFSTATAT => fs::newfstatat(a[0], a[1], a[2], a[3]),
        SYS_LSEEK => fs::lseek(a[0], a[1], a[2]),
        SYS_FCNTL => fs::fcntl(a[0], a[1], a[2]),
        SYS_DUP => fs::dup(a[0]),
        SYS_GETRANDOM => proc::getrandom(a[0], a[1]),
        SYS_GETTID => proc::gettid(),
        SYS_READV => fs::readv(a[0], a[1], a[2]),
        SYS_MREMAP => mm::mremap(a[0], a[1], a[2]),
        SYS_DUP2 => fs::dup2(a[0], a[1]),
        SYS_DUP3 => fs::dup2(a[0], a[1]),
        SYS_GETCWD => fs::getcwd(a[0], a[1]),
        SYS_BRK => mm::brk(a[0]),
        SYS_MMAP => mm::mmap(a[0], a[1], a[2], a[3], a[4], a[5]),
        SYS_READLINK => fs::readlink(a[0], a[1], a[2]),
        SYS_READLINKAT => fs::readlink(a[1], a[2], a[3]),
        SYS_MUNMAP => mm::munmap(a[0], a[1]),
        SYS_MSYNC => mm::msync(a[0], a[1]),
        SYS_MADVISE => mm::madvise(a[0], a[1], a[2]),
        SYS_FALLOCATE => crate::files::fallocate(a[0], a[1], a[2], a[3]),
        SYS_PREAD64 => fs::pread64(a[0], a[1], a[2], a[3]),
        SYS_PWRITE64 => fs::pwrite64(a[0], a[1], a[2], a[3]),
        SYS_FTRUNCATE => fs::ftruncate(a[0], a[1]),
        SYS_UNLINK => fs::unlink(a[0]),
        SYS_UNLINKAT => fs::unlinkat(a[0], a[1], a[2]),
        SYS_MPROTECT => mm::mprotect(a[0], a[1], a[2]),
        SYS_WRITEV => io::writev(a[0], a[1], a[2]),
        SYS_IOCTL => proc::ioctl(),
        SYS_GETPID => proc::getpid(),
        SYS_GETPPID => proc::getppid(),
        SYS_GETUID | SYS_GETGID | SYS_GETEUID | SYS_GETEGID => proc::zero_id(),
        SYS_ARCH_PRCTL => proc::arch_prctl(a[0], a[1]),
        SYS_PRCTL => proc::prctl(a[0]),
        SYS_GETRLIMIT => proc::getrlimit(a[0], a[1]),
        SYS_PRLIMIT64 => proc::prlimit64(a[1], a[2], a[3]),
        SYS_ACCESS => fs::access(a[0], a[1]),
        SYS_SET_TID_ADDRESS => proc::set_tid_address(),
        SYS_FUTEX => proc::futex(a[0], a[1], a[2], a[3]),
        SYS_EXIT | SYS_EXIT_GROUP => proc::exit_process(a[0]),
        _ => {
            eprintln!(
                "[loader] syscall {nr} nao implementada, args={:x?}",
                &a[..3]
            );
            -errno::ENOSYS
        }
    }
}
