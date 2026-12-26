//! Guest signals: dispositions, mask, pending and waiting. Frame assembly and the return
//! from the handler live in `delivery`; timers in `clocks`; between processes, in `tree`.

pub mod clocks;
pub mod delivery;

use crate::ptrace::tracee as ptrace;
use crate::sys::errno::{
    EAGAIN, EINTR, EINVAL, EPERM, ERESTART_RESTARTBLOCK, ERESTARTNOHAND, ESRCH,
};
use crate::sys::sched;
use crate::{limits, mem, process, threads, tree};
use std::cell::Cell;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, SetWaitableTimer,
    TIMER_ALL_ACCESS, WaitForMultipleObjects, WaitForSingleObject,
};

pub const SIGHUP: u32 = 1;
pub const SIGINT: u32 = 2;
pub const SIGQUIT: u32 = 3;
pub const SIGILL: u32 = 4;
pub const SIGTRAP: u32 = 5;
pub const SIGBUS: u32 = 7;
pub const SIGFPE: u32 = 8;
pub const SIGKILL: u32 = 9;
pub const SIGSEGV: u32 = 11;
pub const SIGPIPE: u32 = 13;
pub const SIGABRT: u32 = 6;
pub const SIGALRM: u32 = 14;
pub const SIGTERM: u32 = 15;
pub const SIGCHLD: u32 = 17;
pub const SIGCONT: u32 = 18;
pub const SIGSTOP: u32 = 19;
const SIGTSTP: u32 = 20;
const SIGTTIN: u32 = 21;
const SIGTTOU: u32 = 22;
const SIGURG: u32 = 23;
pub const SIGWINCH: u32 = 28;
const MAX: u64 = 64;
/// From here on signals are queued, one per send.
const TIME_REAL: u32 = 32;
const SI_USER: i32 = 0;
const SI_TIMER: i32 = -2;
const SI_TKILL: i32 = -6;
const RLIMIT_SIGPENDING: u64 = 11;

const SIG_DFL: u64 = 0;
const SIG_IGN: u64 = 1;
const SA_NOCLDSTOP: u64 = 1;
const SA_ONSTACK: u64 = 0x0800_0000;
const SA_RESTART: u64 = 0x1000_0000;
const SA_NODEFER: u64 = 0x4000_0000;
const SA_RESETHAND: u64 = 0x8000_0000;

const SIG_BLOCK: u64 = 0;
const SIG_UNBLOCK: u64 = 1;
const SIG_SETMASK: u64 = 2;

/// The kernel's struct sigaction: handler, flags, restorer, mask.
type Action = [u64; 4];

/// What goes in the siginfo_t.
#[derive(Clone, Copy)]
pub struct Info {
    pub signal: u32,
    pub code: i32,
    /// Sender (or timer id).
    pub pid: u32,
    /// The sender as the guest knows it, when it may not be there to ask later (0: ask).
    pub virt: u32,
    /// si_value, si_status or the fault address.
    pub value: u64,
}

impl Info {
    pub fn new(signal: u32, code: i32, pid: u32) -> Info {
        Info {
            signal,
            code,
            pid,
            virt: 0,
            value: 0,
        }
    }

    pub fn bytes(&self) -> [u8; 128] {
        let mut b = [0u8; 128];
        b[..4].copy_from_slice(&self.signal.to_le_bytes());
        b[8..12].copy_from_slice(&self.code.to_le_bytes());
        let fail =
            matches!(self.signal, SIGILL | SIGTRAP | SIGBUS | SIGFPE | SIGSEGV) && self.code > 0;
        if fail {
            b[16..24].copy_from_slice(&self.value.to_le_bytes());
        } else {
            // The timer id (SI_TIMER, -2) is not a pid.
            let id = if self.code == -2 {
                self.pid
            } else if self.virt != 0 {
                self.virt
            } else {
                tree::virt(self.pid)
            };
            b[16..20].copy_from_slice(&id.to_le_bytes());
            b[24..32].copy_from_slice(&self.value.to_le_bytes());
        }
        b
    }
}

