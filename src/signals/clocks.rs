//! Process timers: alarm, setitimer and timer_create. A host thread fires the
//! signals; the CPU ones (ITIMER_VIRTUAL/PROF) are checked from time to time.

use super::{Info, SIGALRM};
use crate::sys::clock;
use crate::sys::errno::{EAGAIN, EINVAL};
use crate::{mem, threads};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use windows_sys::Win32::Foundation::{FILETIME, HANDLE};
use windows_sys::Win32::System::Threading::{
    ALL_PROCESSOR_GROUPS, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW,
    CreateWaitableTimerExW, GetActiveProcessorCount, GetCurrentProcess, GetProcessTimes, INFINITE,
    SetEvent, SetWaitableTimer, TIMER_ALL_ACCESS, WaitForMultipleObjects,
};

const SIGVTALRM: u32 = 26;
const SIGPROF: u32 = 27;
const SI_KERNEL: i32 = 128;
const SI_TIMER: i32 = -2;
const SIGEV_SIGNAL: u64 = 0;
const SIGEV_NONE: u64 = 1;
const SIGEV_THREAD_ID: u64 = 4;
const TIMER_ABSTIME: u64 = 1;
/// itimer identifiers below those of timer_create.
const ITIMERS: usize = 3;
/// The clock of ITIMER_VIRTUAL, which has no number for the programs.
const VIRTUAL: u64 = u64::MAX;
const MAX: usize = 64;

#[derive(Clone, Copy)]
struct Alarm {
    /// Linux clock (0 real, 1 monotonic, 2 process CPU).
    clock: u64,
    /// Instant at which it fires; None = stopped.
    when: Option<Duration>,
    interval: Duration,
    signal: u32,
    code: i32,
    value: u64,
    thread: Option<u32>,
    delays: u64,
    used: bool,
}

const EMPTY: Alarm = Alarm {
    clock: 1,
    when: None,
    interval: Duration::ZERO,
    signal: 0,
    code: SI_TIMER,
    value: 0,
    thread: None,
    delays: 0,
    used: false,
};

static ALARMS: Mutex<Vec<Alarm>> = Mutex::new(Vec::new());
/// Event that wakes the thread when an alarm changes. It stays signaled until the thread waits, so
/// no change is lost.
static CHANGED: AtomicUsize = AtomicUsize::new(0);
static THREAD_ALIVE: Mutex<u32> = Mutex::new(0);

fn alarms() -> MutexGuard<'static, Vec<Alarm>> {
    let mut v = ALARMS.lock().expect("alarm mutex poisoned");
    if v.is_empty() {
        for (signal, clock) in [(SIGALRM, 1), (SIGVTALRM, VIRTUAL), (SIGPROF, 2)] {
            v.push(Alarm {
                signal,
                clock,
                code: SI_KERNEL,
                used: true,
                ..EMPTY
            });
        }
    }
    v
}

/// In the fork's child timers are not inherited, and the thread that served them does not exist.
pub fn in_child() {
    alarms().clear();
    *THREAD_ALIVE.lock().expect("alarm mutex poisoned") = 0;
}

/// execve: those from timer_create go away; itimers continue.
pub fn no_exec() {
    alarms().truncate(ITIMERS);
}

fn now(id: u64) -> Duration {
    if id == 2 || id == 3 || id == VIRTUAL {
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut c, mut s, mut k, mut u) = (zero, zero, zero, zero);
        // SAFETY: valid output pointers; pseudo-handle of the process.
        unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut s, &mut k, &mut u) };
        let t = |f: FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
        // ITIMER_VIRTUAL counts only the time in the program, not that in the system.
        let system = if id == VIRTUAL { 0 } else { t(k) };
        return Duration::from_nanos((system + t(u)) * 100);
    }
    clock(id).unwrap_or_default()
}

fn ensure_thread() {
    let mut alive = THREAD_ALIVE.lock().expect("alarm mutex poisoned");
    if *alive == std::process::id() {
        return;
    }
    // SAFETY: anonymous auto-reset event. In the fork's child the parent's is left behind.
    let e = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    CHANGED.store(e as usize, SeqCst);
    let r = std::thread::Builder::new()
        .stack_size(64 << 10)
        .spawn(serve);
    if r.is_ok() {
        *alive = std::process::id();
    }
}

