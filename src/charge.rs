//! What the guest tells the OOM killer, which runs outside it, about its memory.
//!
//! The killer reads which pages of a process have content from the Windows memory manager, but a
//! page of zeros that is trimmed goes back to looking never touched, and memory that is unmapped
//! or a process that exits leaves nothing to read. So, when memory plus swap is bounded, the
//! process records here what was written for it (the data of a `read`, which Linux charges) and
//! what it freed. The records stay until the killer reads them, and the process waits for that at
//! the points where a charge would be lost (a large `munmap`, `exit`, `execve`) or where a lot
//! was just written.
//!
//! Waiting wakes the killer and is woken by it, each through an event: the killer looks seldom
//! when nothing moves, and an exit must not wait for its next look.

use std::ffi::c_void;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION};
use windows_sys::Win32::System::Performance::QueryPerformanceCounter;
use windows_sys::Win32::System::Threading::CreateEventW;

/// The event that wakes the killer: a handle of the sandbox's parent, inherited by every process.
pub const VAR_WAKE: &str = "ELFO_OOM_WAKE";

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryVirtualMemory(
        process: HANDLE,
        address: *const c_void,
        class: u32,
        information: *mut c_void,
        length: usize,
        returned: *mut usize,
    ) -> i32;
    fn NtGetWriteWatch(
        process: HANDLE,
        flags: u32,
        base: *const c_void,
        size: usize,
        addresses: *mut usize,
        count: *mut usize,
        granularity: *mut u32,
    ) -> i32;
    fn NtSignalAndWaitForSingleObject(
        signal: HANDLE,
        wait: HANDLE,
        alertable: u8,
        timeout: *const i64,
    ) -> i32;
}

/// Events the killer has not read yet; a power of two.
pub const EVENTS: usize = 4096;
/// In `Event::len`: the range was freed.
pub const FREE: u64 = 1 << 63;
/// In `Event::addr` of an event with no length, which only asks to be heard: what follows gives
/// memory back, or ends the process.
pub const LOSES: u64 = 1;
pub const ENDS: u64 = 2;
/// Shifts the pid of the process that ends, when it is another one (`about_to_kill`).
pub const WHO: u32 = 8;
/// Frees from this size on are waited for, and written data every `LARGE_WRITE`.
const LARGE: u64 = 1 << 20;
const LARGE_WRITE: u64 = 8 << 20;

#[repr(C)]
pub struct Event {
    pub addr: AtomicU64,
    pub len: AtomicU64,
}

impl Event {
    const fn none() -> Event {
        Event {
            addr: AtomicU64::new(0),
            len: AtomicU64::new(0),
        }
    }
}

/// Views of files in memory the killer is told of. What does not fit is charged by its pages.
pub const VIEWS: usize = 4096;

/// A view of a file in memory the program shares.
#[repr(C)]
pub struct View {
    /// 0 = free.
    pub addr: AtomicU64,
    pub len: AtomicU64,
    /// Where the common memory has the file (`ram::Known`), 0 for one that is cache on Linux.
    pub file: AtomicU64,
    /// Where in the file the view begins.
    pub off: AtomicU64,
    /// The handle of its section in this process, and where in the section.
    pub section: AtomicU64,
    pub at: AtomicU64,
}

impl View {
    const fn none() -> View {
        View {
            addr: AtomicU64::new(0),
            len: AtomicU64::new(0),
            file: AtomicU64::new(0),
            off: AtomicU64::new(0),
            section: AtomicU64::new(0),
            at: AtomicU64::new(0),
        }
    }
}

