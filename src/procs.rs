//! Windows processes of a container: the tree under its outermost process.

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SUSPEND_RESUME,
};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtSuspendProcess(h: *mut core::ffi::c_void) -> i32;
    fn NtResumeProcess(h: *mut core::ffi::c_void) -> i32;
}

/// Every process of the machine and its parent.
fn all() -> Vec<(u32, u32)> {
    let mut v = Vec::new();
    // SAFETY: snapshot handle closed below; the entry is initialised with its size.
    unsafe {
        let s = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if s == INVALID_HANDLE_VALUE {
            return v;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(s, &mut e);
        while ok != 0 {
            // Without threads it is what holds the files of a container (`section::keeper`).
            if e.cntThreads != 0 {
                v.push((e.th32ProcessID, e.th32ParentProcessID));
            }
            ok = Process32NextW(s, &mut e);
        }
        CloseHandle(s);
    }
    v
}

/// When the process started, and the processor time it used, in 100 ns units.
fn times(pid: u32) -> Option<(u64, u64)> {
    let of = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    // SAFETY: handle opened and closed here; the outputs are valid.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut t: [FILETIME; 4] = std::mem::zeroed();
        let [created, exited, kernel, user] = &mut t;
        let ok = GetProcessTimes(h, created, exited, kernel, user);
        CloseHandle(h);
        (ok != 0).then(|| (of(t[0]), of(t[2]) + of(t[3])))
    }
}

/// The process and all its descendants.
pub fn tree(root: u32) -> Vec<u32> {
    descendants(root, &all(), |pid| times(pid).map(|t| t.0))
}

/// Windows gives the number of a process that ended to another one, and who the first had started
/// keeps it as its parent: one older than its parent is not its child.
fn descendants(root: u32, all: &[(u32, u32)], started: impl Fn(u32) -> Option<u64>) -> Vec<u32> {
    let mut ids = vec![root];
    let mut i = 0;
    while i < ids.len() {
        let p = ids[i];
        for (pid, ppid) in all {
            if *ppid == p && !ids.contains(pid) && started(*pid) >= started(p) {
                ids.push(*pid);
            }
        }
        i += 1;
    }
    ids.retain(|id| all.iter().any(|(pid, _)| pid == id));
    ids
}

/// The processes of container `id`: those that keep it (the sandbox's own parent, a supervisor)
/// are outside its cgroup.
pub fn container(id: u32) -> Vec<u32> {
    let mut all = tree(id);
    let keepers = crate::status::keepers(id);
    all.retain(|p| !keepers.contains(p));
    all
}

/// Total CPU time (kernel + user) of the process and its descendants, in 100 ns units.
pub fn cpu_time(root: u32) -> u64 {
    (tree(root).into_iter().filter_map(times))
        .map(|t| t.1)
        .sum()
}

fn suspend(pid: u32, on: bool) {
    // SAFETY: handle opened and closed here.
    unsafe {
        let h = OpenProcess(PROCESS_SUSPEND_RESUME, 0, pid);
        if h.is_null() {
            return;
        }
        if on {
            NtSuspendProcess(h);
        } else {
            NtResumeProcess(h);
        }
        CloseHandle(h);
    }
}

/// `docker pause`: each process holds its guest threads, and one that does not is suspended
/// whole. Returns the latter, for [`thaw_tree`].
pub fn freeze_tree(id: u32) -> Vec<u32> {
    let held = if crate::status::answers(id) {
        crate::status::ask_freezer(id, true)
    } else {
        Vec::new()
    };
    // Those of the container that did not answer, and those that run no guest.
    let late: Vec<u32> = (container(id).into_iter())
        .filter(|p| !held.contains(p))
        .collect();
    late.iter().for_each(|&p| suspend(p, true));
    late
}

pub fn thaw_tree(id: u32, suspended: &[u32]) {
    suspended.iter().for_each(|&p| suspend(p, false));
    crate::status::ask_freezer(id, false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_is_older_than_its_parent_is_not_its_child() {
        // 10 was the number of the process that started 3 and 4; 5 cannot be asked.
        let all = [(10, 1), (11, 10), (12, 11), (3, 10), (4, 3), (5, 10)];
        let started = |pid| (pid != 5).then_some(u64::from(pid));
        assert_eq!(descendants(10, &all, started), [10, 11, 12]);
    }
}
