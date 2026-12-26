//! The debug registers as a traced program has them: they are the ones of the processor, which the
//! loader does not use for itself any more once a tracer wrote there.

use super::table::Tracee;
use crate::{breakpoints, mm};
use std::cell::Cell;
use std::sync::atomic::Ordering::SeqCst;

/// What `PTRACE_POKEUSER` says of them, by number.
pub const STATUS: usize = 6;
pub const CONTROL: usize = 7;
/// The bits of the status register that are 1 where nothing happened.
pub const RESERVED: u64 = 0xFFFF_0FF0;
/// The bit of the status register for a single step.
pub const STEPPED: u64 = 0x4000;

thread_local! {
    /// Those of this thread, with the status as the processor would leave it, but for the bits
    /// that are always the same.
    static MINE: Cell<[u64; 8]> = const { Cell::new([0; 8]) };
}

/// Is the place `k` on? Its field in the control register says for what, and how long it is.
pub fn field(control: u64, k: usize) -> Option<u64> {
    (control >> (2 * k) & 3 != 0).then_some(control >> (16 + 4 * k) & 0xF)
}

pub fn save(e: &Tracee) {
    for (to, from) in e.debug.iter().zip(MINE.get()) {
        to.store(from, SeqCst);
    }
}

pub fn load(e: &Tracee) {
    let new = std::array::from_fn(|i| e.debug[i].load(SeqCst));
    let old = MINE.replace(new);
    if old[..4] == new[..4] && old[CONTROL] == new[CONTROL] {
        return;
    }
    mm::leave_stops();
    // Where there is a jump to a stub, the instructions after the first are never got to.
    for (k, &at) in new[..4].iter().enumerate() {
        if field(new[CONTROL], k) == Some(0) {
            mm::outside::undo(at);
        }
    }
    if !breakpoints::give(new) {
        crate::trace!("this thread could not be given the debug registers {new:x?}");
    }
}

/// Another program runs, with none.
pub fn clear() {
    if MINE.replace([0; 8])[CONTROL] != 0 {
        breakpoints::give([0; 8]);
    }
}

/// In the child of a `fork`, whose thread is new to Windows.
pub fn forget() {
    MINE.set([0; 8]);
}

/// The processor stopped a thread for what `status` says. Of those, the ones the tracer asked for.
pub fn hit(status: u64) -> u64 {
    let mine = MINE.get();
    (0..4)
        .filter(|&k| field(mine[CONTROL], k).is_some())
        .map(|k| status & 1 << k)
        .sum()
}

/// Is one of the places in `hits` where an instruction is about to run?
pub fn before(hits: u64) -> bool {
    let control = MINE.get()[CONTROL];
    (0..4).any(|k| hits & 1 << k != 0 && field(control, k) == Some(0))
}

/// What the status register says from here on.
pub fn status(bits: u64) {
    let mut mine = MINE.get();
    mine[STATUS] = bits;
    MINE.set(mine);
}
