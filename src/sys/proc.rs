//! Process/thread syscalls and the minimum terminal support musl requires.

use super::errno::{EFAULT, EINVAL, EPERM};
use crate::fsemu;
use crate::mem;
use std::cell::Cell;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

use crate::procfs;
use crate::threads;
use std::time::Duration;
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetProcessTimes, GetThreadTimes, INFINITE, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

const ARCH_SET_FS: u64 = 0x1002;
const ARCH_GET_FS: u64 = 0x1003;

thread_local! {
    static SLACK: Cell<u64> = const { Cell::new(DEFAULT_SLACK) };
    /// `personality(2)`: of the thread, which its children and its new programs take.
    static PERSONALITY: Cell<u32> = const { Cell::new(0) };
}
/// That of the first thread, for `/proc/<pid>/personality`.
static OF_THE_PROCESS: AtomicU32 = AtomicU32::new(0);
const ADDR_NO_RANDOMIZE: u32 = 0x4_0000;
const UNAME26: u32 = 0x2_0000;
const READ_IMPLIES_EXEC: u32 = 0x40_0000;
const STICKY_TIMEOUTS: u32 = 0x400_0000;
/// The execution domain, in the low byte.
const PER_MASK: u32 = 0xff;
const PER_LINUX32: u32 = 8;

/// `personality(persona)`: the one it had; all ones only asks.
pub fn personality(new: u64) -> i64 {
    let old = PERSONALITY.get();
    if new as u32 != u32::MAX {
        set_personality(new as u32);
    }
    i64::from(old)
}

/// For a new thread, that of its maker.
pub fn set_personality(new: u32) {
    PERSONALITY.set(new);
    if i64::from(threads::gettid()) == getpid() {
        OF_THE_PROCESS.store(new, Relaxed);
    }
}

pub fn own_personality() -> u32 {
    PERSONALITY.get()
}

pub fn personality_text() -> String {
    format!("{:08x}\n", OF_THE_PROCESS.load(Relaxed))
}

/// A new 64-bit program does not keep `READ_IMPLIES_EXEC` (`set_personality_64bit`).
pub fn personality_in_exec() {
    PERSONALITY.set(PERSONALITY.get() & !READ_IMPLIES_EXEC);
    personality_of_the_leader();
}

/// The thread that calls is now the first of its process: it forked or did `execve`.
pub fn personality_of_the_leader() {
    OF_THE_PROCESS.store(PERSONALITY.get(), Relaxed);
}

/// `execve` puts the program at addresses that do not change between runs.
pub fn fixed_addresses() -> bool {
    PERSONALITY.get() & ADDR_NO_RANDOMIZE != 0
}

/// The timeout of `select` and `ppoll` stays as the program wrote it.
pub fn sticky_timeouts() -> bool {
    PERSONALITY.get() & STICKY_TIMEOUTS != 0
}

/// The protection `mmap` and `mprotect` were asked for, with what the personality adds.
pub fn protection(prot: u64) -> u64 {
    const PROT_READ: u64 = 1;
    const PROT_EXEC: u64 = 4;
    if prot & PROT_READ != 0 && PERSONALITY.get() & READ_IMPLIES_EXEC != 0 {
        prot | PROT_EXEC
    } else {
        prot
    }
}

/// The release a program that knows no version past 2.6 is told (`override_release`).
fn release() -> String {
    let release = super::KERNEL_RELEASE;
    if PERSONALITY.get() & UNAME26 == 0 {
        return release.to_string();
    }
    let minor: u32 = (release.split('.').nth(1))
        .and_then(|p| p.parse().ok())
        .unwrap_or(0);
    // What comes after `x.y.z`.
    let rest = release.find(|c: char| !c.is_ascii_digit() && c != '.');
    format!("2.6.{}{}", minor + 60, rest.map_or("", |i| &release[i..]))
}
const DEFAULT_SLACK: u64 = 50_000;

/// `PR_SET_PDEATHSIG`: the signal (low half) and the process that asked (high half). A forked
/// child finds its parent's pid there, so it starts without one.
static PDEATH: AtomicU64 = AtomicU64::new(0);

fn pdeath_signal() -> u32 {
    let v = PDEATH.load(Relaxed);
    if v >> 32 == u64::from(std::process::id()) {
        v as u32
    } else {
        0
    }
}

