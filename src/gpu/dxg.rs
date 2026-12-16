//! `/dev/dxg`, the graphics card of a Windows host as WSL2 shows it to Linux.
//!
//! In WSL2 the `dxgkrnl` driver of Linux takes the D3DKMT calls of user space as ioctls and
//! sends them to the graphics kernel of Windows. Its structures are those of Windows, so here
//! each ioctl is one system call of the graphics kernel on the guest's own structure, which is
//! already in this process. With it, Microsoft's `libdxcore.so` and NVIDIA's Linux libraries, both installed on
//! the host, run unchanged in the container. They are read from the host when the container
//! starts and are never part of Elfo.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

const ENOENT: i64 = -2;
const EBADF: i64 = -9;
const ENOMEM: i64 = -12;
const EACCES: i64 = -13;
const EPERM: i64 = -1;
const EEXIST: i64 = -17;
const ENODEV: i64 = -19;
const EINVAL: i64 = -22;
const ENOTTY: i64 = -25;
const EPROTOTYPE: i64 = -91;
const EOPNOTSUPP: i64 = -95;
const EINPROGRESS: i64 = -115;
const EOVERFLOW: i64 = -75;

/// `D3DKMT_ENUMADAPTERS3` is a filter followed by a `D3DKMT_ENUMADAPTERS2`: there is no system
/// call of its own.
const ENUM_ADAPTERS3: u8 = 0x3e;

/// The ioctls of `dxgkrnl`: number and the system call behind the D3DKMT function of the same
/// name. `win32u.dll` is only the stubs of those calls; `gdi32.dll` over it keeps state that a
/// forked process has broken.
const CALLS: &[(u8, &str)] = &[
    (0x01, "NtGdiDdDDIOpenAdapterFromLuid\0"),
    (0x02, "NtGdiDdDDICreateDevice\0"),
    (0x04, "NtGdiDdDDICreateContextVirtual\0"),
    (0x05, "NtGdiDdDDIDestroyContext\0"),
    (0x06, "NtGdiDdDDICreateAllocation\0"),
    (0x07, "NtGdiDdDDICreatePagingQueue\0"),
    (0x08, "NtGdiDdDDIReserveGpuVirtualAddress\0"),
    (0x09, "NtGdiDdDDIQueryAdapterInfo\0"),
    (0x0a, "NtGdiDdDDIQueryVideoMemoryInfo\0"),
    (0x0b, "NtGdiDdDDIMakeResident\0"),
    (0x0c, "NtGdiDdDDIMapGpuVirtualAddress\0"),
    (0x0d, "NtGdiDdDDIEscape\0"),
    (0x0e, "NtGdiDdDDIGetDeviceState\0"),
    (0x0f, "NtGdiDdDDISubmitCommand\0"),
    (0x10, "NtGdiDdDDICreateSynchronizationObject\0"),
    (0x11, "NtGdiDdDDISignalSynchronizationObject\0"),
    (0x12, "NtGdiDdDDIWaitForSynchronizationObject\0"),
    (0x13, "NtGdiDdDDIDestroyAllocation2\0"),
    (0x14, "NtGdiDdDDIEnumAdapters2\0"),
    (0x15, "NtGdiDdDDICloseAdapter\0"),
    (0x16, "NtGdiDdDDIChangeVideoMemoryReservation\0"),
    (0x18, "NtGdiDdDDICreateHwQueue\0"),
    (0x19, "NtGdiDdDDIDestroyDevice\0"),
    (0x1b, "NtGdiDdDDIDestroyHwQueue\0"),
    (0x1c, "NtGdiDdDDIDestroyPagingQueue\0"),
    (0x1d, "NtGdiDdDDIDestroySynchronizationObject\0"),
    (0x1e, "NtGdiDdDDIEvict\0"),
    (0x1f, "NtGdiDdDDIFlushHeapTransitions\0"),
    (0x20, "NtGdiDdDDIFreeGpuVirtualAddress\0"),
    (0x21, "NtGdiDdDDIGetContextInProcessSchedulingPriority\0"),
    (0x22, "NtGdiDdDDIGetContextSchedulingPriority\0"),
    (0x24, "NtGdiDdDDIInvalidateCache\0"),
    (0x25, "NtGdiDdDDILock2\0"),
    (0x26, "NtGdiDdDDIMarkDeviceAsError\0"),
    (0x27, "NtGdiDdDDIOfferAllocations\0"),
    (0x2a, "NtGdiDdDDIQueryAllocationResidency\0"),
    (0x2c, "NtGdiDdDDIReclaimAllocations2\0"),
    (0x2e, "NtGdiDdDDISetAllocationPriority\0"),
    (0x2f, "NtGdiDdDDISetContextInProcessSchedulingPriority\0"),
    (0x30, "NtGdiDdDDISetContextSchedulingPriority\0"),
    (0x31, "NtGdiDdDDISignalSynchronizationObjectFromCpu\0"),
    (0x32, "NtGdiDdDDISignalSynchronizationObjectFromGpu\0"),
    (0x33, "NtGdiDdDDISignalSynchronizationObjectFromGpu2\0"),
    (0x34, "NtGdiDdDDISubmitCommandToHwQueue\0"),
    (0x35, "NtGdiDdDDISubmitSignalSyncObjectsToHwQueue\0"),
    (0x36, "NtGdiDdDDISubmitWaitForSyncObjectsToHwQueue\0"),
    (0x37, "NtGdiDdDDIUnlock2\0"),
    (0x38, "NtGdiDdDDIUpdateAllocationProperty\0"),
    (0x39, "NtGdiDdDDIUpdateGpuVirtualAddress\0"),
    (0x3a, "NtGdiDdDDIWaitForSynchronizationObjectFromCpu\0"),
    (0x3b, "NtGdiDdDDIWaitForSynchronizationObjectFromGpu\0"),
    (0x3c, "NtGdiDdDDIGetAllocationPriority\0"),
    (0x3d, "NtGdiDdDDIQueryClockCalibration\0"),
    (ENUM_ADAPTERS3, "NtGdiDdDDIEnumAdapters2\0"),
];

