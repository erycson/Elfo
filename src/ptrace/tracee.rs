//! The side of the traced thread: it stops in the loader, on its own stack and off the guest's, and
//! waits there for what its tracer wants. The loader's threads of its process go on meanwhile.

use super::frame::{self, ORIG};
use super::table::{self, ASKED, BOUND, CALLS, EMULATE, ENDED, MISSING, REFUSED, STEP, Tracee};
use super::watch;
use super::{
    CALL_ENDS, CALL_STARTS, EVENT_CLONE, EVENT_EXEC, EVENT_EXIT, EVENT_FORK, EVENT_STOP,
    EVENT_VFORK, EVENT_VFORK_DONE, O_EXITKILL, O_TRACECLONE, O_TRACEEXEC, O_TRACEEXIT, O_TRACEFORK,
    O_TRACESYSGOOD, O_TRACEVFORK, O_TRACEVFORKDONE, code, tracer,
};
use crate::signals::{self, Info, SIGCHLD, SIGKILL, SIGSTOP, SIGTRAP};
use crate::{process, sys, threads, tree};
use std::cell::Cell;
use std::collections::BTreeSet;
use std::sync::Mutex;
use std::sync::atomic::{
    AtomicBool, AtomicU32,
    Ordering::{Relaxed, SeqCst},
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT;
use windows_sys::Win32::System::Threading::{
    INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, WaitForMultipleObjects, WaitForSingleObject,
};

/// What a thread has to stop for besides the signals, in the line it has in `threads`.
pub const INTERRUPT: u32 = 1;
/// The process stopped with a signal.
pub const GROUP: u32 = 2;
/// The process goes on after that.
pub const NOTIFY: u32 = 4;

const SI_KERNEL: i32 = 0x80;
const CLD_TRAPPED: i32 = 4;

/// How many threads of this process are traced.
static ACTIVE: AtomicU32 = AtomicU32::new(0);
/// One was, at some time.
static EVER: AtomicBool = AtomicBool::new(false);

/// The tracer of a thread that is traced since it is born, as its maker is.
#[derive(Clone, Copy)]
pub struct Heir {
    tracer: u32,
    by: u32,
    seized: u32,
    options: u32,
}

/// A child being made, by a traced thread: the event its tracer wants of it (0: none).
#[derive(Clone, Copy)]
pub struct Birth {
    event: u32,
    flags: u64,
}

thread_local! {
    /// The number of a system call was given back in place of its result.
    static DEFERRED: Cell<bool> = const { Cell::new(false) };
    /// The event of the entry this thread had last, and which one that was, plus one.
    static BELL: Cell<(usize, u32)> = const { Cell::new((0, 0)) };
    /// What the child this thread is making has of its tracer.
    static HEIR: Cell<Option<Heir>> = const { Cell::new(None) };
    /// The `siginfo_t` the tracer left for the signal being delivered.
    static INFO: Cell<Option<(u32, [u8; 128])>> = const { Cell::new(None) };
}

/// Is a thread of this process traced? The only thing asked where nobody traces.
#[inline]
pub fn active() -> bool {
    ACTIVE.load(Relaxed) != 0
}

/// Was one ever? Places of the program where another code runs may be on its stack since then.
pub fn ever() -> bool {
    EVER.load(Relaxed)
}

/// Does somebody trace the thread that has the line `i` in `threads`?
pub fn traced(i: usize) -> bool {
    active()
        && match threads::tracee_of(i).load(SeqCst) {
            0 => false,
            k => table::at(k as usize - 1).tracer.load(SeqCst) != 0,
        }
}

/// The entry of this thread. One whose tracer is gone is left here.
fn mine() -> Option<&'static Tracee> {
    if !active() || !threads::runs_guest() {
        return None;
    }
    let k = threads::tracee_of(threads::index()).load(SeqCst);
    let e = table::at((k as usize).checked_sub(1)?);
    if e.tracer.load(SeqCst) == 0 {
        unbind(threads::index(), k);
        return None;
    }
    Some(e)
}

