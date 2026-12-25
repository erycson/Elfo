//! Waiting on sockets through NTDLL: `IOCTL_AFD_POLL` (what `select` is built on) completes an
//! event when any of them has something, so it can be waited for together with the signal event
//! and the timer.
//!
//! Winsock waits on an event it keeps per thread, and a forked child starts with the very event of
//! its parent: see [`ThreadEvent`]. The waits here and in `files::socket::accepting` have events of
//! the loader; [`apart`] is for the calls left to Winsock.

use crate::signals;
use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
use windows_sys::Win32::System::Threading::{
    CreateEventW, EVENT_ALL_ACCESS, GetCurrentProcess, INFINITE, WaitForSingleObject,
};

#[repr(C)]
pub(crate) struct IoStatus {
    pub(crate) status: usize,
    pub(crate) information: usize,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    pub(crate) fn NtDeviceIoControlFile(
        file: HANDLE,
        event: HANDLE,
        apc: *const c_void,
        context: *const c_void,
        io: *mut IoStatus,
        code: u32,
        input: *const c_void,
        input_len: u32,
        output: *mut c_void,
        output_len: u32,
    ) -> i32;
    fn NtCreateEvent(
        event: *mut HANDLE,
        access: u32,
        attributes: *const c_void,
        kind: i32,
        set: u8,
    ) -> i32;
    fn NtQueryEvent(
        event: HANDLE,
        class: u32,
        info: *mut c_void,
        len: u32,
        written: *mut u32,
    ) -> i32;
    fn NtCancelIoFileEx(file: HANDLE, request: *const IoStatus, io: *mut IoStatus) -> i32;
}

const IOCTL_AFD_POLL: u32 = 0x0001_2024;
pub const RECEIVE: u32 = 0x1;
pub const SEND: u32 = 0x4;
pub const DISCONNECT: u32 = 0x8;
pub const ABORT: u32 = 0x10;
pub const ACCEPT: u32 = 0x80;
pub const CONNECT_FAIL: u32 = 0x100;
/// The socket was closed here.
pub const LOCAL_CLOSE: u32 = 0x20;

/// Most sockets in one request; the others are seen by the timer.
const MOST: usize = 1024;

/// One socket and the AFD events that should end the wait.
pub struct Watch {
    pub socket: usize,
    pub events: u32,
}

thread_local! {
    static EVENT: Cell<usize> = const { Cell::new(0) };
}

/// In a forked child: the event belongs to the parent's handle table, and the number kept here
/// may name something else by now. `winsock` is what [`before_fork`] found.
pub fn in_child(winsock: Option<ThreadEvent>) {
    EVENT.set(0);
    if let Some(e) = winsock {
        // SAFETY: an anonymous event of the type of the one it replaces, in the block of this
        // thread, which the clone copied and only this thread uses.
        unsafe {
            let mut new: HANDLE = std::ptr::null_mut();
            if NtCreateEvent(&mut new, EVENT_ALL_ACCESS, std::ptr::null(), e.kind, 0) >= 0 {
                let old = std::mem::replace(&mut *(e.at as *mut HANDLE), new);
                // The inherited copy, only of this process.
                crate::veh::tolerate_invalid_handle(|| CloseHandle(old));
            }
        }
    }
}

/// Where Winsock keeps the event of this thread, and the type of that event.
///
/// Winsock waits on it for whatever does not end at once: a blocking `connect`, an `accept` whose
/// connection another process took. A clone inherits the handle, so parent and child would wait
/// on one event: the answer of one ends the wait of the other, whose own answer the kernel writes
/// later, over whatever is on the stack by then.
#[derive(Clone, Copy)]
pub struct ThreadEvent {
    at: u64,
    kind: i32,
}

/// This Windows keeps the event where [`find`] does not see it.
static HIDDEN: AtomicBool = AtomicBool::new(false);

/// The event Winsock has for the calling thread, which is about to fork. `None`: it has none yet,
/// or it cannot be found (then [`apart`] keeps away from it).
pub fn before_fork() -> Option<ThreadEvent> {
    static CHECKED: AtomicBool = AtomicBool::new(false);
    let found = find();
    // The place is not documented. Finding nothing is only right before the first wait of Winsock
    // in this thread, so once in each program that is told apart from having moved.
    if found.is_none() && winsock().is_some() && !CHECKED.swap(true, Ordering::Relaxed) {
        let found = std::thread::spawn(|| make_winsock_wait() && find().is_none());
        HIDDEN.store(found.join().unwrap_or(true), Ordering::Relaxed);
    }
    found
}

/// Has Winsock use the event of this thread. False if it could not be done.
fn make_winsock_wait() -> bool {
    let Ok(socket) = std::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0)) else {
        return false;
    };
    let brief = Duration::from_millis(1);
    socket.set_read_timeout(Some(brief)).is_ok() && socket.recv(&mut [0]).is_err()
}

