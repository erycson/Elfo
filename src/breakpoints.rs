//! Places the processor stops at before it runs what is there, by its own debug registers: the code
//! keeps its bytes and runs at full speed until something gets to one of them. Each thread has its
//! own registers, so every one of the process is set; a new thread sets its own ([`own`]).

use std::ptr::null_mut;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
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
    fn NtSetContextThread(thread: HANDLE, context: *const CONTEXT) -> NTSTATUS;
    fn NtSuspendThread(thread: HANDLE, before: *mut u32) -> NTSTATUS;
    fn NtResumeThread(thread: HANDLE, before: *mut u32) -> NTSTATUS;
}

/// CONTEXT must be 16-byte aligned (XMM); the windows-sys type does not guarantee it.
#[repr(C, align(16))]
struct Registers(CONTEXT);

/// The places in use, zero for none.
static PLACES: [AtomicU64; MOST] = [const { AtomicU64::new(0) }; MOST];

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
/// not. The caller lets one call run at a time.
pub fn set(places: &[u64]) -> bool {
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
    all
}

/// Makes this thread, new or the only one of a `fork` child, stop at them too.
pub fn own() -> bool {
    // SAFETY: a valid context, with nothing but the debug registers.
    unsafe { NtSetContextThread(CURRENT_THREAD, &registers().0) >= 0 }
}

/// An exception was raised: its context has the registers of that moment, and going on from it
/// must not undo what [`set`] did since.
pub fn leave_alone(ctx: &mut CONTEXT) {
    ctx.ContextFlags &= !DEBUG_REGISTERS;
}

/// Was the exception of `ctx` raised by one of the registers?
pub fn stopped(ctx: &CONTEXT) -> bool {
    ctx.Dr6 & 0xF != 0
}