struct Pending {
    /// Only this thread (index in `threads`), or the process.
    target: Option<usize>,
    info: Info,
}

static ACTIONS: Mutex<[Action; 65]> = Mutex::new([[0; 4]; 65]);
static QUEUE: Mutex<Vec<Pending>> = Mutex::new(Vec::new());

thread_local! {
    /// The thread's mask.
    static BLOCKED: Cell<u64> = const { Cell::new(0) };
    /// Mask to restore after delivery (sigsuspend, ppoll and the like).
    static PREVIOUS: Cell<Option<u64>> = const { Cell::new(None) };
    /// Number of the last interrupted syscall, to restart it.
    static INTERRUPTED: Cell<u64> = const { Cell::new(0) };
    /// When the wait that a signal cut last was to end, and the system call it was, for
    /// `restart_syscall`; then whether that one is running.
    static CUT: Cell<(Option<Instant>, u64, [u64; 6])> = const { Cell::new((None, 0, [0; 6])) };
    static RESUMING: Cell<bool> = const { Cell::new(false) };
    /// The thread's wait timer (0 = not created yet).
    static CLOCK: Cell<usize> = const { Cell::new(0) };
}

pub fn mask() -> u64 {
    BLOCKED.get()
}

pub fn define_mask(m: u64) {
    let m = blockable(m);
    BLOCKED.set(m);
    threads::public_mask(m);
}

pub fn mask_previous() -> Option<u64> {
    PREVIOUS.take()
}

/// What a wait cut by a signal answers. A handler is about to run, except that a tracer may drop the
/// signal, or stopped the thread for something else: the wait goes on then.
pub fn cut() -> i64 {
    if ptrace::active() && ptrace::me() {
        -ERESTARTNOHAND
    } else {
        -EINTR
    }
}

/// The same for one that was to last until `end`, which it keeps.
pub fn cut_until(end: Option<Instant>) -> i64 {
    if ptrace::active() && ptrace::me() {
        CUT.set((end, 0, [0; 6]));
        -ERESTART_RESTARTBLOCK
    } else {
        -EINTR
    }
}

/// The end of the wait that goes on, if this is one, instead of what its arguments say.
pub fn resumes() -> Option<Instant> {
    if RESUMING.take() { CUT.get().0 } else { None }
}

/// The system call `nr` answered as [`cut_until`] says.
pub fn hold(nr: u64, a: [u64; 6]) {
    CUT.set((CUT.get().0, nr, a));
}

/// restart_syscall: `run` does the system call that was cut.
pub fn restart(run: impl FnOnce(u64, [u64; 6]) -> i64) -> i64 {
    let (_, nr, a) = CUT.get();
    if nr == 0 {
        return -EINTR;
    }
    RESUMING.set(true);
    let r = run(nr, a);
    RESUMING.set(false);
    if r == -ERESTART_RESTARTBLOCK {
        hold(nr, a);
    } else {
        CUT.set((None, 0, [0; 6]));
    }
    r
}

pub fn interrupted(nr: u64) {
    INTERRUPTED.set(nr);
}

pub fn nr_interrupted() -> u64 {
    INTERRUPTED.get()
}

fn bit(signal: u32) -> u64 {
    1 << (signal - 1)
}

/// SIGKILL and SIGSTOP cannot be blocked.
fn blockable(mask: u64) -> u64 {
    mask & !(bit(SIGKILL) | bit(SIGSTOP))
}

fn actions() -> MutexGuard<'static, [Action; 65]> {
    ACTIONS.lock().expect("signal mutex poisoned")
}

fn queue() -> MutexGuard<'static, Vec<Pending>> {
    QUEUE.lock().expect("signal queue poisoned")
}

pub fn action(signal: u32) -> Action {
    actions()[signal as usize]
}

pub fn forget_action(signal: u32) {
    actions()[signal as usize] = [0; 4];
}

/// In a fork's child the inherited timer is the parent's and pending signals do not carry over.
pub fn in_child() {
    CLOCK.set(0);
    queue().clear();
    define_mask(mask());
    clocks::in_child();
}

