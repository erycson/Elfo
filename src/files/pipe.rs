//! Anonymous NT pipes. End-of-file and EPIPE come from Windows itself, which counts the
//! handles open across all processes created by fork.

use super::disk::NtQueryInformationFile;
use super::meta::{S_IFCHR, S_IFIFO};
use super::wait::{POLLERR, POLLHUP, POLLIN, POLLOUT};
use super::{Fd, O_CLOEXEC, O_NONBLOCK, S_IFREG, Stat, install, io_errno, with};
use crate::sys::errno::ERESTART;
use crate::sys::errno::{EAGAIN, EINVAL, EPIPE};
use crate::{bell, signals, threads};
use std::fs::File;
use std::io::{Read, Write};
use std::mem::ManuallyDrop;
use std::ops::Deref;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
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
const FILE_PIPE_INFORMATION: u32 = 23;
const FILE_PIPE_LOCAL_INFORMATION: u32 = 24;
const PIPE_CONNECTED: u32 = 3;

/// Capacity of a pipe on Linux.
const CAPACITY: u32 = 64 << 10;
/// Largest write that is never split.
const PIPE_BUF: usize = 4096;

static NUMBER: AtomicU64 = AtomicU64::new(1);

/// The host file of one end, shared by its duplicates. Closing the last one rings the pipe's
/// bell, so that whoever waits on the other end sees the end of file at once.
pub struct PipeFile {
    file: Option<File>,
    ino: u64,
    /// Whether a write that does not fit returns at once, asked for at the first write.
    no_wait: OnceLock<bool>,
}

impl PipeFile {
    pub fn new(file: File, ino: u64) -> Arc<PipeFile> {
        Arc::new(PipeFile {
            file: Some(file),
            ino,
            no_wait: OnceLock::new(),
        })
    }

    /// `write` of the guest; see [`write`].
    pub fn write(&self, without_wait: bool, data: &[u8]) -> i64 {
        let no_wait = *self
            .no_wait
            .get_or_init(|| returns_at_once(self.as_raw_handle()));
        write(self, self.ino, without_wait, no_wait, data)
    }
}

impl Deref for PipeFile {
    type Target = File;

    fn deref(&self) -> &File {
        self.file.as_ref().expect("open until drop")
    }
}

impl Drop for PipeFile {
    fn drop(&mut self) {
        // Closed first: the one woken has to find it closed.
        drop(self.file.take());
        bell::ring(self.ino);
    }
}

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
                f: PipeFile::new(f, ino),
                write,
                without_wait: Arc::new(AtomicBool::new(false)),
                ino,
            },
        )
    })
}

