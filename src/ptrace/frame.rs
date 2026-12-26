//! The registers of a stopped thread, between the context it goes on with and what its tracer reads
//! and writes. They are those of the program: nothing of the loader, which may have been in the
//! middle of something, is in them.

use super::table::{DEBUG, FP, REGISTERS, REGS, Tracee};
use super::watch;
use crate::fsemu;
use crate::signals::delivery;
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT;

thread_local! {
    /// The context this thread goes on with, while it is off the program.
    static FRAME: Cell<*mut CONTEXT> = const { Cell::new(std::ptr::null_mut()) };
    /// `orig_rax`: the system call that brought it here, or -1.
    pub static ORIG: Cell<i64> = const { Cell::new(-1) };
}

/// Places in `struct user_regs_struct`.
pub const RAX: usize = 10;
pub const RSI: usize = 13;
pub const RDI: usize = 14;
pub const RDX: usize = 12;
pub const R10: usize = 7;
pub const R9: usize = 8;
pub const R8: usize = 9;
pub const ORIG_RAX: usize = 15;
pub const RIP: usize = 16;
pub const CS: usize = 17;
pub const EFLAGS: usize = 18;
pub const RSP: usize = 19;
pub const SS: usize = 20;
pub const FS_BASE: usize = 21;
pub const GS_BASE: usize = 22;

/// The segments of a 64-bit program.
const USER_CS: u64 = 0x33;
const USER_DS: u64 = 0x2b;

/// The thread may stop: `c` is what it goes on with.
pub fn show(c: &mut CONTEXT) {
    FRAME.set(c);
}

fn frame<'a>() -> Option<&'a mut CONTEXT> {
    // SAFETY: a context on the stack of this very thread, further up; nothing else has it while
    // the thread is stopped.
    unsafe { FRAME.get().as_mut() }
}

/// The registers with their places, but for the ones that are not in the context.
fn general(c: &mut CONTEXT) -> [(usize, &mut u64); 17] {
    [
        (0, &mut c.R15),
        (1, &mut c.R14),
        (2, &mut c.R13),
        (3, &mut c.R12),
        (4, &mut c.Rbp),
        (5, &mut c.Rbx),
        (6, &mut c.R11),
        (R10, &mut c.R10),
        (R9, &mut c.R9),
        (R8, &mut c.R8),
        (RAX, &mut c.Rax),
        (11, &mut c.Rcx),
        (RDX, &mut c.Rdx),
        (RSI, &mut c.Rsi),
        (RDI, &mut c.Rdi),
        (RIP, &mut c.Rip),
        (RSP, &mut c.Rsp),
    ]
}

/// The 512 bytes of `fxsave`.
fn legacy(c: &mut CONTEXT) -> &mut [u64; 64] {
    // SAFETY: that is what the union has, aligned to 16.
    unsafe { &mut *(&raw mut c.Anonymous.FltSave).cast() }
}

fn copy(to: &[AtomicU64], from: &[u64]) {
    for (to, from) in to.iter().zip(from) {
        to.store(*from, SeqCst);
    }
}

fn copied<const N: usize>(from: &[AtomicU64; N]) -> [u64; N] {
    std::array::from_fn(|i| from[i].load(SeqCst))
}

/// Shows the state of this thread to its tracer.
pub fn save(e: &Tracee) {
    let Some(c) = frame() else { return };
    let mut regs = [0; REGISTERS];
    for (i, r) in general(c) {
        regs[i] = *r;
    }
    regs[ORIG_RAX] = ORIG.get() as u64;
    regs[CS] = USER_CS;
    regs[EFLAGS] = u64::from(c.EFlags & !delivery::RF);
    regs[SS] = USER_DS;
    regs[FS_BASE] = fsemu::base();
    copy(&e.regs, &regs);
    c.Anonymous.FltSave.MxCsr = c.MxCsr;
    copy(&e.fp, legacy(c));
    let high = delivery::high().unwrap_or([0; 256]);
    for (to, from) in e.high.iter().zip(high.as_chunks::<8>().0) {
        to.store(u64::from_le_bytes(*from), SeqCst);
    }
    watch::save(e);
    e.dirty.store(0, SeqCst);
}

/// Takes what the tracer changed.
pub fn load(e: &Tracee) {
    let (dirty, Some(c)) = (e.dirty.swap(0, SeqCst), frame()) else {
        return;
    };
    if dirty & REGS != 0 {
        let regs = copied(&e.regs);
        for (i, r) in general(c) {
            *r = regs[i];
        }
        ORIG.set(regs[ORIG_RAX] as i64);
        c.EFlags = c.EFlags & !delivery::USER_FLAGS | regs[EFLAGS] as u32 & delivery::USER_FLAGS;
        fsemu::set_base(regs[FS_BASE]);
    }
    if dirty & DEBUG != 0 {
        watch::load(e);
    }
    if dirty & FP != 0 {
        *legacy(c) = copied(&e.fp);
        // SAFETY: the state is only integers. The reserved bits would fault.
        unsafe {
            c.Anonymous.FltSave.MxCsr &= 0xFFFF;
            c.MxCsr = c.Anonymous.FltSave.MxCsr;
        }
        if delivery::has_avx() {
            let mut high = [0; 256];
            for (to, from) in high.as_chunks_mut::<8>().0.iter_mut().zip(&e.high) {
                *to = from.load(SeqCst).to_le_bytes();
            }
            delivery::set_high(high);
        }
    }
}