/// Runs a Winsock call that waits. If the event of this thread may be the one of the process it
/// was forked from, and could not be replaced, the call goes to a thread that has none yet.
pub fn apart<T: Send>(call: impl FnOnce() -> T + Send) -> T {
    if !HIDDEN.load(Ordering::Relaxed) {
        return call();
    }
    std::thread::scope(|s| s.spawn(call).join()).unwrap_or_else(|e| std::panic::resume_unwind(e))
}

/// The module that has the event, once Winsock loaded it.
fn winsock() -> Option<u64> {
    let name: Vec<u16> = "mswsock.dll\0".encode_utf16().collect();
    // SAFETY: NUL-terminated name.
    let module = unsafe { GetModuleHandleW(name.as_ptr()) } as u64;
    (module != 0).then_some(module)
}

fn find() -> Option<ThreadEvent> {
    /// `TEB.TlsSlots`.
    const SLOTS: u64 = 0x1480;
    /// The handle is among the first fields of the block.
    const FIELDS: u64 = 8;
    /// Blocks are in a list whose head is in the module; one for each thread.
    const THREADS: usize = 1 << 16;

    let module = winsock()?;
    let teb: u64;
    // SAFETY: `TEB.Self`.
    unsafe {
        std::arch::asm!("mov {t}, qword ptr gs:[0x30]", t = out(reg) teb,
            options(nostack, readonly, preserves_flags));
    }
    (0..64)
        // SAFETY: the slots are part of the TEB.
        .map(|i| unsafe { *((teb + SLOTS + 8 * i) as *const u64) })
        .filter(|&block| block > 0xFFFF && block.is_multiple_of(8))
        .find(|&block| {
            std::iter::successors(Some(block), |&b| read(b).filter(|&n| n != block))
                .take(THREADS)
                .any(|b| in_image(b, module))
        })
        .and_then(|block| {
            (2..FIELDS).find_map(|i| {
                let at = block + 8 * i;
                let kind = event_kind(read(at)?)?;
                Some(ThreadEvent { at, kind })
            })
        })
}

/// The word at `address`, if there is memory there.
fn read(address: u64) -> Option<u64> {
    let mut word = 0u64;
    // SAFETY: the kernel checks the address.
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as *const c_void,
            (&raw mut word).cast(),
            8,
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(word)
}

/// Is `address` in the image of `module`?
fn in_image(address: u64, module: u64) -> bool {
    // SAFETY: plain data, filled in by the call.
    unsafe {
        let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        VirtualQuery(address as *const c_void, &mut info, size_of_val(&info)) != 0
            && info.AllocationBase as u64 == module
    }
}

/// The type (manual or automatic reset) of event `handle`; `None` if it is not one.
fn event_kind(handle: u64) -> Option<i32> {
    if handle == 0 || !handle.is_multiple_of(4) || handle > u64::from(u32::MAX) {
        return None;
    }
    // Type and state.
    let mut info = [0i32; 2];
    // SAFETY: the kernel checks the handle; the block has the size of `EVENT_BASIC_INFORMATION`.
    let status = unsafe {
        NtQueryEvent(
            handle as HANDLE,
            0,
            info.as_mut_ptr().cast(),
            size_of_val(&info) as u32,
            std::ptr::null_mut(),
        )
    };
    (status >= 0).then_some(info[0])
}

/// An `AFD_POLL` request. The block the kernel reads and writes is `AFD_POLL_INFO`: the
/// timeout, the number of handles, then two words for each (handle; events and status).
struct Request {
    block: Vec<u64>,
    io: IoStatus,
    pending: bool,
}

const HEAD: usize = 2;
const STATUS_PENDING: i32 = 0x103;

impl Request {
    /// `timeout` in 100 ns units, negative = relative.
    fn new(watches: &[Watch], timeout: i64) -> Self {
        let watches = &watches[..watches.len().min(MOST)];
        let mut block = Vec::with_capacity(HEAD + 2 * watches.len());
        block.extend([timeout as u64, watches.len() as u64]);
        for w in watches {
            block.extend([w.socket as u64, u64::from(w.events)]);
        }
        let io = IoStatus {
            status: STATUS_PENDING as usize,
            information: 0,
        };
        Self {
            block,
            io,
            pending: false,
        }
    }

    fn file(&self) -> HANDLE {
        self.block[HEAD] as usize as HANDLE
    }

    /// Issues the request, `event` being set when it ends. False if it was refused.
    ///
    /// # Safety
    /// `self` must not move or be dropped before [`Request::finish`].
    unsafe fn start(&mut self, event: HANDLE) -> bool {
        let size = size_of_val(&self.block[..]) as u32;
        let file = self.file();
        let buffer = self.block.as_mut_ptr().cast::<c_void>();
        // SAFETY: the block and the status outlive the request, as the caller guarantees.
        let status = unsafe {
            NtDeviceIoControlFile(
                file,
                event,
                std::ptr::null(),
                std::ptr::null(),
                &mut self.io,
                IOCTL_AFD_POLL,
                buffer,
                size,
                buffer,
                size,
            )
        };
        self.pending = status == STATUS_PENDING;
        status >= 0
    }

