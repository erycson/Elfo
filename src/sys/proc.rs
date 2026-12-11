//! Syscalls de processo/thread e o mínimo de terminal exigido pelo musl.

use super::errno::{EINVAL, ENOTTY};
use crate::fsemu;
use crate::mem;
use windows_sys::Win32::System::Threading::{ExitProcess, GetCurrentThreadId};

const ARCH_SET_FS: u64 = 0x1002;
const ARCH_GET_FS: u64 = 0x1003;

/// ioctl: nenhum descritor é terminal nesta etapa.
pub fn ioctl() -> i64 {
    -ENOTTY
}

pub fn set_tid_address() -> i64 {
    // SAFETY: GetCurrentThreadId não tem pré-condições.
    i64::from(unsafe { GetCurrentThreadId() })
}

pub fn arch_prctl(code: u64, addr: u64) -> i64 {
    match code {
        ARCH_SET_FS => {
            fsemu::set_base(addr);
            0
        }
        ARCH_GET_FS => {
            // SAFETY: addr é um out-pointer do convidado para u64.
            unsafe { mem::write(addr, 8, fsemu::base()) };
            0
        }
        _ => -EINVAL,
    }
}

pub fn exit_process(code: u64) -> ! {
    // SAFETY: ExitProcess encerra o processo inteiro; não há estado a preservar.
    unsafe { ExitProcess(code as u32) }
}
