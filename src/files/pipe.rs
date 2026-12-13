//! Anonymous NT pipes. End-of-file and EPIPE come from Windows itself, which counts the
//! handles open across all processes created by fork.

use super::disk::NtQueryInformationFile;
use super::meta::{S_IFCHR, S_IFIFO};
use super::wait::{POLLERR, POLLHUP, POLLIN, POLLOUT};
use super::{Fd, O_CLOEXEC, O_NONBLOCK, S_IFREG, Stat, install, io_errno, with};
use crate::sys::errno::ERESTART;
use crate::sys::errno::{EAGAIN, EINVAL, EPIPE};
use crate::{signals, threads};
use std::fs::File;
use std::io::{Read, Write};
use std::mem::ManuallyDrop;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_OPERATION_ABORTED, HANDLE,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType, ReadFile,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, INPUT_RECORD, KEY_EVENT, PeekConsoleInputW, STD_HANDLE, STD_INPUT_HANDLE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Pipes::{
    CreatePipe, PIPE_NOWAIT, PeekNamedPipe, SetNamedPipeHandleState,
};

const READ: u32 = POLLIN | 0x40;
const WRITE: u32 = POLLOUT | 0x100;
const FILE_PIPE_LOCAL_INFORMATION: u32 = 24;
const PIPE_CONNECTED: u32 = 3;

/// Capacity of a pipe on Linux.
const CAPACITY: u32 = 64 << 10;

static NUMBER: AtomicU64 = AtomicU64::new(1);

/// Inode number of pipes and sockets.
pub fn new_ino() -> u64 {
    u64::from(std::process::id()) << 32 | NUMBER.fetch_add(1, Ordering::Relaxed)
}

/// Puts a host file in a free descriptor as the end of a pipe (the control thread hands the output of
/// a `docker exec` to the child this way). Returns the descriptor.
pub fn adopt(f: File, write: bool) -> i64 {
    let ino = new_ino();
    with(|t| {
        install(
            &mut t.fds,
            Fd::Pipe {
                f: Arc::new(f),
                write,
                without_wait: Arc::new(AtomicBool::new(false)),
                ino,
            },
        )
    })
}

/// An anonymous pipe `(read, write)` whose read end does not block: the loader does the waiting,
/// so it can be interrupted by a signal and does not leave a pending request on the object (which
/// would delay the other threads).
pub fn raw_pipe() -> Result<(File, File), i64> {
    let (mut r, mut w): (HANDLE, HANDLE) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: two valid output pointers; no security attributes.
    if unsafe { CreatePipe(&mut r, &mut w, std::ptr::null(), CAPACITY) } == 0 {
        return Err(io_errno(&std::io::Error::last_os_error()));
    }
    // SAFETY: freshly created handles, with a single owner.
    let (r, w) = unsafe {
        (
            File::from(OwnedHandle::from_raw_handle(r)),
            File::from(OwnedHandle::from_raw_handle(w)),
        )
    };
    // SAFETY: handle of the freshly created pipe.
    if unsafe {
        SetNamedPipeHandleState(
            r.as_raw_handle(),
            &PIPE_NOWAIT,
            std::ptr::null(),
            std::ptr::null(),
        )
    } == 0
    {
        return Err(io_errno(&std::io::Error::last_os_error()));
    }
    Ok((r, w))
}

/// pipe2: returns (read descriptor, write descriptor).
pub fn create_pipe(flags: u64) -> Result<(u64, u64), i64> {
    if flags & !(O_CLOEXEC | O_NONBLOCK) != 0 {
        return Err(-EINVAL);
    }
    let (r, w) = raw_pipe()?;
    // Pids differ between processes: the number is unique across the whole tree.
    let ino = new_ino();
    let end = |f, write| Fd::Pipe {
        f: Arc::new(f),
        write,
        without_wait: Arc::new(AtomicBool::new(flags & O_NONBLOCK != 0)),
        ino,
    };
    with(|t| {
        let a = install(&mut t.fds, end(r, false));
        if a < 0 {
            return Err(a);
        }
        let b = install(&mut t.fds, end(w, true));
        if b < 0 {
            t.fds[a as usize] = None;
            return Err(b);
        }
        for fd in [a, b] {
            if flags & O_CLOEXEC != 0 {
                t.cloexec.insert(fd as usize);
            } else {
                t.cloexec.remove(&(fd as usize));
            }
        }
        Ok((a as u64, b as u64))
    })
}