/// execve: handlers go back to the default; what was ignored stays ignored.
pub fn no_exec() {
    for a in actions().iter_mut() {
        if a[0] != SIG_IGN {
            *a = [0; 4];
        }
    }
    delivery::no_exec();
    clocks::no_exec();
}

/// Queues `info`; false if `RLIMIT_SIGPENDING` refuses it, which the sender is told as `EAGAIN`.
fn enqueue(target: Option<usize>, mut info: Info) -> bool {
    let mut f = queue();
    let mut pending = f
        .iter()
        .filter(|p| p.target == target && p.info.signal == info.signal);
    let repeated = pending.next().is_some();
    if repeated && info.signal < TIME_REAL {
        return true;
    }
    // What the kernel itself sends, and the timers, which took their place when they were made,
    // are not held to it (`__send_signal_locked`).
    let sent = info.code == SI_USER || info.code < 0 && info.code != SI_TIMER;
    if sent && tree::queued_signals() >= limits::rlimit(RLIMIT_SIGPENDING).0 {
        if info.signal >= TIME_REAL && info.code != SI_USER {
            return false;
        }
        // The signal is delivered, without what it carried.
        if repeated {
            return true;
        }
        info = Info::new(info.signal, SI_USER, 0);
    }
    f.push(Pending { target, info });
    tree::set_queued(f.len());
    true
}

/// Queues `info` for thread `target`, without a word to it.
pub fn queue_for(target: usize, info: Info) {
    enqueue(Some(target), info);
}

/// Position of this thread's next pending signal in `serve`: its own before the process's, the lowest
/// number first.
fn position(f: &[Pending], serve: u64) -> Option<usize> {
    let self_pid = threads::index();
    f.iter()
        .enumerate()
        .filter(|(_, p)| p.target.is_none_or(|a| a == self_pid) && serve & bit(p.info.signal) != 0)
        .min_by_key(|(i, p)| (p.target.is_none(), p.info.signal, *i))
        .map(|(i, _)| i)
}

fn remove(serve: u64) -> Option<Info> {
    let mut f = queue();
    let i = position(&f, serve)?;
    let info = f.remove(i).info;
    tree::set_queued(f.len());
    Some(info)
}

/// Takes the next unblocked pending signal.
pub fn next() -> Option<Info> {
    remove(!mask())
}

fn ignored_by_default(signal: u32) -> bool {
    matches!(signal, SIGCHLD | SIGCONT | SIGURG | SIGWINCH)
}

/// Whether `signal` has neither a handler nor SIG_IGN.
pub fn takes_default(signal: u32) -> bool {
    action(signal)[0] == SIG_DFL
}

/// Effect of a signal without a handler.
pub fn without_handler(info: Info, action: u64) {
    match (action, info.signal) {
        (SIG_IGN, _) => {}
        // The init of a PID namespace gets no default action, whoever sent the signal. SIGKILL
        // and SIGSTOP from inside never get here (`tree::shielded`); faults do not come this way.
        (_, s) if !matches!(s, SIGKILL | SIGSTOP) && tree::is_init() => {}
        (_, s) if ignored_by_default(s) => {}
        (_, s @ (SIGSTOP | SIGTSTP | SIGTTIN | SIGTTOU)) => tree::stop(std::process::id(), s),
        (_, s) => {
            ptrace::exits(s);
            process::die_by_signal(s)
        }
    }
}

/// Is there a pending signal from `which` for this thread? (signalfd)
pub fn pending_in(which: u64) -> bool {
    position(&queue(), which).is_some()
}

/// Takes the next pending signal from `which` without running a handler. (signalfd)
pub fn consume(which: u64) -> Option<Info> {
    remove(blockable(which))
}

/// SIGCHLD ignored (or SA_NOCLDWAIT): terminated children do not become zombies.
pub fn collect_alone() -> bool {
    const SA_NOCLDWAIT: u64 = 2;
    let a = action(SIGCHLD);
    a[0] == SIG_IGN || a[1] & SA_NOCLDWAIT != 0
}