fn serve() {
    // SAFETY: anonymous high-resolution timer.
    let clock = unsafe {
        CreateWaitableTimerExW(
            std::ptr::null(),
            std::ptr::null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS,
        )
    };
    // SAFETY: no preconditions.
    let processors = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) }.max(1);
    let targets = [CHANGED.load(SeqCst) as HANDLE, clock];
    loop {
        let port = threads::port_host();
        let mut v = alarms();
        let mut sleep = Duration::from_secs(60);
        let mut firings = Vec::new();
        for (id, a) in v.iter_mut().enumerate() {
            let Some(when) = a.when else { continue };
            let t = now(a.clock);
            if t >= when {
                a.when = (!a.interval.is_zero()).then(|| {
                    let lost = (t - when).as_nanos() / a.interval.as_nanos().max(1);
                    a.delays = lost as u64;
                    when + a.interval * (lost as u32 + 1)
                });
                if a.signal != 0 {
                    let info = Info {
                        signal: a.signal,
                        code: a.code,
                        pid: id.saturating_sub(ITIMERS) as u32,
                        virt: 0,
                        value: a.value,
                    };
                    firings.push((info, a.thread));
                }
            }
            if let Some(q) = a.when {
                let missing = q.saturating_sub(now(a.clock));
                // CPU time advances by at most one second per second and processor; close to the
                // end, check every 10 ms.
                let missing = if matches!(a.clock, 2 | 3 | 12..) {
                    (missing / processors).max(missing.min(Duration::from_millis(10)))
                } else {
                    missing
                };
                sleep = sleep.min(missing);
            }
        }
        drop(v);
        for (info, thread) in firings {
            match thread.and_then(threads::find) {
                Some(i) => _ = super::send_thread(i, info),
                None => _ = super::send(info),
            }
        }
        drop(port);
        // Waits outside the fork gate. 100 ns intervals, negative = relative.
        let deadline = -((sleep.max(Duration::from_micros(100)).as_nanos() / 100) as i64);
        // SAFETY: this thread's handles.
        unsafe {
            SetWaitableTimer(clock, &deadline, 0, None, std::ptr::null(), 0);
            WaitForMultipleObjects(2, targets.as_ptr(), 0, INFINITE);
        }
    }
}

/// Replaces alarm `id` and returns (time remaining, interval).
fn arm(id: usize, value: Option<(Duration, Duration, bool)>) -> (Duration, Duration) {
    let mut v = alarms();
    let a = &mut v[id];
    let t = now(a.clock);
    let before = (
        a.when.map_or(Duration::ZERO, |q| {
            q.saturating_sub(t).max(Duration::from_micros(1))
        }),
        a.interval,
    );
    if let Some((when, interval, absolute)) = value {
        a.interval = interval;
        a.when = (!when.is_zero()).then(|| if absolute { when } else { t + when });
        a.delays = 0;
        drop(v);
        ensure_thread();
        // SAFETY: event created by `ensure_thread`.
        unsafe { SetEvent(CHANGED.load(SeqCst) as HANDLE) };
    }
    before
}

/// alarm(seconds): returns the seconds remaining on the previous one.
pub fn alarm(seconds: u64) -> i64 {
    let new = Duration::from_secs(seconds & 0xFFFF_FFFF);
    let (missing, _) = arm(0, Some((new, Duration::ZERO, false)));
    // As on Linux: rounds to the nearest second, without zeroing an armed alarm.
    let rise = missing.subsec_micros() >= 500_000 || (missing.as_secs() == 0 && !missing.is_zero());
    (missing.as_secs() + u64::from(rise)) as i64
}

/// # Safety
/// `p` points to two (seconds, fraction) pairs of the guest; `fraction` is the unit in ns.
unsafe fn read_pair(p: u64, fraction: u64) -> Result<Duration, i64> {
    // SAFETY: guaranteed by the caller.
    let (s, f) = unsafe { (mem::read(p, 8) as i64, mem::read(p + 8, 8)) };
    if s < 0 || f >= 1_000_000_000 / fraction {
        return Err(-EINVAL);
    }
    Ok(Duration::new(s as u64, (f * fraction) as u32))
}

