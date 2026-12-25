//! Places the processor stops at before it runs what is there, by its own debug registers: the code
//! keeps its bytes and runs at full speed until something gets to one of them. Each thread has its
//! own registers, so every one of the process is set; a new thread sets its own ([`own`]).
//!
//! Something else may take them: a debugger, or a program that calls Windows by itself, which this
//! does not contain (`docs`, "Security boundary"). No system call of Linux gets to them (there is
//! no `ptrace`). It is noticed at the next exception of a thread, so one that has none before it gets to
//! a place no longer watched is not stopped there.

use crate::others;
use std::sync::atomic::{
    AtomicU64,
    Ordering::{Relaxed, SeqCst},
};
use windows_sys::Win32::Foundation::{HANDLE, NTSTATUS, STATUS_THREAD_IS_TERMINATING};
use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT;

/// How many there are.
pub const MOST: usize = 4;
/// The debug registers of a [`CONTEXT`], and the bit that asks for them.
const CONTEXT_DEBUG_REGISTERS: u32 = 0x0010_0010;
const DEBUG_REGISTERS: u32 = 0x10;

const CURRENT_THREAD: HANDLE = -2isize as HANDLE;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtGetContextThread(thread: HANDLE, context: *mut CONTEXT) -> NTSTATUS;
    fn NtSetContextThread(thread: HANDLE, context: *const CONTEXT) -> NTSTATUS;
}

/// CONTEXT must be 16-byte aligned (XMM); the windows-sys type does not guarantee it.
#[repr(C, align(16))]
struct Registers(CONTEXT);

/// The places in use, zero for none.
static PLACES: [AtomicU64; MOST] = [const { AtomicU64::new(0) }; MOST];

/// The bits of Dr7 that turn the four on.
const ON: u64 = 0b0101_0101;

fn registers() -> Registers {
    // SAFETY: the structure is only integers and floats.
    let mut r: Registers = unsafe { std::mem::zeroed() };
    let at: [u64; MOST] = std::array::from_fn(|k| PLACES[k].load(SeqCst));
    r.0.ContextFlags = CONTEXT_DEBUG_REGISTERS;
    (r.0.Dr0, r.0.Dr1, r.0.Dr2, r.0.Dr3) = (at[0], at[1], at[2], at[3]);
    // Bit 2k enables the k-th; the rest of its field, zero, is "when it runs".
    r.0.Dr7 = (0..MOST)
        .filter(|&k| at[k] != 0)
        .map(|k| 1 << (2 * k))
        .sum();
    r
}

/// Makes `places`, [`MOST`] at the most, the ones every thread stops at. `false`: some thread may
/// not, or somebody else has a hand on them. The caller lets one call run at a time.
pub fn set(places: &[u64]) -> bool {
    let mine = held();
    for (k, place) in PLACES.iter().enumerate() {
        place.store(places.get(k).copied().unwrap_or(0), SeqCst);
    }
    let r = registers();
    // SAFETY: a valid context, with nothing but the debug registers.
    let give = |thread: HANDLE| unsafe { NtSetContextThread(thread, &r.0) };
    let mut all = give(CURRENT_THREAD) >= 0;
    let _turn = others::turn();
    others::each(others::CHANGE, |thread| {
        let st = others::suspended(thread, || give(thread));
        // One that cannot be suspended is on its way out.
        all &= st.is_none_or(|st| st >= 0 || st == STATUS_THREAD_IS_TERMINATING);
    });
    all && mine && held()
}

/// Stops asking for any, without a word to the threads: what holds the registers keeps them, and a
/// thread that still stops is told then ([`own`]).
pub fn forget() {
    for place in &PLACES {
        place.store(0, SeqCst);
    }
}

/// Does this thread still have what [`set`] gave it? A debugger, or what protects a program from
/// one, may have taken the registers for itself.
pub fn held() -> bool {
    let wanted = registers().0;
    // SAFETY: the structure is only integers and floats.
    let mut r: Registers = unsafe { std::mem::zeroed() };
    r.0.ContextFlags = CONTEXT_DEBUG_REGISTERS;
    // SAFETY: a valid context of the thread that runs this.
    let read = unsafe { NtGetContextThread(CURRENT_THREAD, &mut r.0) } >= 0;
    read && r.0.Dr7 & ON == wanted.Dr7
        && [r.0.Dr0, r.0.Dr1, r.0.Dr2, r.0.Dr3] == [wanted.Dr0, wanted.Dr1, wanted.Dr2, wanted.Dr3]
}

/// Do the registers at the exception of `ctx` differ from what [`set`] gave the threads? Another
/// thread may be giving them right now: [`held`] tells.
pub fn differ(ctx: &CONTEXT) -> bool {
    let on = |k: usize| u64::from(PLACES[k].load(Relaxed) != 0) << (2 * k);
    let wanted: u64 = (0..MOST).map(on).sum();
    wanted != 0 && ctx.Dr7 & ON != wanted
}

/// Makes this thread, new or the only one of a `fork` child, stop at them too.
pub fn own() -> bool {
    // SAFETY: a valid context, with nothing but the debug registers.
    unsafe { NtSetContextThread(CURRENT_THREAD, &registers().0) >= 0 }
}

/// The processor stops at no register for one instruction with this flag set, as it is after a
/// fault, which is raised before the instruction is done.
const RESUME: u32 = 0x1_0000;

/// An exception was raised: its context has the registers of that moment, and going on from it
/// must not undo what [`set`] did since.
pub fn leave_alone(ctx: &mut CONTEXT) {
    ctx.ContextFlags &= !DEBUG_REGISTERS;
    diag(ctx);
}

/// Throwaway: which way Windows goes on after an exception, and what it finds in the header.
fn diag(ctx: &mut CONTEXT) {
    static WAY: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    let way = *WAY.get_or_init(|| match std::env::var("ELFO_DIAG").as_deref() {
        Ok("old") => 1,
        Ok("new") => 0,
        _ => 2,
    });
    if ctx.ContextFlags & 0x10_0040 == 0x10_0040 {
        let at = (&raw const *ctx) as u64;
        // SAFETY: CONTEXT_EX follows the context: offset and size of all, legacy and extended.
        unsafe {
            let ex = (at + 0x4d0) as *const i32;
            let header = (at + 0x2d0).wrapping_add(*ex.add(4) as i64 as u64) + 0x200;
            let h = std::slice::from_raw_parts_mut(header as *mut u64, 8);
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| crate::trace!("first header {h:x?}"));
            if h[2..].iter().any(|&x| x != 0) {
                crate::trace!(
                    "header at 0x{header:x} of context 0x{at:x} (off 0x{:x} size 0x{:x}): {h:x?}",
                    *ex.add(4),
                    *ex.add(5)
                );
                if way == 2 {
                    h[2..].fill(0);
                }
            }
        }
    }
    if way == 0 {
        // CONTEXT_SEGMENTS.
        ctx.ContextFlags &= !4;
    }
}

/// The code goes on from `ctx`, and must stop even at the first instruction.
pub fn heed(ctx: &mut CONTEXT) {
    ctx.EFlags &= !RESUME;
}

/// Was the exception of `ctx` raised after an instruction, and by none of the registers? The
/// processor tells only while some are in use.
pub fn only_stepped(ctx: &CONTEXT) -> bool {
    const STEP: u64 = 0x4000;
    ctx.Dr6 & (STEP | 0xF) == STEP
}

/// Was the exception of `ctx` raised by one of the registers?
pub fn stopped(ctx: &CONTEXT) -> bool {
    ctx.Dr6 & 0xF != 0
}
