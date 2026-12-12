//! Temporizadores do processo: alarm, setitimer e timer_create. Uma thread do host dispara os
//! sinais; os de CPU (ITIMER_VIRTUAL/PROF) são conferidos de tempos em tempos.

use super::{Info, SIGALRM};
use crate::sys::clock;
use crate::sys::errno::{EAGAIN, EINVAL};
use crate::{mem, threads};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use windows_sys::Win32::Foundation::{FILETIME, HANDLE};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, GetCurrentProcess,
    GetProcessTimes, INFINITE, SetEvent, SetWaitableTimer, TIMER_ALL_ACCESS,
    WaitForMultipleObjects,
};

const SIGVTALRM: u32 = 26;
const SIGPROF: u32 = 27;
const SI_KERNEL: i32 = 128;
const SI_TIMER: i32 = -2;
const SIGEV_SIGNAL: u64 = 0;
const SIGEV_NONE: u64 = 1;
const SIGEV_THREAD_ID: u64 = 4;
const TIMER_ABSTIME: u64 = 1;
/// Identificadores de itimer abaixo dos de timer_create.
const ITIMERS: usize = 3;
const MAX: usize = 64;

#[derive(Clone, Copy)]
struct Alarm {
    /// Relógio do Linux (0 real, 1 monotônico, 2 CPU do processo).
    clock: u64,
    /// Instante em que dispara; None = parado.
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
/// Evento que acorda a thread quando um alarme muda. Fica sinalizado até ela esperar, então
/// nenhuma mudança se perde.
static CHANGED: AtomicUsize = AtomicUsize::new(0);
static THREAD_ALIVE: Mutex<u32> = Mutex::new(0);

fn alarms() -> MutexGuard<'static, Vec<Alarm>> {
    let mut v = ALARMS.lock().expect("mutex de alarmes envenenado");
    if v.is_empty() {
        for (signal, clock) in [(SIGALRM, 1), (SIGVTALRM, 2), (SIGPROF, 2)] {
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

/// No filho do fork os temporizadores não são herdados, e a thread que os servia não existe.
pub fn in_child() {
    alarms().clear();
    *THREAD_ALIVE.lock().expect("mutex de alarmes envenenado") = 0;
}

/// execve: os de timer_create somem; os itimers continuam.
pub fn no_exec() {
    alarms().truncate(ITIMERS);
}

fn now(id: u64) -> Duration {
    if id == 2 || id == 3 {
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut c, mut s, mut k, mut u) = (zero, zero, zero, zero);
        // SAFETY: ponteiros de saída válidos; pseudo-handle do processo.
        unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut s, &mut k, &mut u) };
        let t = |f: FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
        return Duration::from_nanos((t(k) + t(u)) * 100);
    }
    clock(id).unwrap_or_default()
}

fn ensure_thread() {
    let mut alive = THREAD_ALIVE.lock().expect("mutex de alarmes envenenado");
    if *alive == std::process::id() {
        return;
    }
    // SAFETY: evento anônimo de reset automático. No filho do fork o do pai fica para trás.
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
    // SAFETY: temporizador anônimo de alta resolução.
    let clock = unsafe {
        CreateWaitableTimerExW(
            std::ptr::null(),
            std::ptr::null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS,
        )
    };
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
                        value: a.value,
                    };
                    firings.push((info, a.thread));
                }
            }
            if let Some(q) = a.when {
                let missing = q.saturating_sub(now(a.clock));
                // O tempo de CPU anda no ritmo do programa: confere a cada 10 ms.
                let missing = if a.clock >= 2 {
                    missing.min(Duration::from_millis(10))
                } else {
                    missing
                };
                sleep = sleep.min(missing);
            }
        }
        drop(v);
        for (info, thread) in firings {
            match thread.and_then(threads::find) {
                Some(i) => super::send_thread(i, info),
                None => super::send(info),
            }
        }
        drop(port);
        // Espera sem o portão do fork. Intervalos de 100 ns, negativos = relativo.
        let deadline = -((sleep.max(Duration::from_micros(100)).as_nanos() / 100) as i64);
        // SAFETY: handles desta thread.
        unsafe {
            SetWaitableTimer(clock, &deadline, 0, None, std::ptr::null(), 0);
            WaitForMultipleObjects(2, targets.as_ptr(), 0, INFINITE);
        }
    }
}

/// Troca o alarme `id` e devolve (tempo que faltava, intervalo).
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
        // SAFETY: evento criado por `ensure_thread`.
        unsafe { SetEvent(CHANGED.load(SeqCst) as HANDLE) };
    }
    before
}

/// alarm(segundos): devolve os segundos que faltavam do anterior.
pub fn alarm(seconds: u64) -> i64 {
    let new = Duration::from_secs(seconds & 0xFFFF_FFFF);
    let (missing, _) = arm(0, Some((new, Duration::ZERO, false)));
    // Como no Linux: arredonda para o segundo mais próximo, sem zerar um alarme armado.
    let rise = missing.subsec_micros() >= 500_000 || (missing.as_secs() == 0 && !missing.is_zero());
    (missing.as_secs() + u64::from(rise)) as i64
}

/// # Safety
/// `p` aponta para dois pares (segundos, fração) do convidado; `fraction` é a unidade em ns.
unsafe fn read_pair(p: u64, fraction: u64) -> Result<Duration, i64> {
    // SAFETY: garantido por quem chama.
    let (s, f) = unsafe { (mem::read(p, 8) as i64, mem::read(p + 8, 8)) };
    if s < 0 || f >= 1_000_000_000 / fraction {
        return Err(-EINVAL);
    }
    Ok(Duration::new(s as u64, (f * fraction) as u32))
}

/// # Safety
/// `p` aponta para um par (segundos, fração) gravável do convidado.
unsafe fn write_pair(p: u64, d: Duration, fraction: u64) {
    // SAFETY: garantido por quem chama.
    unsafe {
        mem::write(p, 8, d.as_secs());
        mem::write(p + 8, 8, u64::from(d.subsec_nanos()) / fraction);
    }
}

/// struct itimerval/itimerspec: (intervalo, valor).
fn write(p: u64, (missing, interval): (Duration, Duration), fraction: u64) {
    if p != 0 {
        // SAFETY: struct de 32 bytes do convidado.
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
        // SAFETY: struct itimerval do convidado.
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
        // SAFETY: struct sigevent do convidado.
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
    // SAFETY: timer_t do kernel é um int.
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
    // SAFETY: struct itimerspec do convidado.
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