/// Is this thread traced?
pub fn me() -> bool {
    mine().is_some()
}

/// The line `i` of `threads` has the entry `k` - 1 no more.
fn unbind(i: usize, k: u32) {
    let line = threads::tracee_of(i);
    if line.compare_exchange(k, 0, SeqCst, SeqCst).is_ok() {
        threads::traps_of(i).store(0, SeqCst);
        ACTIVE.fetch_sub(1, SeqCst);
        table::at(k as usize - 1).release();
    }
}

fn bind(i: usize, k: usize) {
    threads::traps_of(i).store(0, SeqCst);
    threads::tracee_of(i).store(k as u32 + 1, SeqCst);
    EVER.store(true, SeqCst);
    ACTIVE.fetch_add(1, SeqCst);
    let e = table::at(k);
    e.state.store(BOUND, SeqCst);
    watch(e.tracer.load(SeqCst));
}

/// Sees to what the tracers asked of the threads of this process. In a thread of the loader.
pub fn look() {
    static LOOKING: Mutex<()> = Mutex::new(());
    let me = std::process::id();
    let mut all = table::all().iter().enumerate();
    if all.len() == 0 || !all.any(|(_, e)| e.real.load(SeqCst) == me) {
        return;
    }
    let _one = LOOKING.lock().expect("tracing mutex poisoned");
    for (k, e) in table::all().iter().enumerate() {
        if e.real.load(SeqCst) != me || e.ended.load(SeqCst) != 0 {
            continue;
        }
        let tid = e.tid.load(SeqCst);
        if e.state.load(SeqCst) == ASKED && tid != u32::MAX {
            accept(k, e, tid);
        }
        if e.interrupt.swap(0, SeqCst) != 0
            && let Some(i) = threads::find(tid)
        {
            trap(i, INTERRUPT);
        }
    }
}

/// `PTRACE_ATTACH` and `PTRACE_SEIZE` of a thread of this process.
fn accept(k: usize, e: &Tracee, tid: u32) {
    let Some(i) = threads::find(tid) else {
        e.state.store(MISSING, SeqCst);
        return;
    };
    let old = threads::tracee_of(i).load(SeqCst);
    if old != 0 {
        if table::at(old as usize - 1).tracer.load(SeqCst) != 0 {
            e.state.store(REFUSED, SeqCst);
            return;
        }
        unbind(i, old);
    }
    if !e.seized() {
        signals::queue_for(i, Info::new(SIGSTOP, SI_KERNEL, 0));
    }
    let stopped = threads::stopped();
    bind(i, k);
    if stopped {
        // It leaves the stop of the process for one of its own.
        threads::traps_of(i).fetch_or(GROUP, SeqCst);
        threads::release(i);
    }
    threads::poke(i);
}

/// The thread of line `i` is to stop for `why` as soon as it can.
pub fn trap(i: usize, why: u32) {
    threads::traps_of(i).fetch_or(why, SeqCst);
    threads::poke(i);
}

/// The process goes on after a stop.
pub fn goes_on(i: usize) {
    threads::traps_of(i).fetch_and(!GROUP, SeqCst);
    let k = threads::tracee_of(i).load(SeqCst);
    if k != 0 && table::at(k as usize - 1).seized() {
        trap(i, NOTIFY);
    }
}

/// `PTRACE_TRACEME`, with the entry already made.
pub fn trace_me(k: usize) {
    bind(threads::index(), k);
}