/// The credentials changed: the parent's end no longer sends a signal (`commit_creds`).
pub fn forget_parent() {
    PDEATH.fetch_and(!u64::from(u32::MAX), Relaxed);
}

/// Asks for `signal` when the parent ends (0 cancels): a thread waits for the parent process,
/// however it ends.
fn set_pdeath_signal(signal: u64) -> i64 {
    if signal > 64 {
        return -EINVAL;
    }
    let me = std::process::id();
    let watching = PDEATH.swap(u64::from(me) << 32 | signal, Relaxed) >> 32 == u64::from(me);
    if signal == 0 || watching {
        return 0;
    }
    let Some(parent) = crate::tree::parent(me) else {
        return 0;
    };
    // SAFETY: opens only to wait; closed by the thread.
    let h = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, parent) } as usize;
    if h == 0 {
        return 0;
    }
    let _ = std::thread::Builder::new()
        .stack_size(64 << 10)
        .spawn(move || {
            // SAFETY: handle exclusive to this thread.
            unsafe {
                WaitForSingleObject(h as HANDLE, INFINITE);
                CloseHandle(h as HANDLE);
            }
            let signal = pdeath_signal();
            if signal != 0 {
                let _p = threads::port_host();
                crate::tree::send_signal(me, crate::signals::Info::new(signal, 0, parent));
            }
        });
    0
}

/// prctl(option, arg): thread name; PR_SET_VMA (region names) is accepted with no effect.
pub fn prctl(option: u64, arg: u64, arg3: u64) -> i64 {
    const PR_SET_PDEATHSIG: u64 = 1;
    const PR_GET_PDEATHSIG: u64 = 2;
    const PR_GET_DUMPABLE: u64 = 3;
    const PR_SET_DUMPABLE: u64 = 4;
    const PR_SET_NAME: u64 = 15;
    const PR_GET_NAME: u64 = 16;
    const PR_SET_CHILD_SUBREAPER: u64 = 36;
    const PR_GET_CHILD_SUBREAPER: u64 = 37;
    const PR_SET_TIMERSLACK: u64 = 29;
    const PR_GET_TIMERSLACK: u64 = 30;
    const PR_SET_VMA: u64 = 0x5356_4d41;
    const PR_SET_PTRACER: u64 = 0x5961_6d61;
    if let Some(r) = crate::caps::prctl(option, arg, arg3) {
        return r;
    }
    match option {
        PR_SET_NAME => {
            // SAFETY: the guest's C string.
            let name = unsafe { mem::slice(arg, 16) };
            threads::set_name_of(threads::gettid(), name);
            0
        }
        PR_GET_NAME => {
            // SAFETY: 16-byte buffer of the guest.
            unsafe { mem::slice_mut(arg, 16) }
                .copy_from_slice(&threads::name_of(threads::gettid()));
            0
        }
        PR_SET_VMA => 0,
        PR_SET_PTRACER => crate::ptrace::set_tracer(arg),
        // Nanoseconds by which the thread's waits may be joined; Windows decides that.
        PR_SET_TIMERSLACK => {
            let slack = if arg == 0 { DEFAULT_SLACK } else { arg };
            SLACK.set(slack);
            0
        }
        PR_GET_TIMERSLACK => SLACK.get() as i64,
        PR_SET_CHILD_SUBREAPER => {
            crate::tree::set_subreaper(arg != 0);
            0
        }
        PR_GET_CHILD_SUBREAPER => {
            // SAFETY: the guest's int.
            unsafe { mem::write(arg, 4, u64::from(crate::tree::is_subreaper())) };
            0
        }
        PR_SET_PDEATHSIG => set_pdeath_signal(arg),
        PR_GET_PDEATHSIG => {
            // SAFETY: the guest's int.
            unsafe { mem::write(arg, 4, u64::from(pdeath_signal())) };
            0
        }
        // There are no core dumps to control; only the flag is kept.
        PR_GET_DUMPABLE => i64::from(crate::ptrace::dumpable()),
        PR_SET_DUMPABLE => crate::ptrace::set_dumpable(arg),
        _ => -EINVAL,
    }
}

/// getrlimit(resource, rlim): writes {cur, max} to the guest.
pub fn getrlimit(resource: u64, buf: u64) -> i64 {
    if buf == 0 {
        return -EFAULT;
    }
    if resource >= 16 {
        return -EINVAL;
    }
    let (cur, max) = crate::limits::rlimit(resource);
    // SAFETY: buf points to a 16-byte struct rlimit in the guest.
    let dst = unsafe { mem::slice_mut(buf, 16) };
    dst[0..8].copy_from_slice(&cur.to_le_bytes());
    dst[8..16].copy_from_slice(&max.to_le_bytes());
    0
}