/// Is there a signal with a handler to run on this thread? Those without a handler already take effect here.
pub fn delivery() -> bool {
    threads::heeds();
    // A tracer sees every signal, whatever becomes of it.
    if ptrace::active() && ptrace::me() {
        return ptrace::due() || position(&queue(), !mask()).is_some();
    }
    loop {
        let signal = {
            let f = queue();
            match position(&f, !mask()) {
                Some(i) => f[i].info.signal,
                None => return false,
            }
        };
        let a = action(signal)[0];
        if a > SIG_IGN {
            return true;
        }
        if let Some(info) = remove(bit(signal)) {
            without_handler(info, a);
        }
    }
}

fn send_to(target: Option<usize>, info: Info) -> bool {
    let signal = info.signal;
    if signal == 0 || u64::from(signal) > MAX {
        return true;
    }
    let [a, flags, ..] = action(signal);
    if signal == SIGCHLD && matches!(info.code, 4..=6) && flags & SA_NOCLDSTOP != 0 {
        threads::wake_all();
        return true;
    }
    let accepted = match target {
        Some(i) => threads::accept(i, bit(signal)).then_some(i),
        None => threads::choose(bit(signal)),
    };
    if ptrace::active() && signal != SIGKILL {
        // One that stops and one that goes on do not wait together.
        let stops = |s| matches!(s, SIGSTOP | SIGTSTP | SIGTTIN | SIGTTOU);
        if signal == SIGCONT || stops(signal) {
            let undone = |s| {
                if signal == SIGCONT {
                    stops(s)
                } else {
                    s == SIGCONT
                }
            };
            queue().retain(|p| !undone(p.info.signal));
        }
        let queued = enqueue(target, info);
        threads::wake_all();
        if let Some(i) = accepted {
            threads::poke(i);
        }
        return queued;
    }
    match accepted {
        // While the process is stopped only SIGKILL takes effect; the rest waits for SIGCONT.
        _ if threads::halted() && signal != SIGKILL => return enqueue(target, info),
        // With no handler and no blocking the effect is immediate, even if the program is just computing.
        Some(_) if a <= SIG_IGN => {
            without_handler(info, a);
            // Who waits for a child to stop or go on has nothing else to wake it.
            if signal == SIGCHLD {
                threads::wake_all();
            }
        }
        _ => {
            if !enqueue(target, info) {
                return false;
            }
            threads::wake_all();
            if let Some(i) = accepted {
                threads::poke(i);
            }
        }
    }
    true
}

/// The process goes on after a stop: its threads see to what came meanwhile.
pub fn went_on() {
    let waiting: Vec<u32> = queue().iter().map(|p| p.info.signal).collect();
    threads::wake_all();
    for i in (waiting.into_iter()).filter_map(|s| threads::choose(bit(s))) {
        threads::poke(i);
    }
}

/// Sends a signal to this process. Can be called from any thread.
pub fn send(info: Info) -> bool {
    send_to(None, info)
}

/// Sends a signal to a thread of this process.
pub fn send_thread(index: usize, info: Info) -> bool {
    send_to(Some(index), info)
}

/// rt_sigaction(sig, act, oact, sigsetsize).
pub fn rt_sigaction(signal: u64, act: u64, oact: u64) -> i64 {
    if signal == 0 || signal > MAX || (act != 0 && matches!(signal as u32, SIGKILL | SIGSTOP)) {
        return -EINVAL;
    }
    let new: Option<Action> = (act != 0).then(|| {
        // SAFETY: the guest's 32-byte struct sigaction.
        std::array::from_fn(|i| unsafe { mem::read(act + 8 * i as u64, 8) })
    });
    let old = action(signal as u32);
    if oact != 0 {
        for (i, v) in old.into_iter().enumerate() {
            // SAFETY: the guest's 32-byte struct sigaction.
            unsafe { mem::write(oact + 8 * i as u64, 8, v) };
        }
    }
    if let Some(n) = new {
        actions()[signal as usize] = n;
        let s = signal as u32;
        // Starting to ignore a signal discards what was pending.
        if n[0] == SIG_IGN || (n[0] == SIG_DFL && ignored_by_default(s)) {
            let mut f = queue();
            f.retain(|p| p.info.signal != s);
            tree::set_queued(f.len());
        }
    }
    0
}

