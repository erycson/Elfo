//! Windows processes of a container: the tree under its outermost process.

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SUSPEND_RESUME,
};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtSuspendProcess(h: *mut core::ffi::c_void) -> i32;
    fn NtResumeProcess(h: *mut core::ffi::c_void) -> i32;
}

pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub exe: String,
    /// Working set, in bytes.
    pub mem: u64,
}

fn all() -> Vec<(u32, u32, String)> {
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
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
            // Without threads it is what holds the files of a container (`section::keeper`).
            if e.cntThreads != 0 {
                v.push((
                    e.th32ProcessID,
                    e.th32ParentProcessID,
                    String::from_utf16_lossy(&e.szExeFile[..n]),
                ));
            }
            ok = Process32NextW(s, &mut e);
        }
        CloseHandle(s);
    }
    v
}

fn memory(pid: u32) -> u64 {
    // SAFETY: handle opened and closed here; the counters have their size set.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return 0;
        }
        let mut c: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        c.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let r = if GetProcessMemoryInfo(h, &mut c, c.cb) != 0 {
            c.WorkingSetSize as u64
        } else {
            0
        };
        CloseHandle(h);
        r
    }
}

/// The process and all its descendants.
pub fn tree(root: u32) -> Vec<Proc> {
    let all = all();
    let mut ids = vec![root];
    let mut i = 0;
    while i < ids.len() {
        let p = ids[i];
        for (pid, ppid, _) in &all {
            if *ppid == p && !ids.contains(pid) {
                ids.push(*pid);
            }
        }
        i += 1;
    }
    ids.iter()
        .filter_map(|id| {
            all.iter()
                .find(|(p, _, _)| p == id)
                .map(|(pid, ppid, exe)| Proc {
                    pid: *pid,
                    ppid: *ppid,
                    exe: exe.clone(),
                    mem: memory(*pid),
                })
        })
        .collect()
}

/// The processes of the container that `root` keeps: the sandbox's own parent is outside its
/// cgroup.
pub fn container(root: u32) -> Vec<Proc> {
    let mut all = tree(root);
    if crate::status::get(root, "root").is_some() {
        all.retain(|p| p.pid != root);
    }
    all
}

/// Total CPU time (kernel + user) of the process and its descendants, in 100 ns units.
pub fn cpu_time(root: u32) -> u64 {
    let mut total = 0u64;
    for p in tree(root) {
        // SAFETY: handle opened and closed here.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, p.pid);
            if h.is_null() {
                continue;
            }
            let (mut c, mut e, mut k, mut u) = (
                FILETIME {
                    dwLowDateTime: 0,
                    dwHighDateTime: 0,
                },
                FILETIME {
                    dwLowDateTime: 0,
                    dwHighDateTime: 0,
                },
                FILETIME {
                    dwLowDateTime: 0,
                    dwHighDateTime: 0,
                },
                FILETIME {
                    dwLowDateTime: 0,
                    dwHighDateTime: 0,
                },
            );
            if GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) != 0 {
                let f =
                    |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
                total += f(k) + f(u);
            }
            CloseHandle(h);
        }
    }
    total
}

/// Freezes or thaws every process of the tree (`docker pause` / `unpause`).
pub fn suspend_tree(root: u32, freeze: bool) {
    for p in tree(root) {
        // SAFETY: handle opened and closed here.
        unsafe {
            let h = OpenProcess(PROCESS_SUSPEND_RESUME, 0, p.pid);
            if h.is_null() {
                continue;
            }
            if freeze {
                NtSuspendProcess(h);
            } else {
                NtResumeProcess(h);
            }
            CloseHandle(h);
        }
    }
}