/// An anonymous pipe `(read, write)` whose ends do not block: the loader does the waiting, so it can
/// be interrupted by a signal and does not leave a pending request on the object (which would delay
/// the other threads). A write that does not fit whole then writes nothing and says so.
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
    for end in [&r, &w] {
        // SAFETY: handle of the freshly created pipe.
        let ok = unsafe {
            SetNamedPipeHandleState(
                end.as_raw_handle(),
                &PIPE_NOWAIT,
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        if ok == 0 {
            return Err(io_errno(&std::io::Error::last_os_error()));
        }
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
        f: PipeFile::new(f, ino),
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

/// Puts the read end a device of the parent writes to (see [`crate::input`]) in a free
/// descriptor. Returns the descriptor.
pub fn device(handle: usize, ino: u64, flags: u64) -> i64 {
    // SAFETY: duplicated into this process by the parent for this descriptor alone.
    let f = File::from(unsafe { OwnedHandle::from_raw_handle(handle as _) });
    with(|t| {
        let end = Fd::Pipe {
            f: PipeFile::new(f, ino),
            write: false,
            without_wait: Arc::new(AtomicBool::new(flags & O_NONBLOCK != 0)),
            ino,
        };
        let fd = install(&mut t.fds, end);
        if fd >= 0 {
            if flags & O_CLOEXEC != 0 {
                t.cloexec.insert(fd as usize);
            } else {
                t.cloexec.remove(&(fd as usize));
            }
        }
        fd
    })
}

/// Bytes waiting in the pipe; `None` if there is no writer left (or it is not a pipe).
pub fn available(h: HANDLE) -> Option<u32> {
    // Asking for the state of the end costs a third of `PeekNamedPipe`, which an event loop
    // would otherwise pay several times per wait for each pipe it watches.
    if let Some(info) = local_information(h) {
        // Whether data reaches this end: it is the server of an inbound pipe (0), the client of an
        // outbound one (1), or of one that goes both ways (2, as `CreatePipe` makes them).
        let reads = matches!((info[1], info[9]), (0, 1) | (1, 0) | (2, _));
        if reads {
            let n = info[5];
            return (n > 0 || info[8] == PIPE_CONNECTED).then_some(n);
        }
    }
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

/// `ino` names the pipe's bell (0: nobody rings for this one).
pub fn read(f: &File, ino: u64, without_wait: bool, buf: &mut [u8]) -> i64 {
    let mut turns = 0u32;
    let mut listening: Option<bell::Listening> = None;
    loop {
        if let Some(l) = &listening {
            l.reset();
        }
        match read_raw(f, buf) {
            Ok(n) => {
                // A writer or a poll may be waiting for room.
                if ino != 0 {
                    bell::ring(ino);
                }
                return n as i64;
            }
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
        wait_turn(ino, &mut turns, &mut listening);
    }
}

/// One turn of the wait for the other end of the pipe whose bell is `ino`.
fn wait_turn(ino: u64, turns: &mut u32, listening: &mut Option<bell::Listening>) {
    // The other end is usually a few microseconds away: yield before sleeping.
    *turns = turns.saturating_add(1);
    if *turns < 64 {
        threads::run_blocking(std::thread::yield_now);
    } else if ino != 0 && listening.is_none() {
        *listening = Some(bell::listen(bell::of(ino)));
    } else {
        let step = u64::from(*turns - 63).min(100) * 10;
        let bells: Vec<_> = listening.iter().flat_map(|l| l.handles()).collect();
        signals::sleep_or(Duration::from_micros(step), &bells);
    }
}

pub fn ready_read(h: HANDLE) -> u32 {
    match available(h) {
        Some(0) => 0,
        Some(_) => READ,
        None => POLLHUP,
    }
}

/// Whether the end is in `PIPE_NOWAIT` mode, which goes with it to whoever inherits it.
fn returns_at_once(h: HANDLE) -> bool {
    // The mode of the reads, and that of the operations.
    query::<2>(h, FILE_PIPE_INFORMATION).is_some_and(|info| info[1] == PIPE_NOWAIT)
}

/// `FILE_PIPE_LOCAL_INFORMATION` of an end: ten ULONGs, of which [1] is the direction, [5] the
/// bytes to read, [6] the capacity for what is written, [7] the room to write, [8] the state and
/// [9] which end this is.
fn local_information(h: HANDLE) -> Option<[u32; 10]> {
    query(h, FILE_PIPE_LOCAL_INFORMATION)
}

fn query<const N: usize>(h: HANDLE, class: u32) -> Option<[u32; N]> {
    let mut info = [0u32; N];
    // SAFETY: output structure, all zeroes is valid.
    let mut state: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: buffers of the size the class asks for; IO_STATUS_BLOCK of two pointers.
    let st = unsafe {
        NtQueryInformationFile(
            h,
            &mut state,
            info.as_mut_ptr().cast(),
            size_of_val(&info) as u32,
            class,
        )
    };
    (st >= 0).then_some(info)
}

/// Bytes a write takes without waiting; None with the read end closed.
fn room(h: HANDLE) -> Option<usize> {
    let info = local_information(h)?;
    (info[8] == PIPE_CONNECTED).then(|| info[7] as usize)
}

pub fn ready_write(h: HANDLE) -> u32 {
    match room(h) {
        None => POLLERR | WRITE,
        // Linux only says there is space when PIPE_BUF fits.
        Some(n) if n >= PIPE_BUF => WRITE,
        Some(_) => 0,
    }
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

/// Writes; with no reader returns -EPIPE (the caller handles SIGPIPE). `ino` as in [`read`];
/// `no_wait` says that the end returns at once, as those of [`raw_pipe`].
pub fn write(f: &File, ino: u64, without_wait: bool, no_wait: bool, data: &[u8]) -> i64 {
    // Nearly every write fits, and Windows tells by itself when one does not: asking for the room
    // first costs as much as the write.
    if no_wait && !data.is_empty() && data.len() <= CAPACITY as usize {
        match write_now(f, data) {
            Ok(0) => {}
            r => return written(r, ino),
        }
    }
    if !without_wait {
        return written_all(write_all(f, ino, no_wait, data), ino);
    }
    // O_NONBLOCK: only what there is room for, so the host call does not wait. Up to `PIPE_BUF`
    // is all or nothing, as on Linux.
    let Some(room) = room(f.as_raw_handle()).filter(|_| !data.is_empty()) else {
        return written(write_now(f, data), ino);
    };
    if room == 0 || (data.len() <= PIPE_BUF && room < data.len()) {
        return -EAGAIN;
    }
    match write_now(f, &data[..data.len().min(room)]) {
        // Another writer was faster.
        Ok(0) => -EAGAIN,
        r => written(r, ino),
    }
}

/// The answer of a write, once whoever reads knows of it.
fn written(r: Result<usize, i64>, ino: u64) -> i64 {
    written_all(r.map_or_else(|e| e, |n| n as i64), ino)
}

fn written_all(n: i64, ino: u64) -> i64 {
    if ino != 0 && n > 0 {
        bell::ring(ino);
    }
    n
}

fn write_now(mut f: &File, data: &[u8]) -> Result<usize, i64> {
    f.write(data).map_err(|e| match e.raw_os_error() {
        Some(c) if matches!(c as u32, ERROR_BROKEN_PIPE | ERROR_NO_DATA) => -EPIPE,
        // By a signal, on an end that waits.
        Some(c) if c as u32 == ERROR_OPERATION_ABORTED => -ERESTART,
        _ => io_errno(&e),
    })
}

/// How much of `len` bytes to write now; None to wait for `enough` room. Windows takes a write bigger than
/// the room whole and, when it is cancelled, does not say how much of it was read. And
/// `CancelSynchronousIo` that finds the write as it begins may never return, nor cancel it.
fn part(h: HANDLE, len: usize, enough: usize) -> Option<usize> {
    let Some(info) = local_information(h) else {
        return Some(len);
    };
    let (capacity, room) = (info[6] as usize, info[7] as usize);
    // With the read end closed the write fails at once. One of the host with less capacity than
    // this may never have the room.
    if info[8] != PIPE_CONNECTED || capacity < PIPE_BUF {
        return Some(len);
    }
    (room >= len.min(enough)).then_some(len.min(room))
}

fn write_all(f: &File, ino: u64, no_wait: bool, data: &[u8]) -> i64 {
    let mut done = 0;
    let mut turns = 0u32;
    let mut listening: Option<bell::Listening> = None;
    loop {
        if let Some(l) = &listening {
            l.reset();
        }
        // A reader that is at work soon leaves room for a bigger piece.
        let enough = if (1..64).contains(&turns) {
            CAPACITY as usize / 2
        } else {
            PIPE_BUF
        };
        let part = part(f.as_raw_handle(), data.len() - done, enough);
        if let Some(size) = part {
            let piece = &data[done..done + size];
            let r = match no_wait {
                true => write_now(f, piece),
                false => threads::run_blocking(|| write_now(f, piece)),
            };
            match r {
                // Another writer took the room.
                Ok(0) if size > 0 => {}
                Err(e) if e == -ERESTART => {}
                Ok(n) => {
                    done += n;
                    if done >= data.len() {
                        return done as i64;
                    }
                    turns = 0;
                    continue;
                }
                Err(e) => return e,
            }
        }
        if signals::delivery() || threads::dying() {
            return if done > 0 { done as i64 } else { -ERESTART };
        }
        // Whoever reads learns of what is there before this waits for it.
        if turns == 0 && ino != 0 && done > 0 {
            bell::ring(ino);
        }
        wait_turn(ino, &mut turns, &mut listening);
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
    let mut turns = 0;
    loop {
        // SAFETY: as above.
        if unsafe { GetFileType(h) } == FILE_TYPE_PIPE && available(h) == Some(0) {
            if signals::delivery() || threads::dying() {
                return -ERESTART;
            }
            wait_turn(0, &mut turns, &mut None);
            continue;
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The mode of the end is found again by whoever gets the handle from another process.
    #[test]
    fn a_write_that_does_not_fit_is_not_split() {
        let (mut r, w) = raw_pipe().expect("pipe");
        let w = PipeFile::new(w, 0);
        assert!(returns_at_once(w.as_raw_handle()));
        let data = vec![7; 70_000];
        // Without a wait: what fits of a large one, all or nothing of a small one.
        assert_eq!(w.write(true, &data), 65_536);
        assert_eq!(w.write(true, &data[..1]), -EAGAIN);
        let mut buf = vec![0; 70_000];
        assert_eq!(r.read(&mut buf[..100]).expect("read"), 100);
        assert_eq!(w.write(true, &data[..101]), -EAGAIN);
        assert_eq!(w.write(true, &data[..100]), 100);
        // One that waits goes on as the other end reads, and loses nothing.
        let writer = std::thread::spawn(move || w.write(false, &data));
        let mut got = 0;
        while got < 65_536 + 70_000 {
            match read_raw(&r, &mut buf) {
                Ok(n) => got += n,
                Err(_) => std::thread::yield_now(),
            }
        }
        assert_eq!(writer.join().expect("writer"), 70_000);
        assert_eq!(got, 65_536 + 70_000);
    }

    #[test]
    fn what_a_pipe_has_to_read() {
        let (mut r, mut w) = raw_pipe().expect("pipe");
        let h = r.as_raw_handle();
        assert_eq!((available(h), ready_read(h)), (Some(0), 0));
        w.write_all(b"hello").expect("write");
        assert_eq!((available(h), ready_read(h)), (Some(5), READ));
        assert_eq!(available(w.as_raw_handle()).unwrap_or(0), 0);
        // What was written is still there after the writer leaves; only then the end.
        drop(w);
        assert_eq!((available(h), ready_read(h)), (Some(5), READ));
        let mut buf = [0; 8];
        assert_eq!(r.read(&mut buf).expect("read"), 5);
        assert_eq!((available(h), ready_read(h)), (None, POLLHUP));
    }
}
