//! Random bytes from the kernel's generator (`\Device\KsecDD`, what `ProcessPrng` seeds from).
//!
//! A user-mode generator such as `ProcessPrng` keeps its state in memory, which a `fork` copies:
//! parent and children would then draw the same bytes (ports, UUIDs, keys).

use crate::afd::{IoStatus, NtDeviceIoControlFile};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Win32::Foundation::{HANDLE, UNICODE_STRING};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtOpenFile(
        file: *mut HANDLE,
        access: u32,
        object: *const OBJECT_ATTRIBUTES,
        io: *mut IO_STATUS_BLOCK,
        share: u32,
        options: u32,
    ) -> i32;
}

// The system's user-mode generator, in a DLL every process already has; only for the case that
// the device cannot be opened.
#[link(name = "bcryptprimitives", kind = "raw-dylib")]
unsafe extern "system" {
    fn ProcessPrng(data: *mut u8, len: usize) -> i32;
}

const IOCTL_KSEC_RNG: u32 = 0x0039_0004;
const FILE_READ_DATA: u32 = 0x1;
const SYNCHRONIZE: u32 = 0x0010_0000;
const SHARE_READ_WRITE: u32 = 0x3;
const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x20;

/// The process id (high half) and the handle it opened (handles fit 32 bits): a forked child
/// has the parent's value in memory but not its handle.
static DEVICE: AtomicU64 = AtomicU64::new(0);

fn open() -> Option<HANDLE> {
    // SAFETY: no preconditions.
    let pid = u64::from(unsafe { GetCurrentProcessId() });
    let cached = DEVICE.load(Ordering::Acquire);
    if cached >> 32 == pid {
        return Some(cached as u32 as usize as HANDLE);
    }
    let mut path: Vec<u16> = r"\Device\KsecDD".encode_utf16().collect();
    let size = (path.len() * 2) as u16;
    let name = UNICODE_STRING {
        Length: size,
        MaximumLength: size,
        Buffer: path.as_mut_ptr(),
    };
    let object = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: null_mut(),
        ObjectName: &name,
        Attributes: 0,
        SecurityDescriptor: null(),
        SecurityQualityOfService: null(),
    };
    let mut handle: HANDLE = null_mut();
    // SAFETY: the structure is only integers and pointers.
    let mut io: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: every argument lives across the call.
    let status = unsafe {
        NtOpenFile(
            &mut handle,
            FILE_READ_DATA | SYNCHRONIZE,
            &object,
            &mut io,
            SHARE_READ_WRITE,
            FILE_SYNCHRONOUS_IO_NONALERT,
        )
    };
    if status < 0 {
        return None;
    }
    DEVICE.store(pid << 32 | handle as usize as u64, Ordering::Release);
    Some(handle)
}

/// Fills `dst` with random bytes; never fails.
pub fn random(dst: &mut [u8]) {
    let Some(device) = open() else {
        // SAFETY: dst is a valid slice.
        unsafe { ProcessPrng(dst.as_mut_ptr(), dst.len()) };
        return;
    };
    for part in dst.chunks_mut(1 << 20) {
        let mut io = IoStatus {
            status: 0,
            information: 0,
        };
        // SAFETY: a synchronous handle and an output buffer of the given size.
        let status = unsafe {
            NtDeviceIoControlFile(
                device,
                null_mut(),
                null(),
                null(),
                &mut io,
                IOCTL_KSEC_RNG,
                null(),
                0,
                part.as_mut_ptr().cast(),
                part.len() as u32,
            )
        };
        if status < 0 {
            // SAFETY: part is a valid slice.
            unsafe { ProcessPrng(part.as_mut_ptr(), part.len()) };
        }
    }
}
