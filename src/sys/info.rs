//! Informações e controle do sistema: statfs, sysinfo, CPUs, prioridade, espera e identidade.

use super::errno::{EFAULT, EINTR, EINVAL, ENOENT, ESRCH};
use super::fs::guest_path;
use super::proc::getpid;
use crate::files::{self, ops};
use crate::mem;
use crate::tree;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::SystemInformation::{
    GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows_sys::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess,
    GetProcessAffinityMask, GetProcessTimes, HIGH_PRIORITY_CLASS, IDLE_PRIORITY_CLASS,
    NORMAL_PRIORITY_CLASS, SetPriorityClass,
};

const PAGE: u64 = 4096;
const TMPFS_MAGIC: u64 = 0x0102_1994;
const NTFS_MAGIC: u64 = 0x5346_544e;
const PROC_MAGIC: u64 = 0x9fa0;
const TIMER_ABSTIME: u64 = 1;
const PRIO_PROCESS: u64 = 0;

fn memory() -> MEMORYSTATUSEX {
    let mut m = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        // SAFETY: estrutura só de inteiros.
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: dwLength correto; a chamada só preenche a estrutura.
    unsafe { GlobalMemoryStatusEx(&mut m) };
    m
}

/// Preenche struct statfs (120 bytes) para um caminho já resolvido.
fn write_statfs(guest: &str, buf: u64) -> i64 {
    if buf == 0 {
        return -EFAULT;
    }
    let em_ram = files::tmpfs_prefixes().iter().any(|p| {
        guest == p
            || (guest.starts_with(p.as_str()) && guest.as_bytes().get(p.len()) == Some(&b'/'))
    });
    let (kind, total, free_slot) = if guest == "/proc" || guest.starts_with("/proc/") {
        (PROC_MAGIC, 0, 0)
    } else if em_ram {
        // Como no tmpfs do Linux: metade da memória física.
        let m = memory();
        let total = m.ullTotalPhys / 2;
        (TMPFS_MAGIC, total, total.min(m.ullAvailPhys))
    } else {
        let root: Vec<u16> = files::guest_root_host()
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain([0])
            .collect();
        let (mut available, mut total, mut free_slot) = (0u64, 0u64, 0u64);
        // SAFETY: caminho terminado em zero e três saídas válidas.
        let ok = unsafe {
            GetDiskFreeSpaceExW(root.as_ptr(), &mut available, &mut total, &mut free_slot)
        };
        if ok == 0 {
            return -ENOENT;
        }
        (NTFS_MAGIC, total, available)
    };
    // SAFETY: struct statfs de 120 bytes no convidado.
    unsafe { mem::slice_mut(buf, 120) }.fill(0);
    let fields = [
        (0, kind),
        (8, PAGE),
        (16, total / PAGE),
        (24, free_slot / PAGE),
        (32, free_slot / PAGE),
        (64, 255), // f_namelen
        (72, PAGE),
    ];
    for (off, v) in fields {
        // SAFETY: dentro dos 120 bytes.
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
    // SAFETY: struct sysinfo de 112 bytes no convidado.
    unsafe { mem::slice_mut(buf, 112) }.fill(0);
    // SAFETY: GetTickCount64 não tem pré-condições.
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
        // SAFETY: dentro dos 112 bytes.
        unsafe { mem::write(buf + off, size, v) };
    }
    0
}

fn is_this(pid: u64) -> bool {
    pid == 0 || pid as i64 == getpid()
}

fn process_mask() -> u64 {
    let (mut process, mut system) = (0usize, 0usize);
    // SAFETY: pseudo-handle do processo atual e duas saídas válidas.
    unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) };
    process.max(1) as u64
}

pub fn sched_getaffinity(pid: u64, size: u64, mask: u64) -> i64 {
    if !is_this(pid) {
        return -ESRCH;
    }
    if size < 8 || !size.is_multiple_of(8) {
        return -EINVAL;
    }
    if mask == 0 {
        return -EFAULT;
    }
    // SAFETY: mask tem pelo menos 8 bytes.
    unsafe { mem::write(mask, 8, process_mask()) };
    8
}

