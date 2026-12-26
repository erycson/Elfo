//! The side of the tracer: `ptrace` itself, and what its `wait` sees of the threads it traces.

use super::table::{self, ASKED, BOUND, CALLS, EMULATE, ENDED, MISSING, STEP, Tracee};
use super::{EFAULT, EINVAL, EIO, EPERM, ESRCH, EVENT_STOP, O_KNOWN, O_MASK, code, state, tracee};
use crate::signals::{self, Info, SIGCHLD, SIGKILL};
use crate::{mem, process, procfs, threads, tree};
use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, INFINITE, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

const TRACEME: u64 = 0;
const CONT: u64 = 7;
const KILL: u64 = 8;
const SINGLESTEP: u64 = 9;
const ATTACH: u64 = 16;
const DETACH: u64 = 17;
const SYSCALL: u64 = 24;
const SYSEMU: u64 = 31;
const SYSEMU_SINGLESTEP: u64 = 32;
const SETOPTIONS: u64 = 0x4200;
const GETEVENTMSG: u64 = 0x4201;
const GETSIGINFO: u64 = 0x4202;
const SETSIGINFO: u64 = 0x4203;
const SEIZE: u64 = 0x4206;
const INTERRUPT: u64 = 0x4207;
const LISTEN: u64 = 0x4208;

/// ptrace(request, pid, addr, data).
pub fn ptrace(request: u64, pid: u64, addr: u64, data: u64) -> i64 {
    if request == TRACEME {
        return trace_me();
    }
    let Ok(tid) = u32::try_from(pid) else {
        return -ESRCH;
    };
    if matches!(request, ATTACH | SEIZE) {
        return attach(tid, request == SEIZE, addr, data);
    }
    let me = std::process::id();
    let mine = |e: &&Tracee| {
        let by = e.by.load(SeqCst);
        e.tracer.load(SeqCst) == me && (by == 0 || by == threads::gettid())
    };
    let Some(e) = table::of(tid).filter(mine) else {
        return -ESRCH;
    };
    match request {
        // It ends a stopped tracee, and says so of any.
        KILL => {
            tree::send_signal(e.real.load(SeqCst), Info::new(SIGKILL, 0, me));
            return 0;
        }
        INTERRUPT if e.seized() => {
            e.interrupt.store(1, SeqCst);
            tree::wake(e.real.load(SeqCst));
            return 0;
        }
        INTERRUPT => return -EIO,
        _ => {}
    }
    if e.stop.load(SeqCst) == 0 {
        return -ESRCH;
    }
    match request {
        CONT => resume(e, code::CONT, data, 0),
        SYSCALL => resume(e, code::CONT, data, CALLS),
        SYSEMU => resume(e, code::CONT, data, EMULATE),
        SINGLESTEP => resume(e, code::CONT, data, STEP),
        SYSEMU_SINGLESTEP => resume(e, code::CONT, data, EMULATE | STEP),
        DETACH => detach(e, data),
        LISTEN => {
            let stopped = e.seized()
                && (e.info()).is_some_and(|b| {
                    u32::from_le_bytes([b[8], b[9], b[10], b[11]]) >> 8 == EVENT_STOP
                });
            if stopped {
                resume(e, code::LISTEN, 0, 0)
            } else {
                -EIO
            }
        }
        SETOPTIONS => match options(data) {
            Some(o) => {
                e.options.store(o, SeqCst);
                0
            }
            None => -EINVAL,
        },
        GETEVENTMSG => put(data, &e.message.load(SeqCst).to_le_bytes()),
        GETSIGINFO => match e.info() {
            Some(b) => put(data, &b),
            None => -EINVAL,
        },
        SETSIGINFO => match (e.info(), get::<128>(data)) {
            (_, None) => -EFAULT,
            (None, _) => -EINVAL,
            (Some(_), Some(b)) => {
                e.set_info(Some(&b));
                0
            }
        },
        _ => state::state(e, request, addr, data).unwrap_or(-EIO),
    }
}

fn options(data: u64) -> Option<u32> {
    let o = u32::try_from(data).ok().filter(|o| o & !O_MASK == 0)?;
    (o & !O_KNOWN == 0).then_some(o)
}

/// Writes to the memory of the tracer.
pub fn put(to: u64, data: &[u8]) -> i64 {
    if crate::mm::reach(to, data.len() as u64, true) < data.len() as u64 {
        return -EFAULT;
    }
    // SAFETY: the guest's memory, which is there to be written.
    unsafe { mem::slice_mut(to, data.len()) }.copy_from_slice(data);
    0
}