/// Read, and `done` written, by the parent through the address the process gives it.
#[repr(C)]
pub struct Account {
    /// Not zero while memory plus swap is bounded. The killer writes it too (`update`).
    pub on: AtomicU64,
    /// Events recorded.
    pub seq: AtomicU64,
    /// Events the killer has accounted.
    pub done: AtomicU64,
    /// The process whose `ack` this is: a forked child starts with its parent's.
    pub owner: AtomicU64,
    /// Handle, in that process, of the event the killer sets when it has moved `done`.
    pub ack: AtomicU64,
    /// Times Windows refused memory to the process and it asked for the killer.
    pub refused: AtomicU64,
    /// Not zero in the first process of the container once its program has ended: what is left
    /// is the loader putting things away, which no limit of the program is to kill.
    pub leaving: AtomicU64,
    /// What was written to files in memory (`ram::written`) when this process last said so, and
    /// when that was (`now`): of all that said it, the last one counts.
    pub files: AtomicU64,
    pub files_at: AtomicU64,
    /// Bytes this process is about to add to them, while it waits to be heard.
    pub asks: AtomicU64,
    /// What this process may take before the container reaches its bound, as the killer last knew,
    /// and one more: 0 is not known.
    pub room: AtomicU64,
    pub events: [Event; EVENTS],
    /// Entries of `mapped` that were ever used.
    pub views: AtomicU64,
    pub mapped: [View; VIEWS],
}

pub static ACCOUNT: Account = Account {
    on: AtomicU64::new(0),
    seq: AtomicU64::new(0),
    done: AtomicU64::new(0),
    owner: AtomicU64::new(0),
    ack: AtomicU64::new(0),
    refused: AtomicU64::new(0),
    leaving: AtomicU64::new(0),
    files: AtomicU64::new(0),
    files_at: AtomicU64::new(0),
    asks: AtomicU64::new(0),
    room: AtomicU64::new(0),
    events: [const { Event::none() }; EVENTS],
    views: AtomicU64::new(0),
    mapped: [const { View::none() }; VIEWS],
};

/// One writer at a time. Not a `Mutex`: a forked child starts it again.
static BUSY: AtomicBool = AtomicBool::new(false);
/// `VAR_WAKE`, 0 without one: the killer is then only found at its next look.
static WAKE: AtomicUsize = AtomicUsize::new(0);
/// Bytes written since the killer was last waited for.
static PENDING: AtomicU64 = AtomicU64::new(0);

/// The last range written, which a loop reusing one buffer records only once.
static LAST: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Called when the process starts and in a forked child.
pub fn enable(on: bool) {
    ACCOUNT.on.store(u64::from(on), SeqCst);
    BUSY.store(false, SeqCst);
    PENDING.store(0, SeqCst);
    LAST[1].store(0, SeqCst);
    ACCOUNT.asks.store(0, SeqCst);
}

/// Makes the events to wait with, once in each process the killer is told about. True when the
/// killer must also be given the address of `ACCOUNT`: a forked child has it where its parent does.
pub fn publish() -> bool {
    let pid = u64::from(std::process::id());
    let before = ACCOUNT.owner.load(SeqCst);
    if before == pid {
        return false;
    }
    let wake = std::env::var(VAR_WAKE).ok().and_then(|v| v.parse().ok());
    WAKE.store(wake.unwrap_or(0), SeqCst);
    // SAFETY: an unnamed auto-reset event that lives as long as the process.
    let ack = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    ACCOUNT.ack.store(ack as u64, SeqCst);
    ACCOUNT.owner.store(pid, SeqCst);
    before == 0
}

/// The first process of the container is about to end.
pub fn leaving() {
    ACCOUNT.leaving.store(1, SeqCst);
}

/// The program has `[addr, addr + len)` mapped, to share, from `off` on of the file in memory at
/// `file` (0: it is cache on Linux, and no process is killed for its pages), which is what
/// `section` has from its second value on. Only called with the lock of the mappings held.
pub fn mapped(addr: u64, len: u64, file: u64, off: u64, section: (u64, u64)) {
    let used = ACCOUNT.views.load(SeqCst) as usize;
    let free = ACCOUNT.mapped[..used]
        .iter()
        .position(|v| v.addr.load(SeqCst) == 0)
        .unwrap_or(used);
    let Some(v) = ACCOUNT.mapped.get(free) else {
        return;
    };
    v.len.store(len, SeqCst);
    v.file.store(file, SeqCst);
    v.off.store(off, SeqCst);
    v.section.store(section.0, SeqCst);
    v.at.store(section.1, SeqCst);
    v.addr.store(addr, SeqCst);
    if free == used {
        ACCOUNT.views.store(used as u64 + 1, SeqCst);
    }
}

