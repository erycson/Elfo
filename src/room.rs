//! What Windows still lets this process commit. Linux charges what is touched and Windows what is
//! mapped: memory is committed whole while there is plenty, which is faster, and only as it is
//! touched when little is left, so that the loader and the other programs keep some.
//!
//! A Job around this one, such as that of a service or of a terminal, bounds what all its processes
//! commit together. Windows tells nobody inside of it: what is left is found by asking for it.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows_sys::Win32::System::JobObjects::{
    JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, QueryInformationJobObject,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::SystemInformation::{
    GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// The part of the limit that is kept, and the most of it.
pub struct Kept(u64, u64);
/// From memory committed whole.
pub const FROM_WHOLE: Kept = Kept(4, 8 << 30);
/// From what a stack takes at once when it is not. It is less: the program ends without a word if a
/// fault finds no room on its stack.
pub const FROM_STACKS: Kept = Kept(8, 1 << 30);

/// What the Job lets each process commit, which `GlobalMemoryStatusEx` does not know of.
fn bound() -> Option<u64> {
    static BOUND: OnceLock<Option<u64>> = OnceLock::new();
    *BOUND.get_or_init(|| {
        // SAFETY: plain data of the size passed; without a Job it is the one of this process.
        unsafe {
            let mut l: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            let ok = QueryInformationJobObject(
                std::ptr::null_mut(),
                JobObjectExtendedLimitInformation,
                (&raw mut l).cast(),
                size_of_val(&l) as u32,
                std::ptr::null_mut(),
            );
            let bound = l.BasicLimitInformation.LimitFlags & JOB_OBJECT_LIMIT_PROCESS_MEMORY != 0;
            (ok != 0 && bound).then_some(l.ProcessMemoryLimit as u64)
        }
    })
}

/// Would Windows commit `len` bytes more? They are given back at once, and never touched.
fn commits(len: u64) -> bool {
    // SAFETY: memory of its own, released here.
    unsafe {
        let how = MEM_RESERVE | MEM_COMMIT;
        let p = VirtualAlloc(std::ptr::null(), len as usize, how, PAGE_READWRITE);
        !p.is_null() && VirtualFree(p, 0, MEM_RELEASE) != 0
    }
}

/// What a Job around this one had left when it was first asked, rounded down to a power of two.
/// `u64::MAX`: so much that it does not matter, or there is none. `left` is what the machine has.
fn around(left: u64) -> u64 {
    /// From here on what is `Kept` does not grow.
    const MOST: u64 = 32 << 30;
    const LEAST: u64 = 64 << 20;
    static AROUND: OnceLock<u64> = OnceLock::new();
    *AROUND.get_or_init(|| {
        // Never most of what the machine has, not even for an instant.
        let mut size = (left / 2).clamp(LEAST, MOST);
        if commits(size) {
            return u64::MAX;
        }
        size = size.next_power_of_two();
        while size > LEAST && !commits(size) {
            size /= 2;
        }
        size
    })
}

/// [`spare`] for the Jobs around this one. Asking takes longer the more there is to keep (some
/// 4 us for each GB), so an answer holds for a while.
fn spare_around(len: u64, kept: &Kept, left: u64, stacks: u64) -> bool {
    const WHILE: u64 = 50;
    static ASKED: AtomicU64 = AtomicU64::new(0);
    static SINCE: AtomicU64 = AtomicU64::new(0);
    let around = around(left);
    let whole = kept.0 == FROM_WHOLE.0;
    // A fork commits all of it once more, and what was never touched would be most of that.
    if around != u64::MAX && whole && committed().saturating_add(len) > around / 16 {
        return false;
    }
    if stacks > around / 8 {
        return false;
    }
    let keep = (around / kept.0).min(kept.1);
    // SAFETY: no arguments.
    let now = unsafe { GetTickCount64() };
    let holds = (keep / 8).min(64 << 20);
    if len <= holds
        && now.saturating_sub(ASKED.load(Relaxed)) < WHILE
        && SINCE.fetch_add(len, Relaxed) + len <= holds
    {
        return true;
    }
    let ok = commits(len.saturating_add(keep));
    // What leaves enough for the whole leaves enough for a stack too, and not the reverse.
    if ok && whole {
        SINCE.store(len, Relaxed);
        ASKED.store(now, Relaxed);
    }
    ok
}

/// What this process has committed by itself, 0 if it cannot be known.
fn committed() -> u64 {
    // SAFETY: a structure that carries its size.
    unsafe {
        let mut c: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        c.cb = size_of_val(&c) as u32;
        K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb);
        c.PagefileUsage as u64
    }
}

/// Is what is `kept` still there after `len` more bytes?
pub fn spare(len: u64, kept: &Kept) -> bool {
    // Of stacks, only so much that there is some for the other threads.
    let stacks = match kept.0 == FROM_WHOLE.0 {
        true => 0,
        false => len.saturating_mul(crate::threads::alive() as u64),
    };
    let fits = |left: u64, total: u64| {
        left.saturating_sub(len) >= (total / kept.0).min(kept.1) && stacks <= total / 8
    };
    // SAFETY: structures that carry their size.
    unsafe {
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = size_of_val(&m) as u32;
        let mut left = u64::MAX;
        if GlobalMemoryStatusEx(&mut m) != 0 {
            left = m.ullAvailPageFile;
            if !fits(left, m.ullTotalPageFile) {
                return false;
            }
        }
        if let Some(bound) = bound() {
            let own = bound.saturating_sub(committed());
            if !fits(own, bound) {
                return false;
            }
            left = left.min(own);
        }
        spare_around(len, kept, left, stacks)
    }
}
