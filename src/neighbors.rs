//! The other Elfo processes that map disk files. NTFS will not truncate a file that has a view
//! mapped in any process, but Linux does: whoever is about to truncate asks the others to drop their
//! views, truncates, and they put them back.

use crate::section;
use crate::shape::{Name, fixed, shared};
use crate::trace;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Memory::PAGE_READWRITE;
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    ReleaseMutex, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};

const SLOTS: usize = 1024;
/// How long to wait for a neighbor to drop its views (a process stopped by SIGSTOP does not respond).
const DEADLINE_MS: u32 = 2000;

#[repr(C)]
struct Frame {
    /// Whoever is truncating right now (only that one writes, holding the turn).
    requester: AtomicU32,
    pids: [AtomicU32; SLOTS],
}
shared!(Frame { requester, pids });
// Every version since 0.2.0 has this format, and drops its views when another one truncates.
fixed!(Frame = 0xcef8_5de6_8dfc_3e2b);

struct Board {
    frame: *const Frame,
    /// One truncation at a time, across all processes.
    time: HANDLE,
}

// SAFETY: shared memory only through atomics; the handle is valid for the process.
unsafe impl Send for Board {}
unsafe impl Sync for Board {}

fn board() -> Option<&'static Board> {
    static BOARD: OnceLock<Option<Board>> = OnceLock::new();
    BOARD
        .get_or_init(|| {
            let name = Name::<Frame>::fixed("neighbors-1");
            let (section, time) = section::with_name(&name)?;
            let size = size_of::<Frame>() as u64;
            let view = section::map(&section, 0, size, PAGE_READWRITE, None).ok()?;
            // The name only exists while a handle is open: this one stays until the process ends.
            std::mem::forget(section);
            Some(Board {
                frame: view.base as *const Frame,
                time,
            })
        })
        .as_ref()
}

impl Board {
    fn frame(&self) -> &Frame {
        // SAFETY: view of the frame size, mapped for as long as the process lives.
        unsafe { &*self.frame }
    }
}

/// Event of `pid`, created by whoever gets there first.
struct Event(HANDLE);

// SAFETY: kernel object handle, usable from any thread.
unsafe impl Send for Event {}

impl Event {
    fn from(pid: u32, which: &str) -> Event {
        let name: Vec<u16> = format!("Local\\elfo-loose-{pid}-{which}")
            .encode_utf16()
            .chain([0])
            .collect();
        // SAFETY: NUL-terminated name; auto-reset, not signaled.
        Event(unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) })
    }

    fn send_signal(&self) {
        // SAFETY: own event.
        unsafe { SetEvent(self.0) };
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: opened in `from`.
        unsafe { CloseHandle(self.0) };
    }
}

fn open_process(pid: u32) -> Option<HANDLE> {
    // SAFETY: only used to wait for its end.
    let h = unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            pid,
        )
    };
    (!h.is_null()).then_some(h)
}

/// Waits for the event or for the process to end. `true` = the event.
fn wait(e: &Event, process: HANDLE, ms: u32) -> bool {
    let two = [e.0, process];
    // SAFETY: two open handles.
    unsafe { WaitForMultipleObjects(2, two.as_ptr(), 0, ms) == WAIT_OBJECT_0 }
}

fn alive(pid: u32) -> bool {
    open_process(pid).is_some_and(|h| {
        // SAFETY: handle opened above, closed here.
        unsafe {
            let alive = WaitForSingleObject(h, 0) != WAIT_OBJECT_0;
            CloseHandle(h);
            alive
        }
    })
}

static ANNOUNCED: AtomicU32 = AtomicU32::new(0);

/// This process is about to map a disk file: it joins the board and starts serving requests.
pub fn announce() {
    let self_pid = std::process::id();
    if ANNOUNCED.swap(self_pid, SeqCst) == self_pid {
        return;
    }
    let Some(m) = board() else { return };
    let pids = &m.frame().pids;
    let entered = pids.iter().any(|v| {
        let p = v.load(SeqCst);
        (p == 0 || p == self_pid || !alive(p))
            && v.compare_exchange(p, self_pid, SeqCst, SeqCst).is_ok()
    });
    // The events exist before the thread: a request already made is not lost.
    let (ask, loose, back) = (
        Event::from(self_pid, "ask"),
        Event::from(self_pid, "loose"),
        Event::from(self_pid, "back"),
    );
    if entered {
        let r = std::thread::Builder::new()
            .stack_size(128 << 10)
            .spawn(move || handle_request(m, &ask, &loose, &back));
        if r.is_err() {
            trace!("no thread to serve requests from other processes");
        }
    }
}

/// In the fork child the thread does not exist.
pub fn in_child() {
    if ANNOUNCED.load(SeqCst) != 0 {
        announce();
    }
}

fn handle_request(m: &Board, ask: &Event, loose: &Event, back: &Event) {
    loop {
        // SAFETY: own event.
        if unsafe { WaitForSingleObject(ask.0, INFINITE) } != WAIT_OBJECT_0 {
            return;
        }
        let Some(who) = open_process(m.frame().requester.load(SeqCst)) else {
            continue;
        };
        {
            let _p = crate::threads::port_host();
            crate::mm::lend(|| {
                loose.send_signal();
                wait(back, who, INFINITE);
            });
        }
        // Second time: the views are back, and truncation can happen again.
        loose.send_signal();
        // SAFETY: opened above.
        unsafe { CloseHandle(who) };
    }
}

/// The turn to truncate. Taken before the memory lock.
pub struct Time(Option<&'static Board>);

pub fn time() -> Time {
    let m = board();
    if let Some(m) = m {
        // SAFETY: board mutex; an abandoned one also becomes ours.
        unsafe { WaitForSingleObject(m.time, INFINITE) };
    }
    Time(m)
}

impl Drop for Time {
    fn drop(&mut self) {
        if let Some(m) = self.0 {
            // SAFETY: taken in `time`.
            unsafe { ReleaseMutex(m.time) };
        }
    }
}

/// Neighbors without their views; on drop, they put them back, and only then does the drop return.
pub struct Loose(Vec<Neighbor>);

struct Neighbor {
    loose: Event,
    back: Event,
    process: HANDLE,
}

impl Drop for Loose {
    fn drop(&mut self) {
        self.0.iter().for_each(|v| v.back.send_signal());
        for v in &self.0 {
            wait(&v.loose, v.process, DEADLINE_MS);
            // SAFETY: opened in `ask`.
            unsafe { CloseHandle(v.process) };
        }
    }
}

impl Time {
    /// Asks all the others to drop their views and waits.
    pub fn ask(&self) -> Loose {
        let mut loose_list = Loose(Vec::new());
        let Some(m) = self.0 else { return loose_list };
        let self_pid = std::process::id();
        m.frame().requester.store(self_pid, SeqCst);
        for v in &m.frame().pids {
            let p = v.load(SeqCst);
            if p == 0 || p == self_pid {
                continue;
            }
            let Some(process) = open_process(p) else {
                continue;
            };
            let loose = Event::from(p, "loose");
            // SAFETY: own event.
            unsafe { ResetEvent(loose.0) };
            Event::from(p, "ask").send_signal();
            loose_list.0.push(Neighbor {
                loose,
                back: Event::from(p, "back"),
                process,
            });
        }
        for v in &loose_list.0 {
            wait(&v.loose, v.process, DEADLINE_MS);
        }
        loose_list
    }
}