/// Waits for the end of `tracer`, to let its tracees go.
fn watch(tracer: u32) {
    static WATCHED: Mutex<(u32, BTreeSet<u32>)> = Mutex::new((0, BTreeSet::new()));
    if tracer == 0 {
        return;
    }
    let me = std::process::id();
    let watched = move || {
        let mut w = WATCHED.lock().expect("tracers mutex poisoned");
        // A forked child has not the threads of its parent.
        if w.0 != me {
            *w = (me, BTreeSet::new());
        }
        w
    };
    if !watched().1.insert(tracer) {
        return;
    }
    let ends = move || {
        // SAFETY: opens only to wait, and closes.
        unsafe {
            let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, tracer);
            if h.is_null() {
                while !tree::gone(tracer) {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            } else {
                WaitForSingleObject(h, INFINITE);
                CloseHandle(h);
            }
        }
        let _p = threads::port_host();
        watched().1.remove(&tracer);
        leave(|e| e.tracer.load(SeqCst) == tracer);
    };
    let made = std::thread::Builder::new().stack_size(64 << 10).spawn(ends);
    if made.is_err() {
        crate::trace!("no thread to watch the tracer {tracer}");
    }
}

/// The tracer of the threads of this process that are `whose` is gone.
fn leave(whose: impl Fn(&Tracee) -> bool) {
    let me = std::process::id();
    let left = || (table::all().iter()).filter(|e| e.real.load(SeqCst) == me && whose(e));
    if left().any(|e| e.option(O_EXITKILL)) {
        process::die_by_signal(SIGKILL);
    }
    let mut some = false;
    for e in left().collect::<Vec<_>>() {
        e.tracer.store(0, SeqCst);
        e.ring();
        some = true;
    }
    if some && threads::stopped() {
        threads::halt();
    }
}

/// Has this thread something to stop for, or to hand over?
pub fn due() -> bool {
    mine().is_some() && threads::traps_of(threads::index()).load(SeqCst) != 0
}

/// This thread is traced and makes a system call, which waits for it to be off the program's code.
#[cold]
pub fn defer() -> bool {
    let traced = me();
    if traced {
        DEFERRED.set(true);
        signals::delivery::mark(true);
    }
    traced
}

/// Did it, and nobody took the call yet?
pub fn deferred() -> bool {
    DEFERRED.take()
}

/// Tells the tracer, which may be waiting.
fn tell(e: &Tracee, code: i32, status: u32) {
    let mut info = Info::new(SIGCHLD, code, std::process::id());
    info.virt = e.tid.load(SeqCst);
    info.value = u64::from(status);
    tree::notify(e.tracer.load(SeqCst), info);
}

fn bell(e: &Tracee, k: u32) -> HANDLE {
    let (old, of) = BELL.get();
    if of != k {
        if old != 0 {
            // SAFETY: the handle of this thread, which nobody waits on.
            unsafe { CloseHandle(old as HANDLE) };
        }
        BELL.set((e.bell() as usize, k));
    }
    BELL.get().0 as HANDLE
}

/// Stops with `code` until the tracer lets go. Returns the signal it goes on with; `None` if it lost
/// its tracer without a word of it.
fn stop(e: &'static Tracee, code: u32, info: Option<&[u8; 128]>) -> Option<u32> {
    stop_with(e, code, info, 0)
}

/// The same, with what `PTRACE_GETEVENTMSG` says.
fn stop_with(e: &'static Tracee, code: u32, info: Option<&[u8; 128]>, message: u64) -> Option<u32> {
    let (i, k) = (
        threads::index(),
        threads::tracee_of(threads::index()).load(SeqCst),
    );
    let bell = bell(e, k);
    frame::save(e);
    e.set_info(info);
    e.message.store(message, SeqCst);
    e.command.store(0, SeqCst);
    e.told.store(0, SeqCst);
    e.stop.store(code, SeqCst);
    tell(e, CLD_TRAPPED, code & 0x7f);
    let mut listening = false;
    loop {
        // What it was poked for is looked at after the stop, or below.
        threads::heeds();
        if threads::tracee_of(i).load(SeqCst) != k || e.tracer.load(SeqCst) == 0 {
            frame::load(e);
            unbind(i, k);
            return None;
        }
        if threads::dying() {
            e.stop.store(0, SeqCst);
            return Some(0);
        }
        match e.command.swap(0, SeqCst) {
            0 => {}
            code::LISTEN => listening = true,
            code::DETACH => {
                let signal = e.data.load(SeqCst);
                frame::load(e);
                unbind(i, k);
                return Some(signal);
            }
            _ => {
                frame::load(e);
                return Some(e.data.load(SeqCst));
            }
        }
        if listening && threads::traps_of(i).load(SeqCst) != 0 {
            return Some(0);
        }
        let both = [bell, threads::event()];
        // SAFETY: handles of this thread. The time limit is only a precaution.
        threads::run_blocking(|| unsafe { WaitForMultipleObjects(2, both.as_ptr(), 0, 1000) });
    }
}

