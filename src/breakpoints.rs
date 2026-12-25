//! Places the processor stops at before it runs what is there, by its own debug registers: the code
//! keeps its bytes and runs at full speed until something gets to one of them. Each thread has its
//! own registers, so every one of the process is set; a new thread sets its own ([`own`]).

use std::ptr::null_mut;
use std::sync::atomic::{
    AtomicU64,
    Ordering::{Relaxed, SeqCst},
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, NTSTATUS, STATUS_THREAD_IS_TERMINATING};
use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT;
use windows_sys::Win32::System::Threading::{
    GetCurrentThreadId, GetThreadId, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_CONTEXT,
    THREAD_SUSPEND_RESUME,
};

/// How many there are.
pub const MOST: usize = 4;
/// The debug registers of a [`CONTEXT`], and the bit that asks for them.
const CONTEXT_DEBUG_REGISTERS: u32 = 0x0010_0010;
const DEBUG_REGISTERS: u32 = 0x10;

const CURRENT_PROCESS: HANDLE = -1isize as HANDLE;
const CURRENT_THREAD: HANDLE = -2isize as HANDLE;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtGetNextThread(
        process: HANDLE,
        after: HANDLE,
        access: u32,
        attributes: u32,
        flags: u32,
        next: *mut HANDLE,
    ) -> NTSTATUS;
    fn NtGetContextThread(thread: HANDLE, context: *mut CONTEXT) -> NTSTATUS;
    fn NtSetContextThread(thread: HANDLE, context: *const CONTEXT) -> NTSTATUS;
    fn NtSuspendThread(thread: HANDLE, before: *mut u32) -> NTSTATUS;
    fn NtResumeThread(thread: HANDLE, before: *mut u32) -> NTSTATUS;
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
    // SAFETY: no preconditions.
    let this = unsafe { GetCurrentThreadId() };
    let access = THREAD_SUSPEND_RESUME | THREAD_SET_CONTEXT | THREAD_QUERY_LIMITED_INFORMATION;
    let mut all = true;
    let mut thread: HANDLE = null_mut();
    loop {
        let mut next: HANDLE = null_mut();
        // SAFETY: valid pointers; each handle is closed once the next one is had. Nothing is
        // allocated, nor any lock taken, while a thread is suspended.
        unsafe {
            let st = NtGetNextThread(CURRENT_PROCESS, thread, access, 0, 0, &mut next);
            if !thread.is_null() {
                CloseHandle(thread);
            }
            if st < 0 {
                break;
            }
            thread = next;
            let st = if GetThreadId(thread) == this {
                NtSetContextThread(CURRENT_THREAD, &r.0)
            } else {
                let suspended = NtSuspendThread(thread, null_mut());
                if suspended < 0 {
                    suspended
                } else {
                    let st = NtSetContextThread(thread, &r.0);
                    NtResumeThread(thread, null_mut());
                    st
                }
            };
            all &= st >= 0 || st == STATUS_THREAD_IS_TERMINATING;
        }
    }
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
