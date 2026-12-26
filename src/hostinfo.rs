//! What Elfo runs on, for `LOADER_TRACE`: a fault that depends on the version of Windows, on the
//! account, on the processor or on the file system cannot be understood without it.

use std::ffi::c_void;
use std::fs::OpenOptions;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, NTSTATUS};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_QUERY, TokenElevation, TokenIsAppContainer,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::SystemInformation::{
    GlobalMemoryStatusEx, MEMORYSTATUSEX, OSVERSIONINFOW,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlGetVersion(version: *mut OSVERSIONINFOW) -> NTSTATUS;
    fn RtlGetEnabledExtendedFeatures(mask: u64) -> u64;
    fn NtQueryVolumeInformationFile(
        file: HANDLE,
        status: *mut IO_STATUS_BLOCK,
        info: *mut c_void,
        len: u32,
        class: u32,
    ) -> NTSTATUS;
}

const FILE_FS_ATTRIBUTE_INFORMATION: u32 = 5;
const BACKUP_SEMANTICS: u32 = 0x0200_0000;

/// The memory of the machine, in bytes.
pub fn physical_memory() -> u64 {
    // SAFETY: a structure of integers, whose size goes in it.
    unsafe {
        let mut memory: MEMORYSTATUSEX = std::mem::zeroed();
        memory.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        GlobalMemoryStatusEx(&mut memory);
        memory.ullTotalPhys
    }
}

/// Prints one line about Windows and one about the volume the files of the guest are on.
pub fn tell() {
    // SAFETY: structures of integers, whose size goes in them.
    let (version, memory) = unsafe {
        let mut version: OSVERSIONINFOW = std::mem::zeroed();
        version.dwOSVersionInfoSize = size_of::<OSVERSIONINFOW>() as u32;
        RtlGetVersion(&mut version);
        let mut memory: MEMORYSTATUSEX = std::mem::zeroed();
        memory.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        GlobalMemoryStatusEx(&mut memory);
        (version, memory)
    };
    crate::trace!(
        "Windows {}.{}.{}, elevated {}, sandboxed {}, processors {}, extended state 0x{:x}, \
         {} MiB of memory, {} of {} MiB left to commit",
        version.dwMajorVersion,
        version.dwMinorVersion,
        version.dwBuildNumber,
        token(TokenElevation),
        token(TokenIsAppContainer),
        std::thread::available_parallelism().map_or(0, |n| n.get()),
        // SAFETY: no preconditions.
        unsafe { RtlGetEnabledExtendedFeatures(u64::MAX) },
        memory.ullTotalPhys >> 20,
        memory.ullAvailPageFile >> 20,
        memory.ullTotalPageFile >> 20
    );
    let folder = std::env::var_os("ELFO_ROOT").map_or_else(crate::store::home, Into::into);
    volume(&folder);
}

/// An answer of one integer about the account of this process.
fn token(what: i32) -> u32 {
    // SAFETY: valid outputs of the lengths given; the handle is closed once.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return u32::MAX;
        }
        let (mut value, mut len) = (u32::MAX, 0);
        GetTokenInformation(token, what, (&raw mut value).cast(), 4, &mut len);
        CloseHandle(token);
        value
    }
}

fn volume(folder: &Path) {
    let opened = OpenOptions::new()
        .access_mode(0)
        .custom_flags(BACKUP_SEMANTICS)
        .open(folder);
    let f = match opened {
        Ok(f) => f,
        Err(e) => {
            crate::trace!("files in {}: {e}", folder.display());
            return;
        }
    };
    // The flags, the longest name, the length of the name of the file system, and that name.
    let mut info = [0u32; 64];
    // SAFETY: a valid handle and outputs of the lengths given.
    let st = unsafe {
        let mut status: IO_STATUS_BLOCK = std::mem::zeroed();
        NtQueryVolumeInformationFile(
            f.as_raw_handle() as HANDLE,
            &mut status,
            info.as_mut_ptr().cast(),
            size_of_val(&info) as u32,
            FILE_FS_ATTRIBUTE_INFORMATION,
        )
    };
    let name: Vec<u16> = (info[3..].iter())
        .flat_map(|&two| [two as u16, (two >> 16) as u16])
        .take(info[2] as usize / 2)
        .collect();
    crate::trace!(
        "files in {} ({} characters): {}, flags 0x{:x} (0x{st:08x}), by handle {:?}",
        folder.display(),
        folder.as_os_str().encode_wide().count(),
        String::from_utf16_lossy(&name),
        info[0],
        crate::hostfs::current_name(&f)
    );
}
