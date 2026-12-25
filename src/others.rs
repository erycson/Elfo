//! Stopping the other threads of the process, for what one of them has to do alone.
//!
//! Two threads that suspend each other never run again, so they take turns ([`turn`]).

use std::ptr::null_mut;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, NTSTATUS};
use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
use windows_sys::Win32::System::Threading::{
    GetCurrentThreadId, GetThreadId, THREAD_GET_CONTEXT, THREAD_QUERY_LIMITED_INFORMATION,
    THREAD_SET_CONTEXT, THREAD_SUSPEND_RESUME,
};

const CURRENT_PROCESS: HANDLE = -1isize as HANDLE;
const CONTEXT_CONTROL: u32 = 0x0010_0001;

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
    fn NtSuspendThread(thread: HANDLE, before: *mut u32) -> NTSTATUS;
    fn NtResumeThread(thread: HANDLE, before: *mut u32) -> NTSTATUS;
}

/// CONTEXT must be 16-byte aligned (XMM); the windows-sys type does not guarantee it.
#[repr(C, align(16))]
struct Registers(CONTEXT);

/// The thread that suspends others now, zero for none.
static TURN: AtomicU32 = AtomicU32::new(0);

/// Whoever has it may suspend other threads.
pub struct Turn(());

fn this() -> u32 {
    // SAFETY: no preconditions.
    unsafe { GetCurrentThreadId() }
}

/// Waits for the turn of this thread, not for long: one that has it for this much is gone.
pub fn turn() -> Turn {
    const LONGEST: Duration = Duration::from_secs(5);
    let since = Instant::now();
    while TURN.compare_exchange(0, this(), SeqCst, SeqCst).is_err() {
        if since.elapsed() > LONGEST {
            TURN.store(this(), SeqCst);
            break;
        }
        std::thread::yield_now();
    }
    Turn(())
}

impl Drop for Turn {
    fn drop(&mut self) {
        end_turn();
    }
}

/// For a [`Turn`] that was forgotten, to last longer than what took it.
pub fn end_turn() {
    let _ = TURN.compare_exchange(this(), 0, SeqCst, SeqCst);
}

/// In the child of a `fork`: whoever had the turn is not here.
pub fn in_child() {
    TURN.store(0, SeqCst);
}

/// Calls `f` with each of the other threads. It must not allocate, nor take a lock, if some may be
/// suspended.
pub fn each(access: u32, mut f: impl FnMut(HANDLE)) {
    let this = this();
    let access = access | THREAD_QUERY_LIMITED_INFORMATION;
    let mut thread: HANDLE = null_mut();
    loop {
        let mut next: HANDLE = null_mut();
        // SAFETY: valid pointers; each handle is closed once the next one is had.
        unsafe {
            let st = NtGetNextThread(CURRENT_PROCESS, thread, access, 0, 0, &mut next);
            if !thread.is_null() {
                CloseHandle(thread);
            }
            if st < 0 {
                return;
            }
            thread = next;
            if GetThreadId(thread) != this {
                f(thread);
            }
        }
    }
}

/// Where the module that `address` is in was loaded. Only asks the kernel.
pub fn module(address: u64) -> u64 {
    // SAFETY: zeroed structure filled in by VirtualQuery.
    unsafe {
        let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        VirtualQuery(
            address as *const _,
            &mut info,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        );
        info.AllocationBase as u64
    }
}

/// Where `ntdll` is.
fn ntdll() -> u64 {
    static AT: AtomicU64 = AtomicU64::new(0);
    if AT.load(SeqCst) == 0 {
        let name: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
        // SAFETY: a name that ends in zero.
        AT.store(unsafe { GetModuleHandleW(name.as_ptr()) } as u64, SeqCst);
    }
    AT.load(SeqCst)
}

/// Suspends every other thread. None is left halfway through the code of Windows that hands out
/// exceptions, which has a lock: this thread may still raise one before [`go_on`]. The caller has
/// the turn. `false`: it could not be done, and they all run.
pub fn stop() -> bool {
    const LONGEST: Duration = Duration::from_secs(2);
    let ntdll = ntdll();
    let since = Instant::now();
    while since.elapsed() < LONGEST {
        let mut good = true;
        each(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT, |thread| {
            // SAFETY: the handle has that access. What follows its last system call can be read.
            unsafe {
                if NtSuspendThread(thread, null_mut()) < 0 {
                    return;
                }
                let mut r: Registers = std::mem::zeroed();
                r.0.ContextFlags = CONTEXT_CONTROL;
                // This waits for it to have stopped.
                if NtGetContextThread(thread, &mut r.0) >= 0 && module(r.0.Rip) == ntdll {
                    // In a system call it has no such lock. Read directly: `mem` may ask for one
                    // that a suspended thread has.
                    let last = (r.0.Rip as *const [u8; 2]).sub(1);
                    good &= last.read() == [0x0F, 0x05];
                }
            }
        });
        if good {
            return true;
        }
        go_on();
        std::thread::yield_now();
    }
    false
}

/// Lets go of the threads [`stop`] suspended.
pub fn go_on() {
    each(THREAD_SUSPEND_RESUME, |thread| {
        // SAFETY: the handle has that access; one that is not suspended is left as it is.
        unsafe { NtResumeThread(thread, null_mut()) };
    });
}

/// Runs `f` with a thread suspended. `None`: it could not be.
pub fn suspended<T>(thread: HANDLE, f: impl FnOnce() -> T) -> Option<T> {
    // SAFETY: the caller opened it with that access.
    unsafe {
        if NtSuspendThread(thread, null_mut()) < 0 {
            return None;
        }
        let r = f();
        NtResumeThread(thread, null_mut());
        Some(r)
    }
}

/// What [`each`] needs to change the registers of a thread.
pub const CHANGE: u32 = THREAD_SUSPEND_RESUME | THREAD_SET_CONTEXT;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn the_others_stop_and_go_on() {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        static DONE: AtomicBool = AtomicBool::new(false);
        let count = std::thread::spawn(|| {
            while !DONE.load(SeqCst) {
                COUNT.fetch_add(1, SeqCst);
            }
        });
        let mut still = true;
        for _ in 0..20 {
            let _turn = turn();
            // Nothing is asserted, nor allocated, before they go on.
            if stop() {
                let before = COUNT.load(SeqCst);
                for _ in 0..1000 {
                    std::hint::spin_loop();
                }
                still &= COUNT.load(SeqCst) == before;
                go_on();
            }
        }
        let before = COUNT.load(SeqCst);
        let since = Instant::now();
        while COUNT.load(SeqCst) == before && since.elapsed() < Duration::from_secs(5) {
            std::thread::yield_now();
        }
        let after = COUNT.load(SeqCst);
        DONE.store(true, SeqCst);
        count.join().unwrap();
        assert!(still && after > before);
    }
}
