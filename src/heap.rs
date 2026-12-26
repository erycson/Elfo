//! The loader's own memory. Windows may refuse it, under the commit limit of a Job or on a machine
//! that has no more, and Rust ends the process then. Linux makes room for its kernel as it does for
//! the pages of programs: the OOM killer ends the process of highest badness, and this one goes on
//! unless it was that one.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, UnsafeCell};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

#[global_allocator]
static HEAP: Heap = Heap;

struct Heap;

/// What asking for room needs, in the data of the image: Windows commits it as the process starts.
const SIZE: usize = 512 << 10;

#[repr(align(4096))]
struct Kept(UnsafeCell<[u8; SIZE]>);
// SAFETY: each part is given to one caller at a time, by `STATE`.
unsafe impl Sync for Kept {}

static KEPT: Kept = Kept(UnsafeCell::new([0; SIZE]));
/// Allocations alive in `KEPT`, and in the low 32 bits what of it was given. It starts again once
/// none is left.
static STATE: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// This thread is asking for room.
    static ASKS: Cell<bool> = const { Cell::new(false) };
}

fn is_kept(p: *mut u8) -> bool {
    p.addr().wrapping_sub(KEPT.0.get().addr()) < SIZE
}

fn from_kept(layout: Layout) -> *mut u8 {
    if layout.align() > align_of::<Kept>() {
        return std::ptr::null_mut();
    }
    let mut at = 0;
    let given = change(|s| {
        at = (s as u32 as usize).next_multiple_of(layout.align());
        let end = at.checked_add(layout.size()).filter(|&end| end <= SIZE)?;
        Some(((s >> 32) + 1) << 32 | end as u64)
    });
    if !given {
        return std::ptr::null_mut();
    }
    KEPT.0.get().cast::<u8>().wrapping_add(at)
}

fn back_to_kept() {
    change(|s| {
        let left = (s >> 32) - 1;
        Some(if left == 0 {
            0
        } else {
            left << 32 | s & 0xFFFF_FFFF
        })
    });
}

/// Changes `STATE` to what `next` makes of it. False: it made nothing.
fn change(mut next: impl FnMut(u64) -> Option<u64>) -> bool {
    let mut now = STATE.load(SeqCst);
    while let Some(new) = next(now) {
        match STATE.compare_exchange_weak(now, new, SeqCst, SeqCst) {
            Ok(_) => return true,
            Err(other) => now = other,
        }
    }
    false
}

/// Windows refused what `again` asks for.
#[cold]
fn refused(layout: Layout, again: impl Fn() -> *mut u8) -> *mut u8 {
    /// No structure of the loader is as large: it is a request that no kill makes room for.
    const TOO_LARGE: usize = 1 << 30;
    /// For who is not a program of a container: another one may give memory back. It is longer than
    /// a program waits for the OOM killer before it ends by itself.
    const PATIENCE: Duration = Duration::from_secs(15);
    if layout.size() >= TOO_LARGE {
        return std::ptr::null_mut();
    }
    if ASKS.get() {
        return from_kept(layout);
    }
    ASKS.set(true);
    let got = Cell::new(std::ptr::null_mut::<u8>());
    let there = || {
        got.set(again());
        !got.get().is_null()
    };
    if crate::veh::installed() {
        if !crate::charge::starved(there) {
            // As the OOM killer does it: with nothing tidied, which would take more memory and
            // locks that this thread may have.
            let code = crate::process::killed_code(crate::signals::SIGKILL);
            // SAFETY: ends this process.
            unsafe { TerminateProcess(GetCurrentProcess(), code) };
        }
    } else {
        // The OOM killer runs in one of these, and must not wait for the room it is to make.
        let there = || {
            got.set(from_kept(layout));
            !got.get().is_null() || there()
        };
        let until = Instant::now() + PATIENCE;
        while !there() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    ASKS.set(false);
    got.get()
}

// SAFETY: what `System` gives, or parts of `KEPT` that do not overlap, aligned and long enough.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's promises.
        let ask = || unsafe { System.alloc(layout) };
        match ask() {
            p if p.is_null() => refused(layout, ask),
            p => p,
        }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's promises; what comes from `KEPT` may have been used before.
        unsafe {
            let ask = || System.alloc_zeroed(layout);
            match ask() {
                p if p.is_null() => {
                    let p = refused(layout, ask);
                    if is_kept(p) {
                        p.write_bytes(0, layout.size());
                    }
                    p
                }
                p => p,
            }
        }
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        if is_kept(p) {
            return back_to_kept();
        }
        // SAFETY: the caller's promises, of a block of `System`.
        unsafe { System.dealloc(p, layout) }
    }

    unsafe fn realloc(&self, p: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller's promises; when it fails, the old block is still there.
        unsafe {
            if !is_kept(p) {
                let new = System.realloc(p, layout, size);
                if !new.is_null() {
                    return new;
                }
            }
            let to = self.alloc(Layout::from_size_align_unchecked(size, layout.align()));
            if !to.is_null() {
                to.copy_from_nonoverlapping(p, layout.size().min(size));
                self.dealloc(p, layout);
            }
            to
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_kept_is_shared_out_and_starts_again() {
        let layout = Layout::from_size_align(100, 64).expect("a layout");
        let (a, b) = (from_kept(layout), from_kept(layout));
        assert!(is_kept(a) && is_kept(b) && b.addr() - a.addr() >= 100);
        assert!(b.addr().is_multiple_of(64));
        let all = Layout::from_size_align(SIZE, 1).expect("a layout");
        assert!(from_kept(all).is_null());
        // SAFETY: blocks of this allocator, with their layouts.
        let grown = unsafe {
            a.write_bytes(7, 100);
            HEAP.realloc(a, layout, 5000)
        };
        assert!(!is_kept(grown));
        // SAFETY: as above.
        unsafe {
            assert_eq!(*grown.add(99), 7);
            HEAP.dealloc(grown, Layout::from_size_align(5000, 64).expect("a layout"));
            HEAP.dealloc(b, layout);
        }
        assert_eq!(from_kept(all).addr(), KEPT.0.get().addr());
        back_to_kept();
        assert!(!is_kept(std::ptr::null_mut()));
    }

    #[test]
    fn what_is_refused_is_asked_for_again() {
        let layout = Layout::from_size_align(2 * SIZE, 8).expect("a layout");
        let turns = Cell::new(0);
        let p = refused(layout, || {
            turns.set(turns.get() + 1);
            if turns.get() < 3 {
                std::ptr::null_mut()
            } else {
                // SAFETY: a layout that is not empty.
                unsafe { System.alloc(layout) }
            }
        });
        // More than is kept, so that it has to come from Windows.
        assert!(!p.is_null() && turns.get() == 3 && !ASKS.get());
        // SAFETY: given above.
        unsafe { HEAP.dealloc(p, layout) };
    }
}