/// Before the system call in `orig_rax`, which the tracer may change. `true`: it is not to be done.
pub fn call_starts() -> bool {
    let Some(e) = mine() else {
        return false;
    };
    let emulated = e.how(EMULATE);
    if e.how(CALLS | EMULATE) {
        stop_for_call(e, CALL_STARTS);
    }
    emulated
}

/// After it, with its result in the registers. `true`: it was the one instruction to be done.
pub fn call_ends() -> bool {
    let Some(e) = mine() else {
        return false;
    };
    if e.how(CALLS) {
        stop_for_call(e, CALL_ENDS);
        return false;
    }
    e.how(STEP) && !e.how(EMULATE)
}

/// Stops for `event`, with what `PTRACE_GETEVENTMSG` says of it.
fn stop_for_event(e: &'static Tracee, event: u32, message: u64) {
    let code = SIGTRAP | event << 8;
    let mut info = Info::new(SIGTRAP, code as i32, 0);
    info.virt = e.tid.load(SeqCst);
    stop_with(e, code, Some(&plain(&info)), message);
}

const CLONE_PTRACE: u64 = 0x2000;
const CLONE_VFORK: u64 = 0x4000;
const CLONE_THREAD: u64 = 0x1_0000;
const CLONE_UNTRACED: u64 = 0x80_0000;

/// This thread is about to do the system call `nr`. `None` if it makes no child, or if nobody traces
/// this thread. `flags` is the first argument.
pub fn makes(nr: u64, flags: u64) -> Option<Birth> {
    let flags = match nr {
        56 => flags,
        57 => u64::from(SIGCHLD),
        58 => CLONE_VFORK | u64::from(SIGCHLD),
        _ => return None,
    };
    let e = mine()?;
    let (option, event) = if flags & CLONE_VFORK != 0 {
        (O_TRACEVFORK, EVENT_VFORK)
    } else if flags & 0xff != u64::from(SIGCHLD) {
        (O_TRACECLONE, EVENT_CLONE)
    } else {
        (O_TRACEFORK, EVENT_FORK)
    };
    let told = flags & CLONE_UNTRACED == 0 && e.option(option);
    HEIR.set((told || flags & CLONE_PTRACE != 0).then(|| Heir {
        tracer: e.tracer.load(SeqCst),
        by: e.by.load(SeqCst),
        seized: e.seized.load(SeqCst),
        options: e.options.load(SeqCst),
    }));
    Some(Birth {
        event: if told { event } else { 0 },
        flags,
    })
}

/// It made the child `pid`, or failed to (an error of Linux, or 0 in the child itself).
pub fn made(birth: Birth, pid: i64) {
    let traced = HEIR.take().is_some();
    let Some(child) = u32::try_from(pid).ok().filter(|&p| p != 0) else {
        return;
    };
    // The tracer finds the child as soon as it hears of it.
    if traced && birth.flags & CLONE_THREAD == 0 {
        let there = || {
            table::of(child).is_some_and(|e| e.state.load(SeqCst) == BOUND)
                || tree::real(child).is_none_or(tree::gone)
        };
        tracer::until(|| there().then_some(()));
    }
    if birth.event != 0
        && let Some(e) = mine()
    {
        stop_for_event(e, birth.event, u64::from(child));
    }
    if birth.flags & CLONE_VFORK != 0
        && let Some(e) = mine().filter(|e| e.option(O_TRACEVFORKDONE))
    {
        stop_for_event(e, EVENT_VFORK_DONE, u64::from(child));
    }
}

