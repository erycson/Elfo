//! Access to guest memory. The guest runs in the same process, so Linux
//! pointers are real pointers. Every read of a pointer coming from the guest
//! goes through here, so that the `unsafe` stays concentrated in one place.

use std::ptr;

/// Reads `size` bytes (1, 2, 4 or 8) little-endian at `addr`.
///
/// # Safety
/// `addr..addr+size` must be readable guest memory.
pub unsafe fn read(addr: u64, size: usize) -> u64 {
    // SAFETY: the caller guarantees the range is readable.
    unsafe {
        match size {
            1 => *(addr as *const u8) as u64,
            2 => ptr::read_unaligned(addr as *const u16) as u64,
            4 => ptr::read_unaligned(addr as *const u32) as u64,
            _ => ptr::read_unaligned(addr as *const u64),
        }
    }
}

/// Writes the `size` least significant bytes of `v` to `addr`.
///
/// # Safety
/// `addr..addr+size` must be writable guest memory.
pub unsafe fn write(addr: u64, size: usize, v: u64) {
    // SAFETY: the caller guarantees the range is writable.
    unsafe {
        match size {
            1 => *(addr as *mut u8) = v as u8,
            2 => ptr::write_unaligned(addr as *mut u16, v as u16),
            4 => ptr::write_unaligned(addr as *mut u32, v as u32),
            _ => ptr::write_unaligned(addr as *mut u64, v),
        }
    }
}

/// Slice of `len` guest bytes starting at `addr`.
///
/// # Safety
/// `addr..addr+len` must be readable memory that stays valid for the lifetime of `'a`.
pub unsafe fn slice<'a>(addr: u64, len: usize) -> &'a [u8] {
    // The Windows kernel does not go through the fault handler: the mapping must already be set up.
    crate::mm::touch(addr, len);
    // SAFETY: the caller guarantees the range is valid and readable.
    unsafe { std::slice::from_raw_parts(addr as *const u8, len) }
}

/// NUL-terminated string in the guest (up to `max` bytes), lossy UTF-8 if invalid.
///
/// # Safety
/// `addr` must point to readable memory up to the NUL or up to `max` bytes.
pub unsafe fn cstr(addr: u64, max: usize) -> String {
    // SAFETY: the caller guarantees that reading up to the NUL/limit is valid.
    let bytes = unsafe { slice(addr, max) };
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(max);
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// Mutable slice of `len` guest bytes (for read and getcwd).
///
/// # Safety
/// `addr..addr+len` must be writable guest memory, with no alias during use.
pub unsafe fn slice_mut<'a>(addr: u64, len: usize) -> &'a mut [u8] {
    // The Windows kernel does not go through the fault handler: the mapping must already be set up.
    crate::mm::touch(addr, len);
    // SAFETY: the caller guarantees validity, writability and exclusivity of the range.
    unsafe { std::slice::from_raw_parts_mut(addr as *mut u8, len) }
}
