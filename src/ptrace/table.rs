//! Who traces whom, in the memory the processes of a container share: one entry for each traced
//! thread, where it leaves what its tracer asks for, and finds what its tracer wants of it.

use crate::shape::shared;
use crate::tree;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::SeqCst};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{CreateEventW, OpenEventW, SetEvent};

pub const TRACEES: usize = 1024;

/// An entry being filled.
const FILLING: u32 = u32::MAX;

/// [`Tracee::state`]: the process of the thread was asked to take the tracer, and what it said.
pub const ASKED: u32 = 0;
pub const BOUND: u32 = 1;
pub const REFUSED: u32 = 2;
pub const MISSING: u32 = 3;

/// [`Tracee::ended`]: the thread is no more, with the status that `wait4` gives in the low bits.
pub const ENDED: u32 = 0x8000_0000;

/// Zeroed is a free one.
#[repr(C)]
pub struct Tracee {
    /// The thread, as the guest knows it; 0 in a free entry.
    pub tid: AtomicU32,
    /// Its process.
    pub real: AtomicU32,
    /// The process that traces it, 0 once that one is gone.
    pub tracer: AtomicU32,
    /// The thread of the tracer that may ask (0: any).
    pub by: AtomicU32,
    pub state: AtomicU32,
    pub seized: AtomicU32,
    pub options: AtomicU32,
    /// What the thread stopped with (`exit_code` of Linux), 0 while it runs.
    pub stop: AtomicU32,
    /// A `wait` already had this stop.
    pub told: AtomicU32,
    pub ended: AtomicU32,
    /// `PTRACE_INTERRUPT` was asked.
    pub interrupt: AtomicU32,
    /// How the thread is to go on (0: not yet), and the signal that goes with it.
    pub command: AtomicU32,
    pub data: AtomicU32,
    /// The `siginfo_t` of the stop has something in it.
    pub has_info: AtomicU32,
    /// How it goes on ([`CALLS`] and the others), as its tracer last said.
    pub how: AtomicU32,
    /// What the tracer wrote in the state below, for the thread to take: [`REGS`] and the others.
    pub dirty: AtomicU32,
    /// Its tracer waits for the end of its process, or need not.
    pub watched: AtomicU32,
    pub message: AtomicU64,
    pub info: [AtomicU64; 16],
    /// `struct user_regs_struct`.
    pub regs: [AtomicU64; REGISTERS],
    /// The registers of `fxsave`, and the upper halves of the YMM.
    pub fp: [AtomicU64; 64],
    pub high: [AtomicU64; 32],
    /// The debug registers.
    pub debug: [AtomicU64; 8],
}
shared!(Tracee {
    tid,
    real,
    tracer,
    by,
    state,
    seized,
    options,
    stop,
    told,
    ended,
    interrupt,
    command,
    data,
    has_info,
    how,
    dirty,
    watched,
    message,
    info,
    regs,
    fp,
    high,
    debug,
});

/// How many `struct user_regs_struct` has.
pub const REGISTERS: usize = 27;

/// [`Tracee::how`]: it stops at its system calls, or at their start and does none of them.
pub const CALLS: u32 = 1;
pub const EMULATE: u32 = 4;
/// It stops after one instruction.
pub const STEP: u32 = 2;

/// [`Tracee::dirty`].
pub const REGS: u32 = 1;
pub const FP: u32 = 2;
pub const DEBUG: u32 = 4;

#[repr(C)]
pub struct Table {
    /// How far the array was ever used: 0 where nothing was ever traced.
    top: AtomicUsize,
    all: [Tracee; TRACEES],
}
shared!(Table { top, all });

/// The entries in use, or that were.
pub fn all() -> &'static [Tracee] {
    tree::tracees().map_or(&[], |t| &t.all[..t.top.load(SeqCst).min(TRACEES)])
}

pub fn at(k: usize) -> &'static Tracee {
    &all()[k]
}

/// The entry of thread `tid`, if one traces it.
pub fn of(tid: u32) -> Option<&'static Tracee> {
    all().iter().find(|e| {
        e.tid.load(SeqCst) == tid
            && matches!(e.state.load(SeqCst), ASKED | BOUND)
            && e.tracer.load(SeqCst) != 0
    })
}