/// The view at `addr` is gone, if it was one of those. Before anything else is mapped there.
pub fn no_longer_mapped(addr: u64) {
    let used = ACCOUNT.views.load(SeqCst) as usize;
    for v in &ACCOUNT.mapped[..used] {
        if v.addr.load(SeqCst) == addr {
            v.addr.store(0, SeqCst);
        }
    }
}

pub fn on() -> bool {
    ACCOUNT.on.load(SeqCst) != 0
}

fn wait(seq: u64) {
    // The killer may be gone, or the process suspended by `--oom-kill-disable`.
    let until = Instant::now() + Duration::from_secs(2);
    let wake = WAKE.load(SeqCst) as HANDLE;
    let ack = ACCOUNT.ack.load(SeqCst) as HANDLE;
    while ACCOUNT.done.load(SeqCst) < seq && Instant::now() < until {
        // The timeout (10 ms) covers another thread taking the answer and an absent killer.
        let timeout = -100_000i64;
        // SAFETY: the inherited event and the one of this process; a bad handle fails the call.
        let status = if wake.is_null() || ack.is_null() {
            -1
        } else {
            unsafe { NtSignalAndWaitForSingleObject(wake, ack, 0, &timeout) }
        };
        if status < 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    if ACCOUNT.done.load(SeqCst) < seq {
        crate::trace!("the oom killer did not hear of {seq} in 2 s");
    }
}

/// Records one event and returns its number.
fn push(addr: u64, len: u64) -> u64 {
    while BUSY.swap(true, SeqCst) {
        std::thread::yield_now();
    }
    let seq = ACCOUNT.seq.load(SeqCst);
    if seq >= ACCOUNT.done.load(SeqCst) + EVENTS as u64 {
        wait(seq + 1 - EVENTS as u64);
    }
    let e = &ACCOUNT.events[seq as usize % EVENTS];
    e.addr.store(addr, SeqCst);
    e.len.store(len, SeqCst);
    ACCOUNT.seq.store(seq + 1, SeqCst);
    BUSY.store(false, SeqCst);
    seq + 1
}

/// Data was written to guest memory on the guest's behalf.
pub fn wrote(addr: u64, len: u64) {
    if !on() || len == 0 {
        return;
    }
    let (start, size) = (LAST[0].load(SeqCst), LAST[1].load(SeqCst));
    if addr >= start && addr + len <= start + size {
        return;
    }
    LAST[0].store(addr, SeqCst);
    LAST[1].store(len, SeqCst);
    push(addr, len);
    if PENDING.fetch_add(len, SeqCst) + len >= LARGE_WRITE {
        heard(0);
    }
}

/// Guest memory is about to be unmapped or given back.
pub fn freeing(addr: u64, len: u64) {
    if !on() || len == 0 {
        return;
    }
    LAST[1].store(0, SeqCst);
    // Only what the killer has not seen is lost: not a large reservation, nor a thread stack
    // that was hardly used. What was written to files and not said yet is part of the peak too.
    let enough = room().clamp(1, LARGE);
    if len >= LARGE && (crate::files::unsaid() >= enough || unseen(addr, len) >= enough) {
        crate::files::tell_files(true);
        heard(LOSES);
    }
    push(addr, len | FREE);
}

/// What this process may take before the container reaches its bound.
pub fn room() -> u64 {
    ACCOUNT.room.load(SeqCst).wrapping_sub(1)
}

/// Bytes of the committed `[addr, addr + len)` written since the killer last looked, up to
/// `LARGE`; all of them where Windows does not keep note (see `section::allocate_private`).
fn written(addr: u64, len: u64) -> u64 {
    const PAGE: u64 = 4096;
    let mut pages = [0usize; (LARGE / PAGE) as usize];
    let (mut count, mut granularity) = (pages.len(), 0u32);
    // SAFETY: the array of the length passed; a range that is not watched fails the call. Without
    // the flag that resets, the killer still finds the notes.
    let status = unsafe {
        NtGetWriteWatch(
            -1isize as HANDLE,
            0,
            addr as *const c_void,
            len as usize,
            pages.as_mut_ptr(),
            &mut count,
            &mut granularity,
        )
    };
    if status < 0 { len } else { count as u64 * PAGE }
}

/// Bytes of `[addr, addr + len)` the killer may not know of, counted up to `LARGE`.
fn unseen(addr: u64, len: u64) -> u64 {
    let (mut at, end, mut sum) = (addr, addr.saturating_add(len), 0);
    while at < end && sum < LARGE {
        // SAFETY: plain data filled by the call.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: valid output of the size passed.
        let status = unsafe {
            NtQueryVirtualMemory(
                -1isize as HANDLE,
                at as *const c_void,
                0, // MemoryBasicInformation
                (&raw mut m).cast(),
                size_of_val(&m),
                std::ptr::null_mut(),
            )
        };
        // What cannot be told apart is waited for.
        if status < 0 {
            return LARGE;
        }
        let next = m.BaseAddress as u64 + m.RegionSize as u64;
        if m.State == MEM_COMMIT {
            sum += written(at, next.min(end) - at);
        }
        at = next;
    }
    sum
}

/// Waits for everything up to now to be accounted: what follows loses all the memory.
pub fn sync() {
    crate::files::tell_files(true);
    heard(ENDS);
}

/// Process `pid` ends without a word: the killer looks at it first.
pub fn about_to_kill(pid: u32) {
    if on() {
        wait(push(u64::from(pid) << WHO | ENDS, 0));
    }
}

/// A clock that all processes share, never 0.
pub fn now() -> u64 {
    let mut v = 0;
    // SAFETY: valid output; the call does not fail.
    unsafe { QueryPerformanceCounter(&mut v) };
    v.max(1) as u64
}

/// Files in memory held `bytes` at `at`, and this process adds `more` once it was heard. Those
/// pages are in no working set while nobody maps them, so the killer only knows of them from here.
/// A writer has to wait (`heard`) now and then: it could otherwise fill the memory, and end or give
/// back what it has, before the killer had its turn.
pub fn files(bytes: u64, at: u64, more: u64, heard: bool) {
    ACCOUNT.files_at.store(0, SeqCst);
    ACCOUNT.files.store(bytes, SeqCst);
    ACCOUNT.files_at.store(at, SeqCst);
    if heard {
        ACCOUNT.asks.store(more, SeqCst);
        wait(push(0, 0));
        ACCOUNT.asks.store(0, SeqCst);
    } else {
        push(0, 0);
    }
}

fn heard(why: u64) {
    if on() {
        PENDING.store(0, SeqCst);
        wait(push(why, 0));
    }
}

/// Windows refused memory this process had mapped and now touches. Linux calls the OOM killer then,
/// and who asked goes on once there is room, unless it was the one killed. Asks for that until
/// `again` gets the memory. False: there was none in the time given, or nobody to ask. With
/// `--oom-kill-disable` it waits for as long as it takes, as on Linux.
pub fn starved(again: impl Fn() -> bool) -> bool {
    /// More than a kill takes, and the end of a wait that would have none.
    const PATIENCE: Duration = Duration::from_secs(5);
    let until = Instant::now() + PATIENCE;
    // A page file that grows gives room by itself.
    std::thread::sleep(Duration::from_millis(20));
    if again() {
        return true;
    }
    if !crate::limits::reach_oom_killer() {
        return false;
    }
    let waits = crate::limits::get("oom_kill_disable").is_some_and(|v| v == "true");
    let wake = WAKE.load(SeqCst) as HANDLE;
    let ack = ACCOUNT.ack.load(SeqCst) as HANDLE;
    while waits || Instant::now() < until {
        ACCOUNT.refused.fetch_add(1, SeqCst);
        // The answer comes after the kill; 200 ms if it is lost.
        let timeout = -2_000_000i64;
        // SAFETY: the inherited event and the one of this process; a bad handle fails the call.
        if unsafe { NtSignalAndWaitForSingleObject(wake, ack, 0, &timeout) } < 0 {
            return again();
        }
        if again() {
            return true;
        }
    }
    false
}