/// setrlimit(resource, rlim): only root raises the hard limit.
pub fn setrlimit(resource: u64, buf: u64) -> i64 {
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: buf points to a 16-byte struct rlimit in the guest.
    let src = unsafe { mem::slice_mut(buf, 16) };
    let soft = u64::from_le_bytes(src[0..8].try_into().expect("8 bytes"));
    let hard = u64::from_le_bytes(src[8..16].try_into().expect("8 bytes"));
    match crate::limits::set_rlimit(resource, soft, hard, crate::cred::root()) {
        Ok(()) => 0,
        Err(e) => -e,
    }
}

/// prlimit64(pid, resource, new, old): the limits of this process (pid 0 or its own).
pub fn prlimit64(resource: u64, new: u64, old: u64) -> i64 {
    if resource >= 16 {
        return -EINVAL;
    }
    if old != 0 {
        let r = getrlimit(resource, old);
        if r != 0 {
            return r;
        }
    }
    if new != 0 {
        return setrlimit(resource, new);
    }
    0
}

pub fn getpid() -> i64 {
    i64::from(crate::tree::my())
}

/// Real parent (see `procfs::ppid`): the process's parent on Windows, or 1 if it has already exited.
pub fn getppid() -> i64 {
    i64::from(procfs::ppid())
}

/// uname(buf): struct utsname with 6 fields of 65 bytes. Fixed guest identity.
pub fn uname(buf: u64) -> i64 {
    const FIELD: usize = 65;
    if buf == 0 {
        return -EFAULT;
    }
    let host = crate::sysv::uts(false);
    let domain = crate::sysv::uts(true);
    let release = release();
    let machine = if PERSONALITY.get() & PER_MASK == PER_LINUX32 {
        "i686"
    } else {
        "x86_64"
    };
    let fields = [
        "Linux",
        host.as_str(),
        release.as_str(),
        super::KERNEL_VERSION,
        machine,
        domain.as_str(),
    ];
    // SAFETY: buf points to a struct utsname of 6 * 65 bytes in the guest.
    let dst = unsafe { mem::slice_mut(buf, FIELD * fields.len()) };
    dst.fill(0);
    for (i, f) in fields.iter().enumerate() {
        dst[i * FIELD..i * FIELD + f.len()].copy_from_slice(f.as_bytes());
    }
    0
}

/// Wall-clock time.
fn now() -> Duration {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
}

fn from_times(parts: [FILETIME; 2]) -> Duration {
    let hundred_ns = parts
        .iter()
        .map(|f| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime))
        .sum::<u64>();
    Duration::from_nanos(hundred_ns * 100)
}

/// Value of clock `clk`; `None` if it does not exist.
pub fn clock(clk: u64) -> Option<Duration> {
    match clk {
        // REALTIME and REALTIME_COARSE, REALTIME_ALARM, TAI.
        0 | 5 | 8 | 11 => Some(now()),
        // MONOTONIC, RAW, COARSE, BOOTTIME and BOOTTIME_ALARM: counter since boot, which does not
        // go backwards when the time is adjusted.
        1 | 4 | 6 | 7 | 9 => {
            let (mut v, mut f) = (0i64, 0i64);
            // SAFETY: valid output pointers.
            unsafe {
                QueryPerformanceCounter(&mut v);
                QueryPerformanceFrequency(&mut f);
            }
            let (v, f) = (v as u64, f.max(1) as u64);
            Some(Duration::new(v / f, ((v % f) * 1_000_000_000 / f) as u32))
        }
        // Process and thread CPU.
        2 | 3 => {
            let mut t = [FILETIME::default(); 4];
            let [a, b, c, d] = &mut t;
            // SAFETY: pseudo-handle of the process or thread itself; valid pointers.
            unsafe {
                if clk == 2 {
                    GetProcessTimes(GetCurrentProcess(), a, b, c, d);
                } else {
                    GetThreadTimes(GetCurrentThread(), a, b, c, d);
                }
            }
            Some(from_times([t[2], t[3]]))
        }
        _ => cpu_clock(clk as u32),
    }
}