/// rt_sigprocmask(how, set, oldset).
pub fn rt_sigprocmask(como: u64, set: u64, old: u64) -> i64 {
    let current = mask();
    if set != 0 {
        // SAFETY: the guest's 8-byte sigset_t.
        let m = unsafe { mem::read(set, 8) };
        let new = match como {
            SIG_BLOCK => current | m,
            SIG_UNBLOCK => current & !m,
            SIG_SETMASK => m,
            _ => return -EINVAL,
        };
        define_mask(new);
    }
    if old != 0 {
        // SAFETY: the guest's 8-byte sigset_t.
        unsafe { mem::write(old, 8, current) };
    }
    0
}

/// rt_sigpending(set).
pub fn rt_sigpending(set: u64) -> i64 {
    let self_pid = threads::index();
    let v = queue()
        .iter()
        .filter(|p| p.target.is_none_or(|a| a == self_pid))
        .fold(0, |v, p| v | bit(p.info.signal))
        & mask();
    // SAFETY: the guest's 8-byte sigset_t.
    unsafe { mem::write(set, 8, v) };
    0
}

/// rt_sigsuspend(mask) and pause: wait, with the given mask, for a signal that runs a handler (or
/// kills the process).
pub fn suspend(new: Option<u64>) -> i64 {
    if let Some(p) = new {
        PREVIOUS.set(Some(mask()));
        // SAFETY: the guest's 8-byte sigset_t.
        define_mask(unsafe { mem::read(p, 8) });
    }
    while !delivery() && !threads::dying() {
        let e = threads::event();
        // SAFETY: this thread's event.
        threads::run_blocking(|| unsafe { WaitForSingleObject(e, INFINITE) });
    }
    cut()
}

/// rt_sigtimedwait(set, info, timeout): takes a pending signal from `set` without running a handler.
pub fn rt_sigtimedwait(set: u64, info: u64, deadline: u64) -> i64 {
    // SAFETY: the guest's sigset_t and timespec.
    let (which, deadline) = unsafe {
        (
            blockable(mem::read(set, 8)),
            (deadline != 0).then(|| (mem::read(deadline, 8), mem::read(deadline + 8, 8))),
        )
    };
    let deadline = match deadline {
        Some((s, n)) if (s as i64) < 0 || n >= 1_000_000_000 => return -EINVAL,
        p => p.map(|(s, n)| Duration::new(s, n as u32)),
    };
    let start = Instant::now();
    loop {
        if let Some(i) = remove(which) {
            if info != 0 {
                // SAFETY: the guest's 128-byte siginfo_t.
                unsafe { mem::slice_mut(info, 128) }.copy_from_slice(&i.bytes());
            }
            return i64::from(i.signal);
        }
        if delivery() || threads::dying() {
            return -EINTR;
        }
        let passed = start.elapsed();
        if deadline.is_some_and(|p| passed >= p) {
            return -EAGAIN;
        }
        let step = Duration::from_millis(100);
        sleep(deadline.map_or(step, |p| step.min(p - passed)));
    }
}

/// Sleeps until `how_much`, or less if a signal arrives. Uses a high-resolution timer (the timeout
/// of ordinary Windows waits rounds up to ~16 ms).
pub fn sleep(how_much: Duration) {
    sleep_or(how_much, &[]);
}

