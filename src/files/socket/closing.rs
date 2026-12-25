//! The end of a socket. Windows resets a stream, and throws away what the peer has not read yet,
//! when the process that has it is terminated, or when it closes an AF_UNIX one with something
//! unread. On Linux what was sent always arrives, and the end after it.

use std::ffi::c_void;
use windows_sys::Win32::Foundation::{DUPLICATE_CLOSE_SOURCE, DuplicateHandle, HANDLE};
use windows_sys::Win32::Networking::WinSock as ws;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// The access every socket handle has (`GENERIC_READ | GENERIC_WRITE | SYNCHRONIZE | WRITE_DAC`).
/// Asking a handle what it is may wait for a read under way, so it is told by this.
const ACCESS: u32 = 0x0016_019F;
const PROCESS_HANDLE_INFORMATION: u32 = 51;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationProcess(
        process: HANDLE,
        class: u32,
        data: *mut c_void,
        size: u32,
        needed: *mut u32,
    ) -> i32;
    fn NtQueryObject(
        object: HANDLE,
        class: u32,
        data: *mut c_void,
        size: u32,
        needed: *mut u32,
    ) -> i32;
    fn NtSuspendProcess(process: HANDLE) -> i32;
}

/// `PROCESS_HANDLE_TABLE_ENTRY_INFO`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Entry {
    handle: usize,
    handles: usize,
    pointers: usize,
    access: u32,
    kind: u32,
    attributes: u32,
    reserved: u32,
}

/// No other handle, here or in another process, leads to the socket.
fn alone(s: ws::SOCKET) -> bool {
    // `PUBLIC_OBJECT_BASIC_INFORMATION`: attributes, access, handles, pointers and reserved words.
    let mut info = [0u32; 14];
    // SAFETY: a buffer of the size of the structure.
    let r = unsafe {
        NtQueryObject(
            s as HANDLE,
            0,
            info.as_mut_ptr().cast(),
            size_of_val(&info) as u32,
            std::ptr::null_mut(),
        )
    };
    r >= 0 && info[2] == 1
}

/// Before the last close of a connection over AF_UNIX: takes what nobody will read.
pub fn drain(s: ws::SOCKET) {
    let mut unread = 0;
    // SAFETY: output of the size asked.
    let r = unsafe { ws::ioctlsocket(s, ws::FIONREAD, &mut unread) };
    if r != 0 || unread == 0 || !alone(s) {
        return;
    }
    let mut rest = [0u8; 16384];
    // A peer that never stops writing is reset in the end.
    for _ in 0..4096 {
        // SAFETY: a buffer of the given size; the sockets never block.
        if unsafe { ws::recv(s, rest.as_mut_ptr(), rest.len() as i32, 0) } <= 0 {
            return;
        }
    }
}

fn over_unix(s: ws::SOCKET) -> bool {
    let mut name = [0u8; 128];
    let mut size = name.len() as i32;
    // SAFETY: a buffer of the given size.
    let r = unsafe { ws::getsockname(s, name.as_mut_ptr().cast(), &mut size) };
    r == 0 && u16::from_le_bytes([name[0], name[1]]) == ws::AF_UNIX
}

/// Stops a process that is about to be terminated and closes its sockets as an exit would. The
/// handle needs the rights to query, suspend and duplicate; without them nothing is done.
pub fn close_of(process: HANDLE) {
    super::start();
    // SAFETY: buffers of the given sizes; the process does not run again, so nothing of it uses the
    // handles taken from it.
    unsafe {
        if NtSuspendProcess(process) < 0 {
            return;
        }
        let mut entries = vec![Entry::default(); 1024];
        loop {
            let mut needed = 0;
            let r = NtQueryInformationProcess(
                process,
                PROCESS_HANDLE_INFORMATION,
                entries.as_mut_ptr().cast(),
                size_of_val(&entries[..]) as u32,
                &mut needed,
            );
            if r >= 0 {
                break;
            }
            if r != STATUS_INFO_LENGTH_MISMATCH || entries.len() > 1 << 20 {
                return;
            }
            let room = needed as usize / size_of::<Entry>() + 64;
            entries.resize(room.max(entries.len() * 2), Entry::default());
        }
        // The count and a reserved word come first.
        let count = entries[0].handle;
        let first = entries.as_ptr().cast::<u8>().add(16).cast::<Entry>();
        for i in 0..count.min(entries.len() - 1) {
            let entry = first.add(i).read_unaligned();
            if entry.access != ACCESS {
                continue;
            }
            let mut taken = std::ptr::null_mut();
            let ok = DuplicateHandle(
                process,
                entry.handle as HANDLE,
                GetCurrentProcess(),
                &mut taken,
                ACCESS,
                0,
                DUPLICATE_CLOSE_SOURCE,
            );
            if ok == 0 || taken.is_null() {
                continue;
            }
            let s = taken as ws::SOCKET;
            if over_unix(s) {
                drain(s);
            }
            if ws::closesocket(s) != 0 {
                super::NtClose(taken);
            }
        }
    }
}