pub fn get<const N: usize>(from: u64) -> Option<[u8; N]> {
    if crate::mm::reach(from, N as u64, false) < N as u64 {
        return None;
    }
    // SAFETY: the guest's memory, which is there to be read.
    unsafe { mem::slice(from, N) }.try_into().ok()
}

fn trace_me() -> i64 {
    let tid = threads::gettid();
    if table::of(tid).is_some() {
        return -EPERM;
    }
    // Outside the container there is nobody to wait for it: it is traced, and never stops.
    let parent = tree::parent(std::process::id()).filter(|&p| p != 0 && tree::exist(p));
    let Some(parent) = parent else {
        return 0;
    };
    let fill = |e: &Tracee| {
        e.tracer.store(parent, SeqCst);
    };
    match table::claim(tid, std::process::id(), fill) {
        Some(k) => {
            tracee::trace_me(k);
            0
        }
        None => -EPERM,
    }
}

fn attach(tid: u32, seize: bool, addr: u64, data: u64) -> i64 {
    let Some(real) = tree::owner(tid) else {
        return -ESRCH;
    };
    let mut flags = 0;
    if seize {
        match options(data).filter(|_| addr == 0) {
            Some(o) => flags = o,
            None => return -EIO,
        }
    }
    let me = std::process::id();
    if real == me || !procfs::may_attach(real) || table::of(tid).is_some() {
        return -EPERM;
    }
    let fill = |e: &Tracee| {
        e.tracer.store(me, SeqCst);
        e.by.store(threads::gettid(), SeqCst);
        e.seized.store(u32::from(seize), SeqCst);
        e.options.store(flags, SeqCst);
        e.state.store(ASKED, SeqCst);
    };
    let Some(k) = table::claim(tid, real, fill) else {
        return -EPERM;
    };
    let e = table::at(k);
    tree::wake(real);
    let r = until(|| match e.state.load(SeqCst) {
        ASKED if tree::exist(real) => None,
        BOUND => Some(0),
        ASKED | MISSING => Some(-ESRCH),
        _ => Some(-EPERM),
    });
    match r {
        Some(0) => {
            follow(e, real);
            0
        }
        r => {
            e.release();
            r.unwrap_or(-ESRCH)
        }
    }
}

/// What `answer` gives, once it does; not for ever, as the process asked may be suspended.
pub fn until<T>(mut answer: impl FnMut() -> Option<T>) -> Option<T> {
    const LONGEST: Duration = Duration::from_secs(20);
    let since = Instant::now();
    loop {
        if let Some(r) = answer() {
            return Some(r);
        }
        let passed = since.elapsed();
        if passed > LONGEST {
            return None;
        }
        threads::run_blocking(|| {
            if passed < Duration::from_millis(1) {
                std::thread::yield_now();
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
        });
    }
}

fn resume(e: &Tracee, command: u32, signal: u64, how: u32) -> i64 {
    if signal > 64 {
        return -EIO;
    }
    e.data.store(signal as u32, SeqCst);
    e.how.store(how, SeqCst);
    e.told.store(1, SeqCst);
    e.stop.store(0, SeqCst);
    e.command.store(command, SeqCst);
    e.ring();
    0
}

fn detach(e: &Tracee, signal: u64) -> i64 {
    let (tid, real) = (e.tid.load(SeqCst), e.real.load(SeqCst));
    let r = resume(e, code::DETACH, signal, 0);
    if r == 0 {
        // It may be attached to again at once.
        until(|| (e.tid.load(SeqCst) != tid || !tree::exist(real)).then_some(()));
    }
    r
}

/// Sees that this process hears of the end of `real`, the process of `e`.
fn follow(e: &Tracee, real: u32) {
    let other = |o: &Tracee| {
        !std::ptr::eq(o, e) && o.real.load(SeqCst) == real && o.watched.load(SeqCst) != 0
    };
    if e.watched.swap(1, SeqCst) == 0 && !process::is_child(real) && !traced().any(other) {
        watch(real);
    }
}

/// Waits for the end of a process that is not a child, for this one to hear of it as of those.
fn watch(real: u32) {
    // SAFETY: opened to wait and to ask how it ended; closed by the thread.
    let h = unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            real,
        )
    } as usize;
    let ends = move || {
        let mut status = SIGKILL;
        if h == 0 {
            while !tree::gone(real) {
                std::thread::sleep(Duration::from_millis(50));
            }
        } else {
            let mut code = 0;
            // SAFETY: handle exclusive to this thread, closed once.
            unsafe {
                WaitForSingleObject(h as _, INFINITE);
                if GetExitCodeProcess(h as _, &mut code) != 0 {
                    status = process::status_of(code);
                }
                CloseHandle(h as _);
            }
        }
        let _p = threads::port_host();
        if process_ended(real, status) {
            let (como, value) = match status & 0x7f {
                0 => (1, status >> 8),
                s => (2, s),
            };
            let mut info = Info::new(SIGCHLD, como, real);
            info.value = u64::from(value);
            signals::send(info);
        }
        threads::wake_all();
    };
    let made = std::thread::Builder::new().stack_size(64 << 10).spawn(ends);
    if made.is_err() {
        crate::trace!("no thread to watch the tracee {real}");
    }
}

