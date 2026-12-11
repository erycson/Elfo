//! Syscalls de E/S: write e writev sobre stdout/stderr.

use super::errno::{EBADF, EFAULT, EIO};
use crate::files;
use crate::mem;
use std::ptr;
use windows_sys::Win32::Storage::FileSystem::WriteFile;
use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};

/// Limite por chamada a WriteFile (evita pedir mais que u32 e bloquear demais).
const MAX_CHUNK: usize = 1 << 20;

pub fn write(fd: u64, buf: u64, count: u64) -> i64 {
    if count == 0 {
        return 0;
    }
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: buf/count vêm do convidado, que deve passar um intervalo legível (sem checagem ainda).
    let data = unsafe { mem::slice(buf, count as usize) };
    match files::console_of(fd) {
        Some(1) => write_handle(STD_OUTPUT_HANDLE, data),
        Some(2) => write_handle(STD_ERROR_HANDLE, data),
        _ => files::write(fd, data),
    }
}

/// Escreve bytes já no host em stdout/stderr (usado por sendfile, sem passar por ponteiro do convidado).
pub fn write_bytes(fd: u64, data: &[u8]) -> i64 {
    match fd {
        1 => write_handle(STD_OUTPUT_HANDLE, data),
        2 => write_handle(STD_ERROR_HANDLE, data),
        _ => -EBADF,
    }
}

fn write_handle(id: u32, data: &[u8]) -> i64 {
    // SAFETY: GetStdHandle não tem pré-condições; handle inválido só faz WriteFile falhar.
    let h = unsafe { GetStdHandle(id) };
    let mut off = 0usize;
    while off < data.len() {
        let chunk = &data[off..(off + MAX_CHUNK).min(data.len())];
        let mut written = 0u32;
        // SAFETY: chunk é uma fatia válida, `written` é um out-pointer válido e não há I/O sobreposto.
        let ok = unsafe {
            WriteFile(
                h,
                chunk.as_ptr(),
                chunk.len() as u32,
                &mut written,
                ptr::null_mut(),
            )
        };
        if ok == 0 || written == 0 {
            return if off == 0 { -EIO } else { off as i64 };
        }
        off += written as usize;
    }
    off as i64
}

/// writev(fd, iov, iovcnt): iov é um array de { base: u64, len: u64 }.
pub fn writev(fd: u64, iov: u64, cnt: u64) -> i64 {
    let mut total = 0i64;
    for i in 0..cnt {
        // SAFETY: o array iov do convidado tem iovcnt entradas de 16 bytes.
        let (base, len) = unsafe { (mem::read(iov + i * 16, 8), mem::read(iov + i * 16 + 8, 8)) };
        let r = write(fd, base, len);
        if r < 0 {
            return if total == 0 { r } else { total };
        }
        total += r;
    }
    total
}
