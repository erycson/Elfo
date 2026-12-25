//! System information and control: statfs, sysinfo, CPUs, priority, waiting and identity.

use super::errno::{EFAULT, EINTR, EINVAL, ENOENT, EPERM, ESRCH};
use super::fs::guest_path;
use crate::files::{self, ops};
use crate::mem;
use crate::tree;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{FILETIME, HANDLE};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::SystemInformation::{
    GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows_sys::Win32::System::Threading::{
    FlushProcessWriteBuffers, GetCurrentProcess, GetCurrentProcessorNumber, GetCurrentThread,
    GetProcessTimes, GetThreadTimes, SetThreadAffinityMask,
};

const PAGE: u64 = 4096;
const TIMER_ABSTIME: u64 = 1;

fn memory() -> MEMORYSTATUSEX {
    let mut m = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        // SAFETY: structure of integers only.
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: correct dwLength; the call only fills in the structure.
    unsafe { GlobalMemoryStatusEx(&mut m) };
    m
}

/// Fills struct statfs (120 bytes) for an already resolved path.
fn write_statfs(guest: &str, buf: u64) -> i64 {
    if buf == 0 {
        return -EFAULT;
    }
    let Some(s) = files::mounts::statfs(guest) else {
        return -ENOENT;
    };
    // SAFETY: 120-byte struct statfs in the guest.
    unsafe { mem::slice_mut(buf, 120) }.fill(0);
    let fields = [
        (0, s.magic),
        (8, PAGE),
        (16, s.total / PAGE),
        (24, s.free / PAGE),
        (32, s.free / PAGE),
        (64, 255), // f_namelen
        (72, PAGE),
        (80, s.flags),
    ];
    for (off, v) in fields {
        // SAFETY: within the 120 bytes.
        unsafe { mem::write(buf + off, 8, v) };
    }
    0
}

pub fn statfs(path: u64, buf: u64) -> i64 {
    let guest = guest_path(path).and_then(|p| {
        ops::stat_at(ops::AT_FDCWD, &p, true)?;
        ops::absolute(ops::AT_FDCWD, &p, true)
    });
    match guest {
        Ok(g) => write_statfs(&g, buf),
        Err(e) => e,
    }
}

pub fn fstatfs(fd: u64, buf: u64) -> i64 {
    if let Err(e) = files::fstat(fd) {
        return e;
    }
    write_statfs(&files::fd_guest_name(fd).unwrap_or_default(), buf)
}

pub fn sysinfo(buf: u64) -> i64 {
    if buf == 0 {
        return -EFAULT;
    }
    let m = memory();
    // SAFETY: 112-byte struct sysinfo in the guest.
    unsafe { mem::slice_mut(buf, 112) }.fill(0);
    // SAFETY: GetTickCount64 has no preconditions.
    let uptime = unsafe { GetTickCount64() } / 1000;
    let swap_total = m.ullTotalPageFile.saturating_sub(m.ullTotalPhys);
    let swap_free = m.ullAvailPageFile.saturating_sub(m.ullAvailPhys);
    let fields = [
        (0, 8, uptime),
        (32, 8, m.ullTotalPhys),
        (40, 8, m.ullAvailPhys),
        (64, 8, swap_total),
        (72, 8, swap_free.min(swap_total)),
        (80, 2, 1),
        (104, 4, 1), // mem_unit
    ];
    for (off, size, v) in fields {
        // SAFETY: within the 112 bytes.
        unsafe { mem::write(buf + off, size, v) };
    }
    0
}

/// The thread a `sched_*affinity` call names (0 = the caller); only those of this process.
fn affinity_thread(pid: u64) -> Option<HANDLE> {
    match pid {
        // SAFETY: pseudo-handle of the current thread.
        0 => Some(unsafe { GetCurrentThread() }),
        _ => u32::try_from(pid).ok().and_then(crate::threads::handle),
    }
}

/// THREAD_BASIC_INFORMATION.
#[repr(C)]
struct ThreadBasic {
    exit: i32,
    teb: usize,
    ids: [usize; 2],
    affinity: usize,
    priority: [i32; 2],
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationThread(
        thread: HANDLE,
        class: i32,
        info: *mut ThreadBasic,
        len: u32,
        written: *mut u32,
    ) -> i32;
}

pub fn current_thread() -> HANDLE {
    // SAFETY: pseudo-handle, no preconditions.
    unsafe { GetCurrentThread() }
}

/// The CPUs a thread of this process may run on.
pub fn thread_mask(h: HANDLE) -> u64 {
    let visible = crate::cpusets::visible();
    // SAFETY: plain C data, zeroed, with its size passed; class 0 is ThreadBasicInformation.
    unsafe {
        let mut b: ThreadBasic = std::mem::zeroed();
        let size = size_of::<ThreadBasic>() as u32;
        if NtQueryInformationThread(h, 0, &mut b, size, std::ptr::null_mut()) < 0 {
            return visible;
        }
        // Without the processors of Windows, unless there is no other.
        match b.affinity as u64 & visible {
            0 => visible,
            mask => mask,
        }
    }
}

pub fn getcpu(cpu: u64, node: u64) -> i64 {
    if cpu != 0 {
        // SAFETY: no preconditions; the guest passed a u32.
        unsafe { mem::write(cpu, 4, u64::from(GetCurrentProcessorNumber())) };
    }
    if node != 0 {
        // SAFETY: the guest passed a u32.
        unsafe { mem::write(node, 4, 0) };
    }
    0
}

/// `mbind` and `set_mempolicy`. Docker's default profile allows them only with CAP_SYS_NICE; the
/// container has one memory node, so any policy is already followed.
pub fn set_memory_policy() -> i64 {
    if crate::caps::has(23) { 0 } else { -EPERM }
}

/// `get_mempolicy`: the default policy, on the only node.
pub fn get_memory_policy(mode: u64, nodes: u64, max_node: u64) -> i64 {
    if !crate::caps::has(23) {
        return -EPERM;
    }
    if mode != 0 {
        // SAFETY: the guest's int.
        unsafe { mem::write(mode, 4, 0) };
    }
    if nodes != 0 {
        let words = max_node.min(1 << 15).div_ceil(64);
        for i in 0..words {
            // SAFETY: the guest's mask of `max_node` bits.
            unsafe { mem::write(nodes + 8 * i, 8, 0) };
        }
    }
    0
}

pub fn sched_setaffinity(pid: u64, size: u64, mask: u64) -> i64 {
    let Some(thread) = affinity_thread(pid) else {
        return -ESRCH;
    };
    if mask == 0 {
        return -EFAULT;
    }
    // SAFETY: the guest passed `size` bytes; only the first 64 CPUs exist here.
    let wanted = unsafe { mem::read(mask, size.min(8) as usize) } & crate::cpusets::visible();
    // SAFETY: a live thread of this process.
    if wanted == 0 || unsafe { SetThreadAffinityMask(thread, wanted as usize) } == 0 {
        return -EINVAL;
    }
    0
}

pub fn sched_getaffinity(pid: u64, size: u64, mask: u64) -> i64 {
    let Some(thread) = affinity_thread(pid) else {
        return -ESRCH;
    };
    if size < 8 || !size.is_multiple_of(8) {
        return -EINVAL;
    }
    if mask == 0 {
        return -EFAULT;
    }
    // SAFETY: mask has at least 8 bytes.
    unsafe { mem::write(mask, 8, thread_mask(thread)) };
    8
}

/// membarrier: the commands over the threads of the process, which Windows interrupts one by one.
/// Those that reach other processes are not in the answer of MEMBARRIER_CMD_QUERY.
pub fn membarrier(command: u64, flags: u64) -> i64 {
    const PRIVATE: u32 = 8;
    const REGISTER_PRIVATE: u32 = 16;
    const SYNC_CORE: u32 = 32;
    const REGISTER_SYNC_CORE: u32 = 64;
    static REGISTERED: AtomicU32 = AtomicU32::new(0);
    if flags != 0 {
        return -EINVAL;
    }
    match command as u32 {
        0 => i64::from(PRIVATE | REGISTER_PRIVATE | SYNC_CORE | REGISTER_SYNC_CORE),
        c @ (REGISTER_PRIVATE | REGISTER_SYNC_CORE) => {
            REGISTERED.fetch_or(c, Ordering::Relaxed);
            0
        }
        c @ (PRIVATE | SYNC_CORE) if REGISTERED.load(Ordering::Relaxed) & c << 1 != 0 => {
            // SAFETY: no preconditions. The interrupt also makes each processor fetch its
            // instructions again.
            unsafe { FlushProcessWriteBuffers() };
            0
        }
        PRIVATE | SYNC_CORE => -EPERM,
        _ => -EINVAL,
    }
}

fn read_duration(addr: u64) -> Result<Duration, i64> {
    if addr == 0 {
        return Err(-EFAULT);
    }
    // SAFETY: 16-byte struct timespec.
    let (seg, nano) = unsafe { (mem::read(addr, 8) as i64, mem::read(addr + 8, 8) as i64) };
    if seg < 0 || !(0..1_000_000_000).contains(&nano) {
        return Err(-EINVAL);
    }
    Ok(Duration::new(seg as u64, nano as u32))
}

pub fn nanosleep(req: u64, rest: u64) -> i64 {
    clock_nanosleep(1, 0, req, rest)
}

/// clock_nanosleep. A signal with a handler interrupts the wait; without TIMER_ABSTIME, the time
/// remaining goes to `rest`.
pub fn clock_nanosleep(clock: u64, flags: u64, req: u64, rest: u64) -> i64 {
    let Some(now) = super::proc::clock(clock) else {
        return -EINVAL;
    };
    let mut d = match read_duration(req) {
        Ok(d) => d,
        Err(e) => return e,
    };
    let absolute = flags & TIMER_ABSTIME != 0;
    if absolute {
        d = d.saturating_sub(now);
    }
    let start = Instant::now();
    loop {
        let missing = d.saturating_sub(start.elapsed());
        if missing.is_zero() {
            return 0;
        }
        if crate::signals::delivery() {
            if !absolute && rest != 0 {
                // SAFETY: the guest's timespec.
                unsafe {
                    mem::write(rest, 8, missing.as_secs());
                    mem::write(rest + 8, 8, u64::from(missing.subsec_nanos()));
                }
            }
            return -EINTR;
        }
        crate::signals::sleep(missing);
    }
}

/// getpgrp and getpgid (pid 0 = this one).
pub fn group(pid: u64) -> i64 {
    from_who(pid)
        .and_then(tree::group)
        .map_or(-ESRCH, i64::from)
}

/// getsid.
pub fn session(pid: u64) -> i64 {
    from_who(pid)
        .and_then(tree::session)
        .map_or(-ESRCH, i64::from)
}

fn from_who(pid: u64) -> Option<u32> {
    if pid as u32 == 0 {
        Some(std::process::id())
    } else {
        tree::real(pid as u32)
    }
}

/// syslog(type, buf, len): the loader has no kernel log.
pub fn syslog(kind: u64) -> i64 {
    const SIZE_UNREAD: u64 = 9;
    const SIZE_BUFFER: u64 = 10;
    match kind {
        SIZE_BUFFER => 16 << 10,
        SIZE_UNREAD => 0,
        0..=8 => 0,
        _ => -EINVAL,
    }
}

/// times: CPU time of the process in 100 Hz ticks; returns the ticks since boot.
pub fn times(buf: u64) -> i64 {
    if buf != 0 {
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut created, mut left, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: pseudo-handle of the current process and four valid outputs.
        unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut created,
                &mut left,
                &mut kernel,
                &mut user,
            )
        };
        // tms_utime, tms_stime, tms_cutime, tms_cstime.
        // SAFETY: 32-byte struct tms in the guest.
        unsafe { mem::slice_mut(buf, 32) }.fill(0);
        for (off, t) in [(0, user), (8, kernel)] {
            let n = u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
            // SAFETY: within the 32 bytes.
            unsafe { mem::write(buf + off, 8, n / 100_000) };
        }
        let (user, kernel, _) = crate::iocount::children(&crate::iocount::own());
        for (off, n) in [(16, user), (24, kernel)] {
            // SAFETY: within the 32 bytes.
            unsafe { mem::write(buf + off, 8, n / 100_000) };
        }
    }
    // SAFETY: GetTickCount64 has no preconditions.
    (unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() } / 10) as i64
}