/// [`sleep`] that also ends when one of `others` (events) is set.
pub fn sleep_or(how_much: Duration, others: &[HANDLE]) {
    /// Later than a timer of Windows ever is by itself: others had the processor.
    const LATE: Duration = Duration::from_millis(3);
    let r = match CLOCK.get() {
        0 => {
            // SAFETY: anonymous timer.
            let r = unsafe {
                CreateWaitableTimerExW(
                    std::ptr::null(),
                    std::ptr::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS,
                )
            };
            CLOCK.set(r as usize);
            r
        }
        r => r as HANDLE,
    };
    // 100 ns intervals, negative = relative.
    let deadline = -((how_much.as_nanos() / 100).max(1) as i64);
    let e = threads::event();
    let mut targets = [std::ptr::null_mut(); 2 + 2 * crate::bell::BELLS];
    targets[0] = e;
    targets[1] = r;
    let mut count = 2;
    for (slot, &h) in targets[2..].iter_mut().zip(others) {
        *slot = h;
        count += 1;
    }
    threads::run_blocking(|| {
        // SAFETY: this thread's handles.
        unsafe {
            if SetWaitableTimer(r, &deadline, 0, None, std::ptr::null(), 0) != 0 {
                let start = Instant::now();
                let sleep = || {
                    WaitForMultipleObjects(count, targets.as_ptr(), 0, INFINITE);
                };
                match threads::entry(0).filter(|_| threads::crowded()) {
                    Some(i) => sched::wake_first(i, sleep),
                    None => sleep(),
                }
                let late = start.elapsed().saturating_sub(how_much);
                if late >= LATE {
                    threads::crowd(late);
                }
            } else {
                WaitForSingleObject(e, how_much.as_millis().max(1) as u32);
            }
        }
    });
}

/// Runs `f` with the guest's signal mask set to `new` (0 = no swap). If `f` was
/// interrupted, the previous mask only returns after the handler.
pub fn with_mask(new: u64, f: impl FnOnce() -> i64) -> i64 {
    if new == 0 {
        return f();
    }
    let before = mask();
    // SAFETY: the guest's 8-byte sigset_t.
    define_mask(unsafe { mem::read(new, 8) });
    let r = f();
    if matches!(-r, EINTR | ERESTARTNOHAND | ERESTART_RESTARTBLOCK) {
        PREVIOUS.set(Some(before));
    } else {
        define_mask(before);
    }
    r
}

/// kill(pid, signal): a process, a group or all.
pub fn kill(pid: u64, signal: u64) -> i64 {
    if signal > MAX {
        return -EINVAL;
    }
    tree::kill(pid as i32, signal as u32)
}

/// SIGKILL and SIGSTOP of the init to one of its own threads: dropped.
fn own_shielded(signal: u64) -> bool {
    matches!(signal as u32, SIGKILL | SIGSTOP) && tree::is_init()
}

/// tkill and tgkill.
pub fn tkill(tid: u64, signal: u64) -> i64 {
    if signal > MAX {
        return -EINVAL;
    }
    match threads::find(tid as u32) {
        Some(i) => {
            if signal != 0
                && !own_shielded(signal)
                && !send_thread(i, Info::new(signal as u32, SI_TKILL, std::process::id()))
            {
                return -EAGAIN;
            }
            0
        }
        // A pid of another process is its leader thread.
        None => kill(tid, signal),
    }
}

/// The siginfo_t the program built, with signal `signal`.
fn guest_info(signal: u64, address: u64) -> Info {
    // SAFETY: the guest's 128-byte siginfo_t.
    unsafe {
        Info {
            signal: signal as u32,
            code: mem::read(address + 8, 4) as i32,
            pid: std::process::id(),
            virt: 0,
            value: mem::read(address + 24, 8),
        }
    }
}

/// rt_sigqueueinfo and rt_tgsigqueueinfo (`tid` only in the second).
pub fn sigqueue(pid: u64, tid: Option<u64>, signal: u64, address: u64) -> i64 {
    if signal > MAX {
        return -EINVAL;
    }
    let info = guest_info(signal, address);
    // Kernel codes cannot be forged for another process.
    if info.code >= 0 && pid as u32 != tree::my() {
        return -EPERM;
    }
    match tid {
        Some(t) => match threads::find(t as u32) {
            Some(i) => {
                if !own_shielded(signal) && !send_thread(i, info) {
                    return -EAGAIN;
                }
                0
            }
            None => -ESRCH,
        },
        None => tree::guest_signal(pid as u32, info),
    }
}
