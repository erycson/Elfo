//! I/O syscalls: write and writev.

use super::errno::{EFAULT, EIO, EPIPE};
use crate::files;
use crate::mem;
use std::ptr;
use windows_sys::Win32::Foundation::{self, GetLastError};
use windows_sys::Win32::Storage::FileSystem::WriteFile;
use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};

/// Per-call limit on WriteFile (avoids asking for more than a u32 and blocking too much).
const MAX_CHUNK: usize = 1 << 20;

pub fn write(fd: u64, buf: u64, count: u64) -> i64 {
    if count == 0 {
        return 0;
    }
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: buf/count come from the guest, which must pass a readable range (no check yet).
    write_bytes(fd, unsafe { mem::slice(buf, count as usize) })
}

/// Writes bytes already on the host to any descriptor (write and sendfile).
pub fn write_bytes(fd: u64, data: &[u8]) -> i64 {
    match files::console_of(fd) {
        Some(1) => write_handle(STD_OUTPUT_HANDLE, data),
        Some(2) => write_handle(STD_ERROR_HANDLE, data),
        _ => files::write(fd, data),
    }
}

fn write_handle(id: u32, data: &[u8]) -> i64 {
    // SAFETY: GetStdHandle has no preconditions; an invalid handle only makes WriteFile fail.
    let h = unsafe { GetStdHandle(id) };
    let mut off = 0usize;
    while off < data.len() {
        let chunk = &data[off..(off + MAX_CHUNK).min(data.len())];
        let mut written = 0u32;
        // SAFETY: chunk is a valid slice, `written` is a valid out-pointer and there is no overlapped I/O.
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
            // SAFETY: no preconditions.
            let without_reader = ok == 0
                && matches!(
                    unsafe { GetLastError() },
                    Foundation::ERROR_BROKEN_PIPE | Foundation::ERROR_NO_DATA
                );
            let error = if without_reader { -EPIPE } else { -EIO };
            return if off == 0 { error } else { off as i64 };
        }
        off += written as usize;
    }
    off as i64
}

/// writev(fd, iov, iovcnt): iov is an array of { base: u64, len: u64 }.
pub fn writev(fd: u64, iov: u64, cnt: u64) -> i64 {
    if let Some(s) = files::socket(fd) {
        return super::network::writev(&s, iov, cnt);
    }
    if let Some(v) = super::fs::joined(iov, cnt) {
        return write_bytes(fd, &super::network::join(&v));
    }
    if let Some(r) = super::fs::claimed(fd, iov, cnt, true) {
        return r;
    }
    let mut total = 0i64;
    for i in 0..cnt {
        // SAFETY: the guest's iov array has iovcnt entries of 16 bytes.
        let (base, len) = unsafe { (mem::read(iov + i * 16, 8), mem::read(iov + i * 16 + 8, 8)) };
        let r = write(fd, base, len);
        if r < 0 {
            return if total == 0 { r } else { total };
        }
        total += r;
    }
    total
}