/// What the child being made is to have.
pub fn heir() -> Option<Heir> {
    HEIR.get()
}

/// This thread was just made, and has `heir`: it stops before it does anything.
pub fn born(heir: Heir) {
    HEIR.set(None);
    let fill = |e: &Tracee| {
        e.tracer.store(heir.tracer, SeqCst);
        e.by.store(heir.by, SeqCst);
        e.seized.store(heir.seized, SeqCst);
        e.options.store(heir.options, SeqCst);
    };
    let Some(k) = table::claim(threads::gettid(), std::process::id(), fill) else {
        return;
    };
    let i = threads::index();
    if heir.seized == 0 {
        signals::queue_for(i, Info::new(SIGSTOP, SI_KERNEL, 0));
    }
    bind(i, k);
    if heir.seized != 0 {
        threads::traps_of(i).fetch_or(INTERRUPT, SeqCst);
    }
}

/// This thread ends, with `status` as `wait4` gives it.
pub fn exits(status: u32) {
    if let Some(e) = mine().filter(|e| e.option(O_TRACEEXIT)) {
        stop_for_event(e, EVENT_EXIT, u64::from(status));
    }
}

/// Another program is about to start in this thread.
pub fn program_starts() {
    if let Some(e) = mine().filter(|e| e.option(O_TRACEEXEC)) {
        stop_for_event(e, EVENT_EXEC, e.message.load(SeqCst));
    }
}

/// Is this thread to stop after the next instruction?
pub fn steps() -> bool {
    mine().is_some_and(|e| e.how(STEP))
}

/// A thread that was to do one instruction goes to a handler instead: it stops there.
pub fn handler_starts() {
    if let Some(e) = mine().filter(|e| e.how(STEP)) {
        let mut info = Info::new(SIGTRAP, SIGTRAP as i32, 0);
        info.virt = e.tid.load(SeqCst);
        stop(e, SIGTRAP, Some(&plain(&info)));
    }
}

fn stop_for_call(e: &'static Tracee, message: u64) {
    let code = if e.option(O_TRACESYSGOOD) {
        SIGTRAP | 0x80
    } else {
        SIGTRAP
    };
    let mut info = Info::new(SIGTRAP, code as i32, 0);
    info.virt = e.tid.load(SeqCst);
    let signal = stop_with(e, code, Some(&plain(&info)), message);
    if let Some(s) = signal.filter(|&s| s != 0) {
        signals::queue_for(threads::index(), Info::new(s, SI_KERNEL, 0));
    }
}

/// Stops for what is not a signal, if there is something. `false`: there was nothing.
pub fn stop_for_traps() -> bool {
    let Some(e) = mine() else {
        return false;
    };
    let why = threads::traps_of(threads::index()).swap(0, SeqCst);
    let group = tree::stopped_by();
    if e.seized() {
        if why == 0 {
            return false;
        }
        let signal = group.unwrap_or(SIGTRAP);
        let code = signal | EVENT_STOP << 8;
        let mut info = Info::new(signal, code as i32, 0);
        info.virt = e.tid.load(SeqCst);
        stop(e, code, Some(&plain(&info)));
    } else if why & GROUP != 0
        && let Some(signal) = group
    {
        stop(e, signal, None);
    }
    why != 0
}

