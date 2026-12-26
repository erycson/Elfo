//! Places the processor stops at before it runs what is there, by its own debug registers: the code
//! keeps its bytes and runs at full speed until something gets to one of them. Each thread has its
//! own registers, so every one of the process is set; a new thread sets its own ([`own`]).
//!
//! Something else may take them: a debugger, or a program that calls Windows by itself, which this
//! does not contain (`docs`, "Security boundary"). The one that traces the program may ask for them
//! ([`give`]), and then they are used for nothing else. It is noticed at the next exception of a thread, so one that has none before it gets to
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

/// Gives this thread the registers `all`, by number, with nothing of [`set`] in them.
pub fn give(all: [u64; 8]) -> bool {
    // SAFETY: the structure is only integers and floats.
    let mut r: Registers = unsafe { std::mem::zeroed() };
    r.0.ContextFlags = CONTEXT_DEBUG_REGISTERS;
    (r.0.Dr0, r.0.Dr1, r.0.Dr2, r.0.Dr3) = (all[0], all[1], all[2], all[3]);
    // Windows keeps only the bits that turn them on for a task, not the ones for all.
    r.0.Dr7 = all[7] & 0xFFFF_0000 | (all[7] | all[7] >> 1) & ON;
    // SAFETY: a valid context, with nothing but the debug registers.
    unsafe { NtSetContextThread(CURRENT_THREAD, &r.0) >= 0 }
}

/// The processor stops at no register for one instruction with this flag set, as it is after a
/// fault, which is raised before the instruction is done.
const RESUME: u32 = 0x1_0000;

/// The flags of a [`CONTEXT`] with the extended state of the processor after it.
const CONTEXT_XSTATE: u32 = 0x0010_0040;

/// An exception was raised: its context has the registers of that moment, and going on from it
/// must not undo what [`set`] did since.
pub fn leave_alone(ctx: &mut CONTEXT) {
    ctx.ContextFlags &= !DEBUG_REGISTERS;
    // SAFETY: a context that Windows wrote for an exception has all that its flags say.
    unsafe { make_restorable(ctx) };
}

/// The header of the extended state has 48 bytes that must be zero for `XRSTOR`, in any processor.
/// Some versions of Windows leave there what the stack had. They do not read them to go on from an
/// exception, unless the debug registers are left out: then it is `XRSTOR` in ntdll that does.
///
/// # Safety
/// If the flags of `ctx` have [`CONTEXT_XSTATE`], what they tell of must follow it.
unsafe fn make_restorable(ctx: &mut CONTEXT) {
    if ctx.ContextFlags & CONTEXT_XSTATE != CONTEXT_XSTATE {
        return;
    }
    // CONTEXT_EX, right after the context: where the whole, the CONTEXT and the extended state
    // are, from itself, and how long they are.
    const STATE: usize = 4;
    const RESERVED: usize = 16;
    const HEADER: usize = 64;
    // SAFETY: as the caller says.
    unsafe {
        let ex = (&raw mut *ctx).add(1).cast::<i32>();
        let (at, length) = (*ex.add(STATE), *ex.add(STATE + 1));
        if length as usize >= HEADER {
            let header = ex.cast::<u8>().offset(at as isize);
            header.add(RESERVED).write_bytes(0, HEADER - RESERVED);
        }
    }
}

/// The code goes on from `ctx`, and must stop even at the first instruction.
pub fn heed(ctx: &mut CONTEXT) {
    ctx.EFlags &= !RESUME;
}

/// Was the exception of `ctx` raised after an instruction? The processor tells only while some of
/// the registers are in use, and may tell at once of the one that is at the next instruction.
pub fn after_a_step(ctx: &CONTEXT) -> bool {
    const STEP: u64 = 0x4000;
    ctx.Dr6 & STEP != 0
}

/// Was the exception of `ctx` raised by one of the registers?
pub fn stopped(ctx: &CONTEXT) -> bool {
    ctx.Dr6 & 0xF != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;
    use windows_sys::Win32::Foundation::EXCEPTION_BREAKPOINT;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_POINTERS,
    };

    static SEEN: AtomicU32 = AtomicU32::new(0);

    /// As the versions of Windows that do not clear the header.
    unsafe extern "system" fn dirty(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: what Windows passes to a handler.
        unsafe {
            if (*(*info).ExceptionRecord).ExceptionCode != EXCEPTION_BREAKPOINT {
                return 0;
            }
            let ctx = &mut *(*info).ContextRecord;
            if ctx.ContextFlags & CONTEXT_XSTATE == CONTEXT_XSTATE {
                let ex = (&raw mut *ctx).add(1).cast::<i32>();
                let header = ex.cast::<u8>().offset(*ex.add(4) as isize);
                header.add(16).write_bytes(0xCC, 48);
                SEEN.fetch_add(1, SeqCst);
            }
            ctx.Rip += 1;
            leave_alone(ctx);
        }
        -1
    }

    /// In a process of its own: without the clearing, it ends in `XRSTOR`.
    #[test]
    fn what_windows_leaves_in_the_extended_state_does_no_harm() {
        if !crate::alone::alone(
            "breakpoints::tests::what_windows_leaves_in_the_extended_state_does_no_harm",
        ) {
            return;
        }
        // SAFETY: a handler with the right signature, and an exception that it takes.
        unsafe {
            AddVectoredExceptionHandler(1, Some(dirty));
            std::arch::asm!("int3");
        }
        if std::arch::is_x86_feature_detected!("avx") {
            assert_eq!(SEEN.load(SeqCst), 1);
        }
    }
}