/// Is some thread of process `real` traced?
pub fn traced(real: u32) -> bool {
    (all().iter()).any(|e| {
        e.real.load(SeqCst) == real
            && !matches!(e.tid.load(SeqCst), 0 | FILLING)
            && e.state.load(SeqCst) == BOUND
            && e.tracer.load(SeqCst) != 0
    })
}

/// Takes a free entry for `tid`, of process `real`, and fills it in with `fill` before it is seen.
pub fn claim(tid: u32, real: u32, fill: impl FnOnce(&Tracee)) -> Option<usize> {
    let t = tree::tracees()?;
    let free = |e: &Tracee| {
        let was = e.tid.load(SeqCst);
        // One that both sides left without a word.
        let lost = !matches!(was, 0 | FILLING)
            && !tree::exist(e.real.load(SeqCst))
            && !tree::exist(e.tracer.load(SeqCst));
        (was == 0 || lost) && e.tid.compare_exchange(was, FILLING, SeqCst, SeqCst).is_ok()
    };
    let k = t.all.iter().position(free)?;
    let e = &t.all[k];
    for v in [
        &e.tracer,
        &e.by,
        &e.state,
        &e.seized,
        &e.options,
        &e.stop,
        &e.told,
        &e.ended,
        &e.interrupt,
        &e.command,
        &e.data,
        &e.has_info,
        &e.how,
        &e.dirty,
        &e.watched,
    ] {
        v.store(0, SeqCst);
    }
    for v in &e.debug {
        v.store(0, SeqCst);
    }
    e.message.store(0, SeqCst);
    e.real.store(real, SeqCst);
    fill(e);
    t.top.fetch_max(k + 1, SeqCst);
    e.tid.store(tid, SeqCst);
    Some(k)
}

impl Tracee {
    pub fn release(&self) {
        self.real.store(0, SeqCst);
        self.tid.store(0, SeqCst);
    }

    /// Its tracer, as the guest knows it.
    pub fn tracer(&self) -> u32 {
        tree::virt(self.tracer.load(SeqCst))
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(SeqCst) != 0
    }

    pub fn seized(&self) -> bool {
        self.seized.load(SeqCst) != 0
    }

    pub fn option(&self, bit: u32) -> bool {
        self.options.load(SeqCst) & bit != 0
    }

    pub fn set_info(&self, info: Option<&[u8; 128]>) {
        if let Some(b) = info {
            for (to, from) in self.info.iter().zip(b.as_chunks::<8>().0) {
                to.store(u64::from_le_bytes(*from), SeqCst);
            }
        }
        self.has_info.store(u32::from(info.is_some()), SeqCst);
    }

    pub fn info(&self) -> Option<[u8; 128]> {
        let mut b = [0; 128];
        for (to, from) in b.as_chunks_mut::<8>().0.iter_mut().zip(&self.info) {
            *to = from.load(SeqCst).to_le_bytes();
        }
        (self.has_info.load(SeqCst) != 0).then_some(b)
    }

    pub fn how(&self, bit: u32) -> bool {
        self.how.load(SeqCst) & bit != 0
    }

    fn event_name(&self) -> Vec<u16> {
        let first = all().as_ptr() as usize;
        let k = (std::ptr::from_ref(self) as usize - first) / size_of::<Self>();
        tree::event_of_tracee(k as u32)
    }

    /// The event that [`Tracee::ring`] sets, for the thread to wait on.
    pub fn bell(&self) -> HANDLE {
        // SAFETY: NUL-terminated name; auto-reset event.
        unsafe { CreateEventW(std::ptr::null(), 0, 0, self.event_name().as_ptr()) }
    }

    /// Wakes the stopped thread.
    pub fn ring(&self) {
        const EVENT_MODIFY_STATE: u32 = 2;
        // SAFETY: NUL-terminated name; handle opened and closed here.
        unsafe {
            let e = OpenEventW(EVENT_MODIFY_STATE, 0, self.event_name().as_ptr());
            if !e.is_null() {
                SetEvent(e);
                CloseHandle(e);
            }
        }
    }
}