/// The `siginfo_t` of an event, whose signal may be one that has an address.
fn plain(info: &Info) -> [u8; 128] {
    let mut b = [0; 128];
    b[..4].copy_from_slice(&info.signal.to_le_bytes());
    b[8..12].copy_from_slice(&info.code.to_le_bytes());
    b[16..20].copy_from_slice(&info.virt.to_le_bytes());
    b[20..24].copy_from_slice(&crate::cred::ids()[0].to_le_bytes());
    b
}

/// The signal `info` is about to be delivered to this thread: its tracer sees it first, and says
/// what becomes of it.
pub fn stop_for_signal(info: Info) -> Option<Info> {
    INFO.set(None);
    let Some(e) = mine().filter(|_| info.signal != SIGKILL) else {
        return Some(info);
    };
    let bytes = info.bytes();
    let Some(signal) = stop(e, info.signal, Some(&bytes)) else {
        return Some(info);
    };
    if signal == 0 {
        return None;
    }
    let mut new = info;
    if signal != info.signal {
        new = Info::new(signal, 0, e.tracer.load(SeqCst));
    } else if let Some(b) = e.info().filter(|b| *b != bytes) {
        INFO.set(Some((signal, b)));
    }
    if signals::mask() & 1 << (signal - 1) != 0 {
        signals::queue_for(threads::index(), new);
        return None;
    }
    Some(new)
}

/// The system call the thread did, if what it answered says to do it again: its number, and where.
/// The tracer may have written another thing.
pub fn again(ctx: &CONTEXT) -> Option<(u64, u64)> {
    let nr = u64::try_from(ORIG.get()).ok()?;
    sys::again(nr, ctx.Rax as i64).map(|nr| (nr, ctx.Rip.wrapping_sub(2)))
}

/// The `siginfo_t` for the handler of `info`: the tracer may have written another one.
pub fn info_of(info: &Info) -> [u8; 128] {
    match INFO.take() {
        Some((signal, b)) if signal == info.signal => b,
        _ => info.bytes(),
    }
}

/// This thread runs another program. `false`: nobody traces it.
pub fn new_program() -> bool {
    let Some(e) = mine() else {
        return false;
    };
    watch::clear();
    // `execve` leaves only this thread, with the id of the process.
    let (old, new) = (e.tid.load(SeqCst), threads::gettid());
    if old != new {
        if let Some(leader) = table::of(new) {
            leader.release();
        }
        e.tid.store(new, SeqCst);
    }
    // For [`program_starts`].
    e.message.store(u64::from(old), SeqCst);
    if !e.seized() && !e.option(O_TRACEEXEC) {
        let info = Info::new(SIGTRAP, 0, std::process::id());
        signals::queue_for(threads::index(), info);
    }
    true
}

/// This thread, which is not the last one, ends with `code`.
pub fn thread_ends(code: u32) {
    let Some(e) = mine() else { return };
    let (i, k) = (
        threads::index(),
        threads::tracee_of(threads::index()).load(SeqCst),
    );
    let line = threads::tracee_of(i);
    if line.compare_exchange(k, 0, SeqCst, SeqCst).is_ok() {
        ACTIVE.fetch_sub(1, SeqCst);
        e.stop.store(0, SeqCst);
        e.ended.store(ENDED | (code & 0xff) << 8, SeqCst);
        tell(e, 1, code & 0xff);
    }
}

/// The process ends with `status`, as `wait4` gives it.
pub fn process_ends(status: u32) {
    if !active() {
        return;
    }
    let me = std::process::id();
    for e in table::all() {
        if e.real.load(SeqCst) != me {
            continue;
        }
        if e.tracer.load(SeqCst) == 0 {
            e.release();
        } else if e.ended.load(SeqCst) == 0 {
            e.stop.store(0, SeqCst);
            e.ended.store(ENDED | status, SeqCst);
        }
    }
}

/// In the child of a `fork`, which nobody traces yet.
pub fn in_child() {
    ACTIVE.store(0, SeqCst);
    BELL.set((0, 0));
    INFO.set(None);
    watch::forget();
}