/// Bytes waiting in the pipe; `None` if there is no writer left (or it is not a pipe).
pub fn available(h: HANDLE) -> Option<u32> {
    let mut n = 0;
    // SAFETY: valid handle; only the available total is requested.
    let ok = unsafe {
        PeekNamedPipe(
            h,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &mut n,
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(n)
}

/// Direct ReadFile: Rust's `File::read` turns "empty pipe" (ERROR_NO_DATA) into end of file.
fn read_raw(f: &File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
    // SAFETY: buffer of `len` bytes; synchronous handle.
    let ok = unsafe {
        ReadFile(
            f.as_raw_handle(),
            buf.as_mut_ptr(),
            len,
            &mut n,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

pub fn read(f: &File, without_wait: bool, buf: &mut [u8]) -> i64 {
    let mut turns = 0u32;
    loop {
        match read_raw(f, buf) {
            Ok(n) => return n as i64,
            Err(e) if e.raw_os_error() == Some(ERROR_NO_DATA as i32) => {
                if without_wait {
                    return -EAGAIN;
                }
            }
            Err(e) if e.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) => return 0,
            Err(e) => return io_errno(&e),
        }
        if signals::delivery() || threads::dying() {
            return -ERESTART;
        }
        // The writer is usually a few microseconds away: yield before sleeping.
        turns = turns.saturating_add(1);
        if turns < 64 {
            threads::run_blocking(std::thread::yield_now);
        } else {
            let step = u64::from(turns - 63).min(100) * 10;
            signals::sleep(Duration::from_micros(step));
        }
    }
}

pub fn ready_read(h: HANDLE) -> u32 {
    match available(h) {
        Some(0) => 0,
        Some(_) => READ,
        None => POLLHUP,
    }
}

pub fn ready_write(h: HANDLE) -> u32 {
    // FILE_PIPE_LOCAL_INFORMATION: ten ULONGs.
    let mut info = [0u32; 10];
    // SAFETY: output structure, all zeroes is valid.
    let mut state: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: buffers of the size the class asks for; IO_STATUS_BLOCK of two pointers.
    let st = unsafe {
        NtQueryInformationFile(
            h,
            &mut state,
            info.as_mut_ptr().cast(),
            size_of_val(&info) as u32,
            FILE_PIPE_LOCAL_INFORMATION,
        )
    };
    if st < 0 || info[8] != PIPE_CONNECTED {
        return POLLERR | WRITE;
    }
    // Linux only says there is space when PIPE_BUF fits.
    if info[7] >= 4096 { WRITE } else { 0 }
}

pub fn ready_input() -> u32 {
    if crate::tty::on() && crate::tty::ready() {
        return READ;
    }
    // SAFETY: GetStdHandle has no preconditions.
    let h = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    // SAFETY: an invalid handle only makes the query fail.
    match unsafe { GetFileType(h) } {
        FILE_TYPE_PIPE => ready_read(h),
        FILE_TYPE_DISK => READ,
        _ => {
            let mut events = [INPUT_RECORD::default(); 64];
            let mut n = 0;
            // SAFETY: buffer with 64 records.
            if unsafe { PeekConsoleInputW(h, events.as_mut_ptr(), 64, &mut n) } == 0 {
                // Not a console (NUL): the read returns end of file immediately.
                return READ;
            }
            let key = events[..n as usize].iter().any(|e| {
                // SAFETY: KeyEvent is valid when EventType is KEY_EVENT.
                u32::from(e.EventType) == KEY_EVENT
                    && unsafe {
                        e.Event.KeyEvent.bKeyDown != 0 && e.Event.KeyEvent.uChar.UnicodeChar != 0
                    }
            });
            if key { READ } else { 0 }
        }
    }
}

/// Writes; with no reader returns -EPIPE (the caller handles SIGPIPE).
pub fn write(mut f: &File, data: &[u8]) -> i64 {
    let mut done = 0;
    loop {
        match threads::run_blocking(|| f.write(&data[done..])) {
            Ok(n) => {
                done += n;
                if done >= data.len() {
                    return done as i64;
                }
            }
            // A signal cancelled the write: as on Linux, what was already written counts.
            Err(e) if e.raw_os_error() == Some(ERROR_OPERATION_ABORTED as i32) => {
                if signals::delivery() || threads::dying() {
                    return if done > 0 { done as i64 } else { -ERESTART };
                }
            }
            Err(e)
                if matches!(
                    e.raw_os_error().map(|c| c as u32),
                    Some(ERROR_BROKEN_PIPE | ERROR_NO_DATA)
                ) =>
            {
                return -EPIPE;
            }
            Err(e) => return io_errno(&e),
        }
    }
}

/// fstat of a standard handle inherited from Windows: a pipe and a redirected file show up as
/// what they are; the rest (console, NUL) is a character device.
pub fn stat_default(id: STD_HANDLE, ino: u64) -> Stat {
    // SAFETY: no preconditions; an invalid handle only makes the query fail.
    let (h, kind) = unsafe {
        let h = GetStdHandle(id);
        (h, GetFileType(h))
    };
    match kind {
        FILE_TYPE_PIPE => Stat::simple(S_IFIFO | 0o600, 0, ino),
        FILE_TYPE_DISK => {
            // SAFETY: the handle belongs to the process; ManuallyDrop keeps it from being closed here.
            let f = ManuallyDrop::new(unsafe { File::from_raw_handle(h) });
            super::disk::stat_handle(&f).unwrap_or_else(|_| Stat::simple(S_IFREG | 0o644, 0, ino))
        }
        _ => Stat::simple(S_IFCHR | 0o620, 0, ino),
    }
}

/// read of the stdin inherited from Windows, directly on the handle: a loader buffer would be copied by
/// fork and the data would be read twice.
pub fn read_input(buf: &mut [u8]) -> i64 {
    if crate::tty::on() {
        return crate::tty::read(buf, read_host_input);
    }
    read_host_input(buf)
}

fn read_host_input(buf: &mut [u8]) -> i64 {
    // SAFETY: GetStdHandle has no preconditions.
    let h = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    if h.is_null() || h as isize == -1 {
        return 0;
    }
    // SAFETY: the handle belongs to the process; ManuallyDrop keeps it from being closed here.
    let f = ManuallyDrop::new(unsafe { File::from_raw_handle(h) });
    loop {
        match threads::run_blocking(|| (&*f).read(buf)) {
            Ok(n) => return n as i64,
            Err(e) if e.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) => return 0,
            Err(e) if e.raw_os_error() == Some(ERROR_OPERATION_ABORTED as i32) => {
                if signals::delivery() || threads::dying() {
                    return -ERESTART;
                }
            }
            Err(e) => return io_errno(&e),
        }
    }
}
