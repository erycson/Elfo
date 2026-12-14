//! A CPU quota (`--cpus`) is a hard cap on the Job, and a Job's threads spread over every
//! processor of the machine: each wake then crosses cores, and the quota pays for it. A
//! container with a quota is therefore kept to a small group of the fastest processors, with
//! CPU Sets: unlike an affinity mask, the guest still sees every processor (`nproc`), as in
//! Docker.

use std::ptr;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::SystemInformation::{
    CpuSetInformation, GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessDefaultCpuSets, SetProcessDefaultCpuSets,
};

/// Fewest processors in a group: parallel work still has room to run at once.
const FEWEST: usize = 8;

/// `(id, efficiency class)` of the processors of the first group, in order.
fn processors() -> Vec<(u32, u8)> {
    let mut size = 0;
    // SAFETY: asks for the size only.
    unsafe {
        GetSystemCpuSetInformation(ptr::null_mut(), 0, &mut size, ptr::null_mut(), 0);
    }
    let mut buf = vec![0u64; (size as usize).div_ceil(8)];
    let first = buf.as_mut_ptr().cast::<SYSTEM_CPU_SET_INFORMATION>();
    // SAFETY: the buffer has the size asked for.
    let ok = unsafe { GetSystemCpuSetInformation(first, size, &mut size, ptr::null_mut(), 0) };
    if ok == 0 {
        return Vec::new();
    }
    let mut found = Vec::new();
    let mut at = 0usize;
    while at < size as usize {
        // SAFETY: records follow each other, each saying its size, within what was written.
        let one = unsafe {
            &*first
                .cast::<u8>()
                .add(at)
                .cast::<SYSTEM_CPU_SET_INFORMATION>()
        };
        if one.Type == CpuSetInformation {
            // SAFETY: the variant of this type of record.
            let set = unsafe { one.Anonymous.CpuSet };
            if set.Group == 0 {
                found.push((set.Id, set.EfficiencyClass));
            }
        }
        if one.Size == 0 {
            break;
        }
        at += one.Size as usize;
    }
    found
}

/// The group, of those among the fastest processors, for a quota of `cpus`; `seed` spreads the
/// containers over the groups. Empty (no restriction) when the group would be all of them.
fn group(all: &[(u32, u8)], cpus: f64, seed: u32) -> Vec<u32> {
    let best = all.iter().map(|c| c.1).max().unwrap_or(0);
    let fast: Vec<u32> = all.iter().filter(|c| c.1 == best).map(|c| c.0).collect();
    let want = FEWEST.max(4 * cpus.ceil() as usize);
    if want >= fast.len() {
        return Vec::new();
    }
    let n = seed as usize % (fast.len() / want);
    fast[n * want..(n + 1) * want].to_vec()
}

/// The processors for a container limited to `cpus`.
pub fn pick(cpus: f64, seed: u32) -> Vec<u32> {
    group(&processors(), cpus, seed)
}

/// Sets the processors of a process; empty removes the restriction.
pub fn set(process: HANDLE, ids: &[u32]) {
    let first = if ids.is_empty() {
        ptr::null()
    } else {
        ids.as_ptr()
    };
    // SAFETY: a list of the given length. A refusal leaves the process where it was.
    unsafe { SetProcessDefaultCpuSets(process, first, ids.len() as u32) };
}

/// Gives a forked child the processors of this one: Windows does not pass them on.
pub fn inherit(child: HANDLE) {
    let mut ids = [0u32; 64];
    let mut n = 0;
    // SAFETY: a buffer of the given length.
    let ok = unsafe {
        GetProcessDefaultCpuSets(
            GetCurrentProcess(),
            ids.as_mut_ptr(),
            ids.len() as u32,
            &mut n,
        )
    };
    if ok != 0 && n != 0 {
        set(child, &ids[..(n as usize).min(ids.len())]);
    }
}

#[cfg(test)]
mod tests {
    use super::group;

    #[test]
    fn a_quota_keeps_to_a_group_of_the_fastest_processors() {
        // 16 fast logical processors and 16 slow ones.
        let all: Vec<(u32, u8)> = (0..32).map(|i| (256 + i, u8::from(i < 16))).collect();
        assert_eq!(group(&all, 1.0, 0), (256..264).collect::<Vec<_>>());
        assert_eq!(group(&all, 0.5, 1), (264..272).collect::<Vec<_>>());
        assert_eq!(group(&all, 2.0, 2), (256..264).collect::<Vec<_>>());
        // Four or more CPUs: all the fast ones are not enough, so nothing is restricted.
        assert!(group(&all, 4.0, 0).is_empty());
        assert!(group(&all[..8], 1.0, 0).is_empty());
    }
}
