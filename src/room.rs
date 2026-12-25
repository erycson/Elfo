//! What Windows still lets this process commit. Linux charges what is touched and Windows what is
//! mapped: memory is committed whole while there is plenty, which is faster, and only as it is
//! touched when little is left, so that the loader and the other programs keep some.

use std::sync::OnceLock;
use windows_sys::Win32::System::JobObjects::{
    JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, QueryInformationJobObject,
};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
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

/// Is what is `kept` still there after `len` more bytes?
pub fn spare(len: u64, kept: &Kept) -> bool {
    let fits = |left: u64, total: u64| left.saturating_sub(len) >= (total / kept.0).min(kept.1);
    // SAFETY: structures that carry their size.
    unsafe {
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = size_of_val(&m) as u32;
        if GlobalMemoryStatusEx(&mut m) != 0 && !fits(m.ullAvailPageFile, m.ullTotalPageFile) {
            return false;
        }
        let Some(bound) = bound() else {
            return true;
        };
        let mut c: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        c.cb = size_of_val(&c) as u32;
        K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) == 0
            || fits(bound.saturating_sub(c.PagefileUsage as u64), bound)
    }
}