/// The CPU clock of a process or thread by its number (`clock_getcpuclockid`,
/// `pthread_getcpuclockid`): `!id << 3`, 4 for a thread, and which time it counts.
fn cpu_clock(clk: u32) -> Option<Duration> {
    let id = !((clk as i32 >> 3) as u32);
    // The kernel's own ids are the positive ones; 3 is a descriptor.
    if clk as i32 >= 0 || clk & 3 == 3 {
        return None;
    }
    let mut t = [FILETIME::default(); 4];
    let [a, b, c, d] = &mut t;
    let known = if clk & 4 != 0 {
        let i = threads::entry(u64::from(id))?;
        // SAFETY: handle of a live thread (a closed one only makes the call fail); valid pointers.
        unsafe { GetThreadTimes(threads::handle_at(i), a, b, c, d) }
    } else {
        let real = if id == 0 {
            std::process::id()
        } else {
            crate::tree::real(id)?
        };
        // SAFETY: opened only to query, closed right after; valid pointers.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, real);
            let known = GetProcessTimes(h, a, b, c, d);
            CloseHandle(h);
            known
        }
    };
    // Kernel and user; the user's alone is CPUCLOCK_VIRT.
    let kernel = if clk & 3 == 1 {
        FILETIME::default()
    } else {
        t[2]
    };
    (known != 0).then_some(from_times([kernel, t[3]]))
}

/// # Safety
/// `ts` points to a 16-byte struct timespec in the guest.
unsafe fn write_time(ts: u64, d: Duration) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        mem::write(ts, 8, d.as_secs());
        mem::write(ts + 8, 8, u64::from(d.subsec_nanos()));
    }
}

/// clock_gettime(clk, timespec): writes { tv_sec, tv_nsec } into 16 bytes.
pub fn clock_gettime(clk: u64, ts: u64) -> i64 {
    let Some(d) = clock(clk) else {
        return -EINVAL;
    };
    if ts == 0 {
        return -EFAULT;
    }
    // SAFETY: the guest's timespec.
    unsafe { write_time(ts, d) };
    0
}

/// clock_getres(clk, timespec): the time clocks have 100 ns; the CPU ones, the scheduler tick.
pub fn clock_getres(clk: u64, ts: u64) -> i64 {
    if clock(clk).is_none() {
        return -EINVAL;
    }
    if ts != 0 {
        let res = if (matches!(clk, 2 | 3 | 5 | 6) || (clk as i32) < 0) {
            Duration::from_micros(15_625)
        } else {
            Duration::from_nanos(100)
        };
        // SAFETY: the guest's timespec.
        unsafe { write_time(ts, res) };
    }
    0
}

/// gettimeofday(tv, tz): writes { tv_sec, tv_usec }; tz is ignored.
/// time(2): seconds since the epoch, also stored in `out` if given.
pub fn time(out: u64) -> i64 {
    let secs = now().as_secs();
    if out != 0 {
        // SAFETY: the guest's time_t.
        unsafe { mem::write(out, 8, secs) };
    }
    secs as i64
}

pub fn gettimeofday(tv: u64) -> i64 {
    if tv == 0 {
        return 0;
    }
    let d = now();
    // SAFETY: tv points to a 16-byte struct timeval in the guest.
    unsafe {
        mem::write(tv, 8, d.as_secs());
        mem::write(tv + 8, 8, u64::from(d.subsec_micros()));
    }
    0
}

pub fn arch_prctl(code: u64, addr: u64) -> i64 {
    match code {
        ARCH_SET_FS => {
            // Linux refuses an address outside user space.
            if addr >= 0x0000_7FFF_FFFF_F000 {
                return -EPERM;
            }
            fsemu::set_base(addr);
            0
        }
        ARCH_GET_FS => {
            // SAFETY: addr is a guest out-pointer to a u64.
            unsafe { mem::write(addr, 8, fsemu::base()) };
            0
        }
        _ => -EINVAL,
    }
}

/// getrandom(buf, len, flags): random bytes from the system. The flags are ignored.
pub fn getrandom(buf: u64, len: u64, flags: u64) -> i64 {
    // GRND_NONBLOCK, GRND_RANDOM and GRND_INSECURE; the last two do not go together.
    if flags > 7 || flags & 6 == 6 {
        return -EINVAL;
    }
    if len == 0 {
        return 0;
    }
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: buf/len come from the guest, which must pass a writable range.
    let dst = unsafe { mem::slice_mut(buf, len as usize) };
    super::random(dst);
    len as i64
}
