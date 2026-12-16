//! The OOM killer of a container. `--memory` bounds what the whole container uses, as a cgroup
//! does; the Job's commit limit cannot say that (a forked process is charged again for the pages
//! it shares), so the parent of the sandbox watches the physical memory and kills the largest
//! process with SIGKILL.

use std::ffi::c_void;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::JobObjects::{
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicProcessIdList,
    JobObjectExtendedLimitInformation, QueryInformationJobObject,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, SetWaitableTimer, TIMER_ALL_ACCESS,
    TerminateProcess, WaitForMultipleObjects, WaitForSingleObject,
};

#[repr(C)]
struct Ids {
    assigned: u32,
    listed: u32,
    ids: [usize; 4096],
}

/// How far the Job's per-process commit limit sits above the container's memory limit: it also
/// pays for the loader itself, and pages committed but never touched do not count on Linux.
pub const SLACK: usize = 1 << 30;

/// The commit limit of the Job: what `--memory` (or `update`) asked for.
fn limit_of(job: HANDLE) -> Option<usize> {
    // SAFETY: plain C data of the size passed.
    unsafe {
        let mut l: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        let ok = QueryInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&mut l as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast::<c_void>(),
            size_of_val(&l) as u32,
            std::ptr::null_mut(),
        );
        (ok != 0 && l.ProcessMemoryLimit > SLACK).then(|| l.ProcessMemoryLimit - SLACK)
    }
}

/// Resident `(private, shared)` bytes of one process.
pub fn resident(pid: u32) -> Option<(usize, usize)> {
    // SAFETY: the handle is opened and closed here; the counters carry their size.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut c: PROCESS_MEMORY_COUNTERS_EX2 = std::mem::zeroed();
        c.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
        let ok = K32GetProcessMemoryInfo(
            h,
            (&mut c as *mut PROCESS_MEMORY_COUNTERS_EX2).cast::<PROCESS_MEMORY_COUNTERS>(),
            c.cb,
        );
        CloseHandle(h);
        (ok != 0).then_some((
            c.PrivateWorkingSetSize,
            c.WorkingSetSize.saturating_sub(c.PrivateWorkingSetSize),
        ))
    }
}

/// What processes use together, as a cgroup counts it: private pages add up, shared ones once.
pub fn used(pids: &[u32]) -> usize {
    let all: Vec<_> = pids.iter().filter_map(|&p| resident(p)).collect();
    all.iter().map(|p| p.0).sum::<usize>() + all.iter().map(|p| p.1).max().unwrap_or(0)
}

/// The pids of the processes of the Job.
pub fn members(job: HANDLE) -> Vec<u32> {
    let mut list = Box::new(Ids {
        assigned: 0,
        listed: 0,
        ids: [0; 4096],
    });
    // SAFETY: the buffer has the size passed; a longer list is cut short.
    unsafe {
        QueryInformationJobObject(
            job,
            JobObjectBasicProcessIdList,
            (&mut *list as *mut Ids).cast::<c_void>(),
            size_of::<Ids>() as u32,
            std::ptr::null_mut(),
        )
    };
    let count = (list.listed as usize).min(list.ids.len());
    list.ids[..count].iter().map(|&pid| pid as u32).collect()
}

/// `(pid, private resident bytes, shared resident bytes)` of each process of the Job.
fn usage(job: HANDLE) -> Vec<(u32, usize, usize)> {
    members(job)
        .into_iter()
        .filter_map(|pid| {
            let (private, shared) = resident(pid)?;
            Some((pid, private, shared))
        })
        .collect()
}

/// Kills the largest process if the container is over `limit`: private pages add up, the shared
/// ones count once. Returns what was in use and whether it killed.
fn check(job: HANDLE, limit: usize) -> (usize, bool) {
    let all = usage(job);
    let used = all.iter().map(|p| p.1).sum::<usize>() + all.iter().map(|p| p.2).max().unwrap_or(0);
    if used <= limit {
        return (used, false);
    }
    let Some(&(pid, ..)) = all.iter().max_by_key(|p| p.1) else {
        return (used, false);
    };
    // SAFETY: the handle is opened and closed here.
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if h.is_null() {
            return (used, false);
        }
        let ok = TerminateProcess(h, crate::process::killed_code(crate::signals::SIGKILL));
        // Gone before the next look, or it would be counted again.
        WaitForSingleObject(h, 1000);
        CloseHandle(h);
        (used, ok != 0)
    }
}

/// Waits for the container's first process, watching its memory when a limit was asked for
/// (`asked`, or one `update` set in place of the `default`). `killed` runs on each kill.
pub fn wait(job: HANDLE, process: HANDLE, asked: bool, default: usize, mut killed: impl FnMut()) {
    let mut used = 0;
    // A wait of a few milliseconds is only that short on a high resolution timer.
    // SAFETY: an unnamed timer, closed below.
    let timer = unsafe {
        CreateWaitableTimerExW(
            std::ptr::null(),
            std::ptr::null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS,
        )
    };
    loop {
        let limit = limit_of(job).filter(|&l| asked || l != default);
        // Closer looks as the limit gets near: before memory written at 4 GB/s can fill what
        // is left.
        let every = match limit {
            Some(l) => (l.saturating_sub(used) / (4 << 20)).clamp(1, 50) as i64,
            None => 500,
        };
        // SAFETY: the caller's process handle and the timer made above.
        let ended = unsafe {
            let due = -every * 10_000;
            if !timer.is_null() && SetWaitableTimer(timer, &due, 0, None, std::ptr::null(), 0) != 0
            {
                let both = [process, timer];
                WaitForMultipleObjects(2, both.as_ptr(), 0, INFINITE) == WAIT_OBJECT_0
            } else {
                WaitForSingleObject(process, every as u32) != WAIT_TIMEOUT
            }
        };
        if ended {
            // SAFETY: made above (closing null is harmless).
            unsafe { CloseHandle(timer) };
            return;
        }
        if let Some(l) = limit {
            let (now, kill) = check(job, l);
            used = now;
            if kill {
                killed();
            }
        }
    }
}
