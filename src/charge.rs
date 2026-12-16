//! What the guest tells the OOM killer, which runs outside it, about its memory.
//!
//! The killer reads which pages of a process have content from the Windows memory manager, but a
//! page of zeros that is trimmed goes back to looking never touched, and memory that is unmapped
//! or a process that exits leaves nothing to read. So, when memory plus swap is bounded, the
//! process records here what was written for it (the data of a `read`, which Linux charges) and
//! what it freed. The records stay until the killer reads them, and the process waits for that at
//! the points where a charge would be lost (a large `munmap`, `exit`, `execve`) or where a lot
//! was just written.

use std::sync::atomic::Ordering::SeqCst;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::time::{Duration, Instant};

/// Events the killer has not read yet; a power of two.
pub const EVENTS: usize = 4096;
/// In `Event::len`: the range was freed.
pub const FREE: u64 = 1 << 63;
/// Frees from this size on are waited for, and written data every `LARGE_WRITE`.
const LARGE: u64 = 1 << 20;
const LARGE_WRITE: u64 = 8 << 20;

#[repr(C)]
pub struct Event {
    pub addr: AtomicU64,
    pub len: AtomicU64,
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
    pub events: [Event; EVENTS],
}

pub static ACCOUNT: Account = Account {
    on: AtomicU64::new(0),
    seq: AtomicU64::new(0),
    done: AtomicU64::new(0),
    events: [const {
        Event {
            addr: AtomicU64::new(0),
            len: AtomicU64::new(0),
        }
    }; EVENTS],
};

/// One writer at a time. Not a `Mutex`: a forked child starts it again.
static BUSY: AtomicBool = AtomicBool::new(false);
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
}

pub fn on() -> bool {
    ACCOUNT.on.load(SeqCst) != 0
}

fn wait(seq: u64) {
    // The killer may be gone, or the process suspended by `--oom-kill-disable`.
    let until = Instant::now() + Duration::from_secs(2);
    while ACCOUNT.done.load(SeqCst) < seq && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(1));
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
        sync();
    }
}

/// Guest memory is about to be unmapped or given back.
pub fn freeing(addr: u64, len: u64) {
    if !on() || len == 0 {
        return;
    }
    LAST[1].store(0, SeqCst);
    if len >= LARGE {
        sync();
    }
    push(addr, len | FREE);
}

/// Waits for everything up to now to be accounted: what follows loses the memory.
pub fn sync() {
    if on() {
        PENDING.store(0, SeqCst);
        wait(push(0, 0));
    }
}