/// Valor nice do convidado (-20..19).
static NICE: AtomicI32 = AtomicI32::new(0);

/// setpriority: guarda o nice e aplica a classe de prioridade correspondente no Windows.
pub fn setpriority(which: u64, who: u64, prio: u64) -> i64 {
    if which != PRIO_PROCESS {
        return -EINVAL;
    }
    if !is_this(who) {
        return -ESRCH;
    }
    let nice = (prio as i32).clamp(-20, 19);
    NICE.store(nice, Ordering::Relaxed);
    let class = match nice {
        ..=-11 => HIGH_PRIORITY_CLASS,
        -10..=-1 => ABOVE_NORMAL_PRIORITY_CLASS,
        0 => NORMAL_PRIORITY_CLASS,
        1..=14 => BELOW_NORMAL_PRIORITY_CLASS,
        _ => IDLE_PRIORITY_CLASS,
    };
    // SAFETY: pseudo-handle do processo atual.
    unsafe { SetPriorityClass(GetCurrentProcess(), class) };
    0
}

/// getpriority: o kernel devolve 20 - nice.
pub fn getpriority(which: u64, who: u64) -> i64 {
    if which != PRIO_PROCESS {
        return -EINVAL;
    }
    if !is_this(who) {
        return -ESRCH;
    }
    i64::from(20 - NICE.load(Ordering::Relaxed))
}

fn read_duration(addr: u64) -> Result<Duration, i64> {
    if addr == 0 {
        return Err(-EFAULT);
    }
    // SAFETY: struct timespec de 16 bytes.
    let (seg, nano) = unsafe { (mem::read(addr, 8) as i64, mem::read(addr + 8, 8) as i64) };
    if seg < 0 || !(0..1_000_000_000).contains(&nano) {
        return Err(-EINVAL);
    }
    Ok(Duration::new(seg as u64, nano as u32))
}

pub fn nanosleep(req: u64, rest: u64) -> i64 {
    clock_nanosleep(1, 0, req, rest)
}

/// clock_nanosleep. Um sinal com handler interrompe a espera; sem TIMER_ABSTIME, o que faltava
/// vai para `rest`.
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
                // SAFETY: timespec do convidado.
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

/// getpgrp e getpgid (pid 0 = este).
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

/// syslog(type, buf, len): o loader não tem log de kernel.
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

/// getrusage: tempos de CPU e pico de memória do processo (ele tem uma thread só e nenhum filho).
pub fn getrusage(who: u64, buf: u64) -> i64 {
    const CHILDREN: i32 = -1;
    let who = who as i32;
    if !(CHILDREN..=1).contains(&who) {
        return -EINVAL;
    }
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: struct rusage de 144 bytes no convidado.
    unsafe { mem::slice_mut(buf, 144) }.fill(0);
    if who == CHILDREN {
        return 0;
    }
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut left, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: pseudo-handle do processo atual e quatro saídas válidas.
    unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut left,
            &mut kernel,
            &mut user,
        )
    };
    // SAFETY: estrutura só de inteiros.
    let mut memory: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    memory.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: cb correto; a chamada só preenche a estrutura.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut memory, memory.cb) };
    // FILETIME conta intervalos de 100 ns.
    for (off, t) in [(0, user), (16, kernel)] {
        let n = u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
        // SAFETY: dentro dos 144 bytes.
        unsafe {
            mem::write(buf + off, 8, n / 10_000_000);
            mem::write(buf + off + 8, 8, n % 10_000_000 / 10);
        }
    }
    // ru_maxrss em KB.
    // SAFETY: dentro dos 144 bytes.
    unsafe { mem::write(buf + 32, 8, memory.PeakWorkingSetSize as u64 / 1024) };
    0
}
