//! A doorbell for what Windows gives nothing to wait on (data in a pipe or FIFO, an eventfd
//! counter): whoever changes one rings, and whoever sleeps waiting for it wakes at once instead
//! of at its next timed look. Writers outside the container do not ring: the timer covers them.
//! What containers meet through (FIFOs, inotify) rings one of the last [`SHARED`] bells, which
//! every container of the store has.

use crate::ram::common;
use crate::tree;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent};

/// Objects share bells: a ring meant for another one only costs a look.
pub const BELLS: usize = 32;
/// Of those, the ones shared between containers.
pub const SHARED: usize = 8;
const LOCAL: usize = BELLS - SHARED;

/// This process's handle to each bell, 0 until first used.
static EVENTS: [AtomicUsize; BELLS] = [const { AtomicUsize::new(0) }; BELLS];

/// The bit of the bell of object `key`, for [`listen`].
pub fn of(key: u64) -> u32 {
    1 << (spread(key) as usize % LOCAL)
}

/// The same, for an object that other containers also change.
pub fn shared(key: u64) -> u32 {
    1 << (LOCAL + spread(key) as usize % SHARED)
}

fn spread(key: u64) -> u64 {
    key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32
}

/// The count of who sleeps on bell `i`; None for a local one before `tree::start`.
fn listeners(i: usize) -> Option<&'static AtomicU32> {
    match i.checked_sub(LOCAL) {
        // SAFETY: atomics of the bus, mapped for the life of the process.
        Some(s) => Some(unsafe { &(*common::bus()).bells[s] }),
        None => tree::bells().map(|b| &b[i]),
    }
}

fn bells(mask: u32) -> impl Iterator<Item = usize> {
    (0..BELLS).filter(move |i| mask & 1 << i != 0)
}

fn event(i: usize) -> Option<HANDLE> {
    let mut h = EVENTS[i].load(SeqCst);
    if h == 0 {
        let owner = if i < LOCAL {
            u64::from(tree::root_id()?)
        } else {
            common::home_hash()
        };
        let name: Vec<u16> = format!("Local\\elfo-bell-{owner}-{i}\0")
            .encode_utf16()
            .collect();
        // SAFETY: NUL-terminated name; creates the manual-reset event or opens the existing one.
        h = unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) } as usize;
        // Another thread may have got there first: its handle is as good, this one stays unused.
        EVENTS[i].store(h, SeqCst);
    }
    (h != 0).then_some(h as HANDLE)
}

/// In a forked child: the handles are not inherited.
pub fn in_child() {
    for e in &EVENTS {
        e.store(0, SeqCst);
    }
}

/// Object `key` changed: wakes whoever sleeps on its bell. With nobody there, one atomic read.
pub fn ring(key: u64) {
    sound(of(key));
}

/// The same, for an object shared between containers.
pub fn ring_shared(key: u64) {
    sound(shared(key));
}

/// Rings the bell of `mask` (one of [`of`] or [`shared`]; 0 is none).
pub fn sound(mask: u32) {
    if mask == 0 {
        return;
    }
    let i = mask.trailing_zeros() as usize;
    if listeners(i).is_some_and(|l| l.load(SeqCst) != 0)
        && let Some(e) = event(i)
    {
        // SAFETY: event of this process.
        unsafe { SetEvent(e) };
    }
}

/// While it lives, writers to the objects of `mask` ring their bells.
pub struct Listening {
    mask: u32,
}

pub fn listen(mask: u32) -> Listening {
    for l in bells(mask).filter_map(listeners) {
        l.fetch_add(1, SeqCst);
    }
    Listening { mask }
}

impl Listening {
    /// Silences the bells: to be called before looking at the objects, so that a change made
    /// after the look rings again.
    pub fn reset(&self) {
        for e in bells(self.mask).filter_map(event) {
            // SAFETY: event of this process.
            unsafe { ResetEvent(e) };
        }
    }

    /// The events to sleep on.
    pub fn handles(&self) -> impl Iterator<Item = HANDLE> + '_ {
        bells(self.mask).filter_map(event)
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        for l in bells(self.mask).filter_map(listeners) {
            l.fetch_sub(1, SeqCst);
        }
    }
}
