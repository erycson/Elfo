//! Tabela de syscalls Linux (x86-64) traduzidas para o Windows.
//! Argumentos: rdi, rsi, rdx, r10, r8, r9. Retorno em rax (negativo = -errno).

mod io;
mod proc;

use crate::trace;
use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT;

pub mod errno {
    pub const EIO: i64 = 5;
    pub const EBADF: i64 = 9;
    pub const EFAULT: i64 = 14;
    pub const EINVAL: i64 = 22;
    pub const ENOTTY: i64 = 25;
    pub const ENOSYS: i64 = 38;
}

const SYS_WRITE: u64 = 1;
const SYS_IOCTL: u64 = 16;
const SYS_WRITEV: u64 = 20;
const SYS_EXIT: u64 = 60;
const SYS_ARCH_PRCTL: u64 = 158;
const SYS_SET_TID_ADDRESS: u64 = 218;
const SYS_EXIT_GROUP: u64 = 231;

/// Executa a syscall descrita pelo contexto (rax = número) e devolve o valor para rax.
pub fn dispatch(c: &CONTEXT) -> i64 {
    let nr = c.Rax;
    let a = [c.Rdi, c.Rsi, c.Rdx, c.R10, c.R8, c.R9];
    trace!("syscall {nr} args={:x?}", &a[..3]);
    match nr {
        SYS_WRITE => io::write(a[0], a[1], a[2]),
        SYS_WRITEV => io::writev(a[0], a[1], a[2]),
        SYS_IOCTL => proc::ioctl(),
        SYS_ARCH_PRCTL => proc::arch_prctl(a[0], a[1]),
        SYS_SET_TID_ADDRESS => proc::set_tid_address(),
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