/// The function of `win32u.dll` for ioctl number `nr`; 0 if it has none here.
fn function(nr: u8) -> usize {
    static FUNCTIONS: OnceLock<[usize; 256]> = OnceLock::new();
    FUNCTIONS.get_or_init(|| {
        let mut functions = [0; 256];
        let name: Vec<u16> = "win32u.dll\0".encode_utf16().collect();
        // SAFETY: a NUL-terminated name, looked for only in System32.
        let win32u = unsafe {
            LoadLibraryExW(
                name.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        for &(nr, name) in CALLS {
            // SAFETY: a loaded module and a NUL-terminated name.
            functions[usize::from(nr)] =
                unsafe { GetProcAddress(win32u, name.as_ptr()) }.map_or(0, |f| f as usize);
        }
        functions
    })[usize::from(nr)]
}

/// Loads `win32u.dll` before the guest starts, so that a forked process already has it.
pub fn preload() {
    function(0);
}

/// Lets this process make system calls of the graphics kernel.
///
/// The first one of each thread makes the kernel call back into the process (to set up the thread
/// for `user32.dll`), through the table the process block points to. Where there is no
/// `user32.dll`, and in a forked process, where the one inherited has lost what it shared with
/// the kernel, a table of functions that only answer "done" takes its place: nothing here has
/// windows, so nothing else is ever called back.
fn callbacks() {
    /// More than the kernel has callbacks.
    const CALLBACKS: usize = 512;
    extern "system" fn done(_: u64, _: u32) -> i32 {
        0
    }
    static TABLE: OnceLock<[usize; CALLBACKS]> = OnceLock::new();
    let table = TABLE.get_or_init(|| [done as *const () as usize; CALLBACKS]);
    let peb: usize;
    // SAFETY: the thread block of x86-64 Windows keeps the address of the process block at 0x60.
    unsafe { std::arch::asm!("mov {}, gs:[0x60]", out(reg) peb, options(nostack, readonly)) };
    // SAFETY: `PEB.KernelCallbackTable` is at 0x58; the table lives as long as the process.
    unsafe {
        let current = (peb + 0x58) as *mut usize;
        if *current == 0 || super::stale() {
            *current = table.as_ptr() as usize;
        }
    }
}

/// Before the first call of each process.
fn ready() {
    static READY: AtomicU32 = AtomicU32::new(0);
    let pid = std::process::id();
    if READY.load(Ordering::Acquire) == pid {
        return;
    }
    callbacks();
    // Forked processes of this one know that it used the card.
    super::mark_loaded();
    READY.store(pid, Ordering::Release);
}

/// The result of the ioctl, as `dxgkrnl` turns an `NTSTATUS` into it: success codes, such as
/// `STATUS_PENDING`, are returned as they are.
fn result(status: i32) -> i64 {
    if status >= 0 {
        return i64::from(status);
    }
    match status as u32 {
        0xc000_0035 => EEXIST,
        0xc000_0017 => ENOMEM,
        0xc000_0033 | 0xc000_0034 => ENOENT,
        0xc000_0023 => EOVERFLOW,
        0xc000_02b6 => ENODEV,
        0xc000_0022 => EACCES,
        0xc000_00bb | 0xc000_0002 => EPERM,
        0xc000_001d => EOPNOTSUPP,
        0xc000_0008 => EBADF,
        0xc01e_0102 => EINPROGRESS,
        0xc000_0024 => EPROTOTYPE,
        _ => EINVAL,
    }
}

const ESCAPE: u8 = 0x0d;

/// Empties the NVIDIA driver's answer that lists the processes using the card. They are
/// processes of Windows, which a container does not see: under Docker on WSL2, and in a
/// container with its own PID namespace on Linux, `nvidia-smi` lists none of them.
fn hide_processes(arg: u64) {
    /// "ADVN" at the start of the private data of every escape of the driver.
    const NVIDIA: u32 = 0x4e56_4441;
    /// The command that lists the processes, and where its entries start.
    const PROCESSES: u32 = 0x0700_0208;
    const ENTRIES: usize = 0x38;
    // SAFETY: `D3DKMTEscape` just succeeded on this `D3DKMT_ESCAPE`, so it and the private data
    // it points to (at 16, with its size at 24) are readable and writable.
    unsafe {
        let data = *((arg + 16) as *const *mut u32);
        let size = *((arg + 24) as *const u32) as usize;
        if size > ENTRIES && *data == NVIDIA && *data.add(4) == PROCESSES {
            std::ptr::write_bytes(data.cast::<u8>().add(ENTRIES), 0, size - ENTRIES);
        }
    }
}

/// `ioctl` on `/dev/dxg`.
pub fn ioctl(request: u64, arg: u64) -> i64 {
    // `_IOWR('G', number, structure)`.
    if (request >> 8) & 0xff != 0x47 {
        return ENOTTY;
    }
    let nr = request as u8;
    let function = function(nr);
    if function == 0 {
        crate::trace!("dxg: ioctl {nr:#x} not implemented");
        return ENOTTY;
    }
    ready();
    // SAFETY: each of these functions takes one pointer to its structure, which the graphics
    // kernel probes before it reads or writes it.
    let status = unsafe {
        let f: unsafe extern "system" fn(u64) -> i32 = std::mem::transmute(function);
        f(if nr == ENUM_ADAPTERS3 { arg + 8 } else { arg })
    };
    if nr == ESCAPE && status >= 0 {
        hide_processes(arg);
    }
    crate::trace!("dxg: ioctl {nr:#x} -> {status:#x}");
    result(status)
}