/// getrusage: CPU times and peak memory of the process, or the times of the calling thread.
pub fn getrusage(who: u64, buf: u64) -> i64 {
    const CHILDREN: i32 = -1;
    const THREAD: i32 = 1;
    let who = who as i32;
    if !(CHILDREN..=THREAD).contains(&who) {
        return -EINVAL;
    }
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: 144-byte struct rusage in the guest.
    unsafe { mem::slice_mut(buf, 144) }.fill(0);
    if who == CHILDREN {
        let (user, kernel, memory) = crate::iocount::children(&crate::iocount::own());
        crate::process::write_rusage(buf, ((user, kernel), memory));
        return 0;
    }
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut left, mut kernel, mut user) = (zero, zero, zero, zero);
    let out = (&mut created, &mut left, &mut kernel, &mut user);
    // SAFETY: pseudo-handles of the current process and thread, and four valid outputs.
    unsafe {
        if who == THREAD {
            GetThreadTimes(GetCurrentThread(), out.0, out.1, out.2, out.3)
        } else {
            GetProcessTimes(GetCurrentProcess(), out.0, out.1, out.2, out.3)
        }
    };
    // SAFETY: structure of integers only.
    let mut memory: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    memory.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: correct cb; the call only fills in the structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut memory, memory.cb) };
    // FILETIME counts 100 ns intervals.
    for (off, t) in [(0, user), (16, kernel)] {
        let n = u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
        // SAFETY: within the 144 bytes.
        unsafe {
            mem::write(buf + off, 8, n / 10_000_000);
            mem::write(buf + off + 8, 8, n % 10_000_000 / 10);
        }
    }
    // ru_maxrss em KB.
    // SAFETY: within the 144 bytes.
    unsafe { mem::write(buf + 32, 8, memory.PeakWorkingSetSize as u64 / 1024) };
    0
}
