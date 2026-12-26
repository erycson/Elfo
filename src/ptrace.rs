//! Who may look into another process: `ptrace_may_access` of Linux (kernel/ptrace.c), the
//! capabilities it compares (security/commoncap.c) and Yama's `ptrace_scope` 1
//! (security/yama/yama_lsm.c). `ptrace` itself is in [`tracer`], and what it does to the threads it
//! traces in [`tracee`].

pub mod frame;
mod state;
pub mod table;
pub mod tracee;
pub mod tracer;
pub mod watch;

use crate::{caps, cred, procfs, tree};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

const EPERM: i64 = 1;
const ESRCH: i64 = 3;
const EIO: i64 = 5;
const EFAULT: i64 = 14;
const EINVAL: i64 = 22;

/// The options of `PTRACE_SETOPTIONS`: those there are, and those this knows how to do.
const O_TRACESYSGOOD: u32 = 1;
const O_TRACEFORK: u32 = 2;
const O_TRACEVFORK: u32 = 4;
const O_TRACECLONE: u32 = 8;
const O_TRACEEXEC: u32 = 0x10;
const O_TRACEVFORKDONE: u32 = 0x20;
const O_TRACEEXIT: u32 = 0x40;
const O_EXITKILL: u32 = 1 << 20;
const O_MASK: u32 = 0xff | O_EXITKILL | 1 << 21;
const O_KNOWN: u32 = 0x7f | O_EXITKILL;
/// The events: what a thread stops for at these points, if its tracer asked for them.
const EVENT_FORK: u32 = 1;
const EVENT_VFORK: u32 = 2;
const EVENT_CLONE: u32 = 3;
const EVENT_EXEC: u32 = 4;
const EVENT_VFORK_DONE: u32 = 5;
const EVENT_EXIT: u32 = 6;
/// `PTRACE_EVENT_STOP`: what a seized thread stops for without a signal.
const EVENT_STOP: u32 = 128;

/// `PTRACE_EVENTMSG_SYSCALL_ENTRY` and the one of the exit.
const CALL_STARTS: u64 = 1;
const CALL_ENDS: u64 = 2;

/// How a stopped thread goes on.
mod code {
    pub const CONT: u32 = 1;
    pub const LISTEN: u32 = 2;
    pub const DETACH: u32 = 3;
}

const CAP_SYS_PTRACE: usize = 19;

/// `PR_SET_DUMPABLE`: whether others of the same user may look into this process.
static DUMPABLE: AtomicBool = AtomicBool::new(true);
/// `PR_SET_PTRACER`: the process that asked (high half) and the guest pid that may trace it (low
/// half), or [`ANYONE`]. A forked child finds its parent's there, so it starts without one.
static TRACER: AtomicU64 = AtomicU64::new(0);
const ANYONE: u32 = u32::MAX;

pub fn dumpable() -> bool {
    DUMPABLE.load(Relaxed)
}

/// `PR_SET_DUMPABLE`.
pub fn set_dumpable(value: u64) -> i64 {
    if value > 1 {
        return -EINVAL;
    }
    DUMPABLE.store(value == 1, Relaxed);
    procfs::publish();
    0
}

/// Another program runs: it may be looked into, unless it took ids that are not the caller's or its
/// file may not be read (`begin_new_exec`, `would_dump`). To be published.
pub fn new_program(readable: bool) {
    let [uid, euid, _, gid, egid, _] = cred::ids();
    DUMPABLE.store(readable && uid == euid && gid == egid, Relaxed);
}

/// The ids files are accessed with changed: what the process knew before is not of its new user
/// (`commit_creds`, with `fs.suid_dumpable` 0). To be published.
pub fn new_ids() {
    DUMPABLE.store(false, Relaxed);
}

fn tracer() -> u32 {
    let v = TRACER.load(Relaxed);
    if v >> 32 == u64::from(std::process::id()) {
        v as u32
    } else {
        0
    }
}

/// `PR_SET_PTRACER`: `pid` and what descends from it may trace this process, 0 nobody more.
pub fn set_tracer(pid: u64) -> i64 {
    let who = match pid {
        0 => 0,
        u64::MAX => ANYONE,
        p => match u32::try_from(p).ok().filter(|&p| tree::real(p).is_some()) {
            Some(p) => p,
            None => return -EINVAL,
        },
    };
    let me = u64::from(std::process::id());
    TRACER.store(me << 32 | u64::from(who), Relaxed);
    procfs::publish();
    0
}

/// What others need to know of this process to be let in, after its ids: see [`Seen::of`].
pub fn published() -> String {
    format!(
        "{} {:x} {} {}",
        u8::from(dumpable()),
        caps::permitted(),
        tracer(),
        std::process::id()
    )
}

/// What a process publishes of itself: uid, euid, suid, gid, egid, sgid and [`published`].
pub struct Seen {
    pub ids: [u32; 6],
    pub dumpable: bool,
    permitted: u64,
    tracer: u32,
    /// The process that published this: one just born shows what its parent published, whose
    /// `tracer` is not its own.
    by: u32,
}

impl Seen {
    pub fn of(text: &str) -> Option<Self> {
        let mut parts = text.split(' ');
        let mut ids = [0; 6];
        for i in &mut ids {
            *i = parts.next()?.parse().ok()?;
        }
        Some(Self {
            ids,
            dumpable: parts.next() != Some("0"),
            permitted: parts
                .next()
                .and_then(|v| u64::from_str_radix(v, 16).ok())
                .unwrap_or(0),
            tracer: parts.next().and_then(|v| v.parse().ok()).unwrap_or(0),
            by: parts.next().and_then(|v| v.parse().ok()).unwrap_or(0),
        })
    }
}

/// `__ptrace_may_access` with the ids and capabilities of the caller.
fn may_access(o: &Seen, uid: u32, gid: u32, held: u64) -> bool {
    caps::has(CAP_SYS_PTRACE)
        || o.ids[..3].iter().all(|&i| i == uid)
            && o.ids[3..].iter().all(|&i| i == gid)
            && o.dumpable
            && o.permitted & !held == 0
}

/// `PTRACE_MODE_READ_FSCREDS`: what /proc asks before it shows the memory, the descriptors or the
/// counters of another process.
pub fn may_read(o: &Seen) -> bool {
    may_access(o, cred::fsuid(), cred::fsgid(), caps::effective())
}

/// `PTRACE_MODE_ATTACH_REALCREDS`, to reach into the memory of process `real`: Yama lets in what
/// it descends from, and whom it named, with what descends from that one. `o` is None for one just
/// born, which has published nothing and has the ids of its parent.
pub fn may_attach(real: u32, o: Option<&Seen>) -> bool {
    if caps::has(CAP_SYS_PTRACE) {
        return true;
    }
    let me = std::process::id();
    let [uid, _, _, gid, _, _] = cred::ids();
    if o.is_some_and(|o| !may_access(o, uid, gid, caps::permitted())) {
        return false;
    }
    tree::descends(real, me)
        || tracer::traces(real)
        || match o.filter(|o| o.by == real).map_or(0, |o| o.tracer) {
            0 => false,
            ANYONE => true,
            pid => tree::real(pid).is_some_and(|t| tree::descends(me, t)),
        }
}