    /// Ends the request (cancelling it if still pending) and returns the sockets it reported,
    /// each with its events.
    fn finish(&mut self, event: HANDLE) -> impl Iterator<Item = (usize, u32)> + '_ {
        // The kernel writes the status last, after the block: once it is there, the request is over.
        // SAFETY: only read here; the kernel writes it whole.
        let status = unsafe { std::ptr::read_volatile(&self.io.status) };
        if self.pending && status as i32 == STATUS_PENDING {
            let mut cancel = IoStatus {
                status: 0,
                information: 0,
            };
            // SAFETY: cancels the request above (a finished one is left alone) and waits for it.
            unsafe {
                NtCancelIoFileEx(self.file(), &self.io, &mut cancel);
                WaitForSingleObject(event, INFINITE);
            }
        }
        // SAFETY: the kernel is done with both.
        let (status, count) = unsafe {
            (
                std::ptr::read_volatile(&self.io.status),
                std::ptr::read_volatile(&self.block[1]) as u32 as usize,
            )
        };
        let count = if status == 0 { count.min(MOST) } else { 0 };
        self.block[HEAD..]
            .as_chunks::<2>()
            .0
            .iter()
            .take(count)
            .map(|h| (h[0] as usize, h[1] as u32))
    }
}

/// A manual-reset event of this thread, for one request at a time.
pub fn event() -> HANDLE {
    EVENT.with(|e| {
        if e.get() == 0 {
            // SAFETY: anonymous manual-reset event, kept by the thread.
            e.set(unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) } as usize);
        }
        e.get() as HANDLE
    })
}

/// The watched sockets that have something right now, each with its events, in one system call
/// however many they are. `None` if that cannot be asked (then each one has to be looked at).
pub fn ready(watches: &[Watch]) -> Option<Vec<(usize, u32)>> {
    if watches.is_empty() || watches.len() > MOST {
        return None;
    }
    let event = event();
    let mut request = Request::new(watches, 0);
    // SAFETY: `request` stays here until `finish`.
    if !unsafe { request.start(event) } {
        return None;
    }
    if request.pending {
        // SAFETY: a zero timeout ends the request at once.
        unsafe { WaitForSingleObject(event, INFINITE) };
        request.pending = false;
    }
    Some(request.finish(event).collect())
}

/// The events of the watched sockets (all together), waiting up to `how_much` for one of them;
/// signals do not end this wait. `None` if the request was refused.
pub fn poll(watches: &[Watch], how_much: Duration) -> Option<u32> {
    let event = event();
    let mut request = Request::new(watches, -((how_much.as_nanos() / 100) as i64));
    // SAFETY: `request` stays here until `finish`.
    if !unsafe { request.start(event) } {
        return None;
    }
    if request.pending {
        // SAFETY: the kernel ends the request at its timeout.
        unsafe { WaitForSingleObject(event, INFINITE) };
        request.pending = false;
    }
    Some(request.finish(event).fold(0, |a, (_, e)| a | e))
}

/// Sleeps up to `how_much`, ending early on a signal, when one of `bells` rings or when a
/// watched socket has something. True in the last case.
pub fn wait(watches: &[Watch], bells: &[HANDLE], how_much: Duration) -> bool {
    // Another thread may close a watched socket or pipe at any moment, as Linux allows.
    crate::veh::tolerate_invalid_handle(|| watch(watches, bells, how_much))
}

fn watch(watches: &[Watch], bells: &[HANDLE], how_much: Duration) -> bool {
    if watches.is_empty() {
        signals::sleep_or(how_much, bells);
        return false;
    }
    let event = event();
    let mut request = Request::new(watches, i64::MAX);
    // SAFETY: `request` stays here until `finish`.
    if !unsafe { request.start(event) } {
        signals::sleep_or(how_much, bells);
        return false;
    }
    let mut others = [event; 1 + crate::bell::BELLS];
    let n = bells.len().min(crate::bell::BELLS);
    others[1..1 + n].copy_from_slice(&bells[..n]);
    signals::sleep_or(how_much, &others[..1 + n]);
    request.finish(event).next().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_event_of_winsock_is_where_it_is_looked_for() {
        let found = std::thread::spawn(|| make_winsock_wait() && find().is_some());
        assert!(found.join().unwrap());
        before_fork();
        assert!(!HIDDEN.load(Ordering::Relaxed));

        // Were it not, a call kept apart would have another one.
        make_winsock_wait();
        let here = find().map(|e| e.at);
        HIDDEN.store(true, Ordering::Relaxed);
        let there = apart(|| (make_winsock_wait(), find().map(|e| e.at)).1);
        HIDDEN.store(false, Ordering::Relaxed);
        assert!(there.is_some() && there != here);
    }
}