/// # Safety
/// `p` points to a writable (seconds, fraction) pair of the guest.
unsafe fn write_pair(p: u64, d: Duration, fraction: u64) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        mem::write(p, 8, d.as_secs());
        mem::write(p + 8, 8, u64::from(d.subsec_nanos()) / fraction);
    }
}

/// struct itimerval/itimerspec: (interval, value).
fn write(p: u64, (missing, interval): (Duration, Duration), fraction: u64) {
    if p != 0 {
        // SAFETY: the guest's 32-byte struct.
        unsafe {
            write_pair(p, interval, fraction);
            write_pair(p + 16, missing, fraction);
        }
    }
}

pub fn setitimer(which: u64, new: u64, old: u64) -> i64 {
    if which >= ITIMERS as u64 {
        return -EINVAL;
    }
    let value = if new == 0 {
        None
    } else {
        // SAFETY: the guest's struct itimerval.
        match unsafe { (read_pair(new + 16, 1000), read_pair(new, 1000)) } {
            (Ok(v), Ok(i)) => Some((v, i, false)),
            _ => return -EINVAL,
        }
    };
    let before = arm(which as usize, value);
    write(old, before, 1000);
    0
}

pub fn getitimer(which: u64, output: u64) -> i64 {
    if which >= ITIMERS as u64 {
        return -EINVAL;
    }
    write(output, arm(which as usize, None), 1000);
    0
}

pub fn timer_create(clock_id: u64, event: u64, output: u64) -> i64 {
    let clock_id = match clock_id {
        0 | 8 => 0,
        1 | 4 | 5 | 6 | 7 | 9 => 1,
        2 | 3 => 2,
        _ => return -EINVAL,
    };
    // struct sigevent: sigev_value, sigev_signo, sigev_notify, tid.
    let (value, signal, kind, tid) = if event == 0 {
        (None, SIGALRM, SIGEV_SIGNAL, 0)
    } else {
        // SAFETY: the guest's struct sigevent.
        unsafe {
            (
                Some(mem::read(event, 8)),
                mem::read(event + 8, 4) as u32,
                mem::read(event + 12, 4),
                mem::read(event + 16, 4) as u32,
            )
        }
    };
    if kind != SIGEV_NONE && !(1..=64).contains(&signal) {
        return -EINVAL;
    }
    let mut v = alarms();
    let id = match (ITIMERS..v.len()).find(|&i| !v[i].used) {
        Some(i) => i,
        None if v.len() < MAX => {
            v.push(EMPTY);
            v.len() - 1
        }
        None => return -EAGAIN,
    };
    v[id] = Alarm {
        clock: clock_id,
        signal: if kind == SIGEV_NONE { 0 } else { signal },
        value: value.unwrap_or((id - ITIMERS) as u64),
        thread: (kind == SIGEV_THREAD_ID).then_some(tid),
        used: true,
        ..EMPTY
    };
    // SAFETY: the kernel's timer_t is an int.
    unsafe { mem::write(output, 4, (id - ITIMERS) as u64) };
    0
}

fn index(id: u64) -> Result<usize, i64> {
    let i = ITIMERS + (id as u32) as usize;
    match alarms().get(i) {
        Some(a) if a.used => Ok(i),
        _ => Err(-EINVAL),
    }
}

pub fn timer_settime(id: u64, flags: u64, new: u64, old: u64) -> i64 {
    let i = match index(id) {
        Ok(i) => i,
        Err(e) => return e,
    };
    // SAFETY: the guest's struct itimerspec.
    let value = match unsafe { (read_pair(new + 16, 1), read_pair(new, 1)) } {
        (Ok(v), Ok(n)) => (v, n, flags & TIMER_ABSTIME != 0),
        _ => return -EINVAL,
    };
    let before = arm(i, Some(value));
    write(old, before, 1);
    0
}

pub fn timer_gettime(id: u64, output: u64) -> i64 {
    match index(id) {
        Ok(i) => {
            write(output, arm(i, None), 1);
            0
        }
        Err(e) => e,
    }
}

pub fn timer_getoverrun(id: u64) -> i64 {
    index(id).map_or_else(|e| e, |i| alarms()[i].delays as i64)
}

pub fn timer_delete(id: u64) -> i64 {
    match index(id) {
        Ok(i) => {
            alarms()[i] = EMPTY;
            0
        }
        Err(e) => e,
    }
}