/// The entries of this tracer.
fn traced() -> impl Iterator<Item = &'static Tracee> {
    let me = std::process::id();
    (table::all().iter()).filter(move |e| {
        e.tracer.load(SeqCst) == me
            && !matches!(e.tid.load(SeqCst), 0 | u32::MAX)
            && e.state.load(SeqCst) == BOUND
    })
}

/// Does this process trace some thread of `real`?
pub fn traces(real: u32) -> bool {
    traced().any(|e| e.real.load(SeqCst) == real)
}

/// Process `real` ended with `status`, and all its threads with it. Was one traced by this process?
fn process_ended(real: u32, status: u32) -> bool {
    let mut some = false;
    for e in traced().filter(|e| e.real.load(SeqCst) == real) {
        some = true;
        e.stop.store(0, SeqCst);
        let _ = e.ended.compare_exchange(0, ENDED | status, SeqCst, SeqCst);
    }
    some
}

/// A child that ended with `status` is about to be waited for: have the threads of it that this
/// process traces been? They come first.
pub fn threads_wait(real: u32, status: u32) -> bool {
    let virt = tree::virt(real);
    process_ended(real, status)
        && traced().any(|e| e.real.load(SeqCst) == real && e.tid.load(SeqCst) != virt)
}

/// A child was waited for, and is no more.
pub fn forget(real: u32) {
    for e in traced().filter(|e| e.real.load(SeqCst) == real) {
        e.release();
    }
}

/// Is `tid` traced by this process?
pub fn mine(tid: u32) -> bool {
    traced().any(|e| e.tid.load(SeqCst) == tid)
}

/// Is `tid` traced by another process? Its parent does not hear of its end before that one does.
pub fn elsewhere(tid: u32) -> bool {
    table::of(tid).is_some_and(|e| {
        let tracer = e.tracer.load(SeqCst);
        e.state.load(SeqCst) == BOUND && tracer != std::process::id() && tree::exist(tracer)
    })
}

pub enum What {
    /// Stopped, with this `exit_code`.
    Stopped(u32),
    /// Ended, with this status.
    Ended(u32),
}

/// What `wait` finds among the threads this process traces, of those that are `wanted` (by tid
/// and process). The first says whether there are any.
pub fn found(
    wanted: impl Fn(u32, u32) -> bool,
    finished: bool,
    collect: bool,
) -> (bool, Option<(u32, What)>) {
    let mut any = false;
    for e in traced() {
        let (tid, real) = (e.tid.load(SeqCst), e.real.load(SeqCst));
        // One that is traced since it was born: this is the first this process sees of it.
        if e.watched.load(SeqCst) == 0 {
            follow(e, real);
        }
        if !wanted(tid, real) {
            continue;
        }
        let ended = e.ended.load(SeqCst);
        if ended != 0 && tid == tree::virt(real) && process::is_child(real) {
            // It is waited for as a child.
            continue;
        }
        any = true;
        if ended != 0 {
            if finished {
                if collect {
                    e.release();
                }
                return (true, Some((tid, What::Ended(ended & !ENDED))));
            }
            continue;
        }
        let stop = e.stop.load(SeqCst);
        if stop != 0 && e.told.load(SeqCst) == 0 {
            if collect {
                e.told.store(1, SeqCst);
            }
            return (true, Some((tid, What::Stopped(stop))));
        }
    }
    (any, None)
}

/// A thread of this process ends: what it traced goes on without it.
pub fn thread_ends(tid: u32) {
    let me = std::process::id();
    for e in table::all() {
        if e.tracer.load(SeqCst) == me && e.by.load(SeqCst) == tid && e.tid.load(SeqCst) != 0 {
            e.tracer.store(0, SeqCst);
            e.ring();
            tree::wake(e.real.load(SeqCst));
        }
    }
}
