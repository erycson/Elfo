//! The guest's process tree: a table in a shared memory section, inherited
//! by fork. Only those in it exist for the program. It holds parent, group, session, stop state and the
//! signals sent from one process to another (each process has an event that announces them).
//!
//! Containers that share a PID namespace (`pid: container:x`, `pid: host`) each keep their own
//! table, a named section: whoever shares opens the others' and finds their processes there.
//! Every container has a number; a joiner counts its pids from `number * BASE`, so they do not
//! collide with the target's, and `pid: host` shows the others' with their number in front.

use crate::section;
use crate::shape::{Name, Shared, shared};
use crate::signals::{
    self, Info, SIGABRT, SIGBUS, SIGCHLD, SIGCONT, SIGFPE, SIGHUP, SIGILL, SIGINT, SIGKILL,
    SIGQUIT, SIGSEGV, SIGSTOP, SIGTERM, SIGTRAP,
};
use crate::sys::errno::{EAGAIN, EPERM, ESRCH};
use crate::{process, threads};
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::sync::Mutex;
use std::sync::atomic::{
    AtomicBool, AtomicPtr, AtomicU8, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering::SeqCst,
};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Console::{
    CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, OpenEventW, OpenProcess, PROCESS_BASIC_INFORMATION, PROCESS_DUP_HANDLE,
    PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SUSPEND_RESUME,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, SetEvent, TerminateProcess, WaitForSingleObject,
};
use windows_sys::core::BOOL;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationProcess(
        process: HANDLE,
        class: u32,
        data: *mut std::ffi::c_void,
        size: u32,
        needed: *mut u32,
    ) -> i32;
}

mod across;
mod unreaped;
pub use across::{abandon, bequeath, hand_over, take_foreign, tell_end};
pub use unreaped::{
    Zombie, code_left, expect_child, forget, has_child, no_child, pass, reaped, times_left,
    used_in_life, zombie, zombies, zombies_of,
};

const SLOTS: usize = 1024;
const HISTORY: usize = 4096;
/// Room for a process's published record (name, ids, path, command line and environment).
const RECORD_WORDS: usize = 2048;
const ADJ: i64 = 1001;
/// Like Linux's `pid_max`: virtual pids wrap around here.
const PID_MAX: u32 = 4_194_304;
const SI_USER: i32 = 0;
/// Sent by the kernel itself, as the driver of a terminal does.
const SI_KERNEL: i32 = 0x80;
const TIME_REAL: u32 = 32;
const EVENT_MODIFY_STATE: u32 = 2;
/// Room for the other containers of a shared PID namespace.
const PEERS: usize = 64;
const BASE: u32 = 100_000;
/// The number of this container and how it shares (`host`, `join`), set by the parent process.
pub const VAR_PIDSLOT: &str = "ELFO_PIDSLOT";
pub const VAR_PIDNS: &str = "ELFO_PIDNS";
/// `stop` bit: it resumed running and the parent has not been told yet.
const CONTINUED: u32 = 0x100;
/// `stop` bit: the parent was told of the stop.
const SEEN: u32 = 0x200;
/// `stop` bit: the process was asked to stop, and some of its threads still run.
const ASKED: u32 = 0x400;

const FREEZE: u32 = 1;
const FROZEN: u32 = 2;

/// The counts of [`crate::iocount`]: 6 of input and output, the user and kernel times and the
/// greatest memory of the children.
pub const USED: usize = 9;

struct Slot {
    pid: AtomicU32,
    /// pid the guest sees (1 for the first process, 2, 3... for the children).
    vpid: AtomicU32,
    ppid: AtomicU32,
    pgid: AtomicU32,
    sid: AtomicU32,
    /// Signal that stopped the process (0 = running) with [`SEEN`] or [`ASKED`], or [`CONTINUED`].
    stop: AtomicU32,
    /// `oom_score_adj` plus [`ADJ`]; 0 is what the container started with.
    adj: AtomicU32,
    /// There is a message-queue notification (`mq_notify` with a thread) for this process to deliver.
    warning_mq: AtomicU32,
    /// Another process wants to look into this one, and what came of it: [`RUNG`], [`SERVING`] or
    /// [`REFUSED`].
    warning_memory: AtomicU32,
    /// Threads of the process besides its first: what `pids.max` counts is threads.
    extra: AtomicU32,
    /// `PR_SET_CHILD_SUBREAPER`: the orphans below this process are given to it.
    subreaper: AtomicU32,
    /// It came from outside the container (see [`was_born`]): it has no parent in it.
    apart: AtomicU32,
    /// Signals waiting in this process's queue.
    queued: AtomicU32,
    /// `RLIMIT_SIGPENDING`, which those who send it a signal go by, plus one: 0 until it says.
    sigpending: AtomicU64,
    /// The real-time signals being passed through the slot, one bit each: each instance waits for
    /// the one before to be queued.
    passing: AtomicU64,
    /// `docker pause`: [`FREEZE`] once asked, [`FROZEN`] once no guest thread runs.
    freezer: AtomicU32,
    /// The processor bandwidth of its SCHED_DEADLINE threads, in parts of 2^20.
    deadline: AtomicU64,
    /// Its end has begun: the pid in the high half and the code it ends with in the low one.
    leaving: AtomicU64,
    /// Real user id: what `RLIMIT_NPROC` counts tasks by.
    uid: AtomicU32,
    /// What it used of its own and of the children it waited for (see `iocount`).
    used: [AtomicU64; USED],
    pending: AtomicU64,
    sender: [AtomicU32; 65],
    code: [AtomicU32; 65],
    value: [AtomicU64; 65],
    /// What the other processes read in /proc: length, then the bytes (see `procfs::publish`).
    record: [AtomicU64; RECORD_WORDS],
}
shared!(Slot {
    pid,
    vpid,
    ppid,
    pgid,
    sid,
    stop,
    adj,
    warning_mq,
    warning_memory,
    extra,
    subreaper,
    apart,
    queued,
    sigpending,
    passing,
    freezer,
    deadline,
    leaving,
    uid,
    used,
    pending,
    sender,
    code,
    value,
    record,
});

const ADOPTIONS: usize = 256;

#[repr(C)]
struct Adoption {
    /// The subreaper's real pid; 0 is a free entry and `u32::MAX` one being filled or emptied.
    to: AtomicU32,
    /// Real and guest pid of the child, and the handles of its process and of its end event,
    /// already in the subreaper's own table.
    pid: AtomicU32,
    virt: AtomicU32,
    /// Whose child it is: `to`, or the first process of another container, for which `to` watches
    /// it (see `across`).
    parent: AtomicU32,
    process: AtomicU64,
    done: AtomicU64,
}
shared!(Adoption {
    to,
    pid,
    virt,
    parent,
    process,
    done
});

#[repr(C)]
struct Table {
    root: AtomicU32,
    /// The number of the container (0 = none), its `pid: host` and the others' first processes.
    number: AtomicU32,
    host_view: AtomicU32,
    peers: [AtomicU32; PEERS],
    /// Last virtual pid handed out (processes and threads).
    next: AtomicU32,
    /// Pairs (real pid << 32 | virtual pid) of the processes that were born, indexed by the virtual
    /// pid: survives the slot, so the pid of a dead process can still be translated. Only of the
    /// latest ones: what outlives [`HISTORY`] newer ids is found by its slot, and once dead by the
    /// parent's own record of it.
    history: [AtomicU64; HISTORY],
    /// Exit codes (real pid << 32 | code) of the processes that reported their end, indexed like
    /// `history`: the parent is told before Windows finishes taking the process down. A newer
    /// process may take the entry before the parent looks: then Windows has the code.
    ends: [AtomicU64; HISTORY],
    /// The threads there are besides the first of each process (real pid << 32 | tid), indexed by
    /// tid: the /proc of the others shows them. One whose place is taken is left out.
    threads: [AtomicU64; HISTORY],
    /// Who holds the pending data of the volume caches.
    cache: crate::files::cache::Shared,
    /// Threads sleeping on each bell (see `bell`).
    bells: [AtomicU32; crate::bell::BELLS],
    /// Host port behind each guest port (see `ports`), TCP then UDP; 0 is none. Untouched pages
    /// cost nothing.
    ports: [AtomicU16; PORTS],
    /// TCP guest ports also served over AF_UNIX (see `files::socket::beside`).
    beside: [AtomicU8; 1 << 16],
    /// The most memory a process that ended had resident, and the page faults of all of those: the
    /// killer, which looks from time to time, may never have seen them.
    memory_peak: AtomicU64,
    faults: AtomicU64,
    /// Slots ever taken: the searches stop there, so the pages of the others are never touched.
    taken: AtomicUsize,
    /// `--pids-limit` (0 = none), the most tasks there were and the times one more was refused.
    pids_max: AtomicU64,
    tasks_peak: AtomicU64,
    tasks_refused: AtomicU64,
    /// The children `fork` made that their parent has not reaped, and how far the array was ever
    /// used.
    unreaped: [unreaped::Entry; SLOTS],
    unreaped_top: AtomicUsize,
    /// Who traces whom.
    tracees: crate::ptrace::table::Table,
    /// Children on their way to a subreaper, whose parent is ending.
    adoptions: [Adoption; ADOPTIONS],
    slots: [Slot; SLOTS],
}
shared!(Table {
    root, number, host_view, peers, next, history, ends, threads, cache, bells, ports, beside,
    memory_peak, faults, taken, pids_max, tasks_peak, tasks_refused, unreaped, unreaped_top,
    tracees, adoptions, slots,
} MEANING, BASE);

impl Table {
    fn taken(&self) -> &[Slot] {
        &self.slots[..self.taken.load(SeqCst).min(SLOTS)]
    }
}

static TABLE: AtomicPtr<Table> = AtomicPtr::new(std::ptr::null_mut());
static MY: AtomicUsize = AtomicUsize::new(0);
static EVENT: AtomicUsize = AtomicUsize::new(0);
/// virtual pid of this process (0 until the table exists).
static MY_VIRTUAL: AtomicU32 = AtomicU32::new(0);
/// `--init`: pid 1 is the container's init and the program is its child (pid 2).
static INIT: AtomicU32 = AtomicU32::new(0);

/// How many threads of the container sleep on each bell; None before `start`.
pub fn bells() -> Option<&'static [AtomicU32; crate::bell::BELLS]> {
    table().map(|t| &t.bells)
}

/// Number that tells this container's named objects apart; None before `start`.
pub fn root_id() -> Option<u32> {
    table().map(|t| t.root.load(SeqCst))
}

/// One entry per port and protocol.
pub const PORTS: usize = 2 << 16;

/// Which TCP guest ports a listener also serves over AF_UNIX; None before `start`.
pub fn beside_table() -> Option<&'static [AtomicU8; 1 << 16]> {
    table().map(|t| &t.beside)
}

/// What this process used; None before `start`.
pub fn used() -> Option<&'static [AtomicU64; USED]> {
    table().map(|t| &t.slots[MY.load(SeqCst)].used)
}

/// The container's port table; None before `start`.
pub fn port_table() -> Option<&'static [AtomicU16; PORTS]> {
    table().map(|t| &t.ports)
}

fn table() -> Option<&'static Table> {
    // SAFETY: view mapped in `start`, never undone; atomics only.
    unsafe { TABLE.load(SeqCst).as_ref() }
}

pub fn cache_shared() -> Option<&'static crate::files::cache::Shared> {
    table().map(|t| &t.cache)
}

/// The shape of the table is in its name: the containers of two versions of Elfo that run at the
/// same time do not read each other's. It follows the structures by itself; this is only for a
/// field that comes to MEAN something else, and goes up then.
/// (0.2.4 and before have nothing between `tree` and the process in the name.)
const MEANING: u32 = 1;

/// Told in the record of a container, for the commands of other versions.
pub fn shape() -> u64 {
    Table::SHAPE
}

fn name_table(root: u32) -> Name<Table> {
    Name::shaped("tree", &root.to_string())
}

/// The tables of other containers this process has opened (they are never unmapped).
static OPENED: Mutex<BTreeMap<u32, usize>> = Mutex::new(BTreeMap::new());

fn open_table(root: u32) -> Option<&'static Table> {
    let mut opened = OPENED.lock().expect("peer tables");
    if let Some(&p) = opened.get(&root) {
        // SAFETY: mapped below, never unmapped.
        return unsafe { (p as *const Table).as_ref() };
    }
    let p = section::shared(&name_table(root))?;
    opened.insert(root, p as usize);
    // SAFETY: just mapped.
    unsafe { p.as_ref() }
}

/// The tables of the containers that share the PID namespace.
fn peers() -> Vec<&'static Table> {
    let Some(t) = table() else { return Vec::new() };
    t.peers
        .iter()
        .map(|p| p.load(SeqCst))
        .filter(|&r| r != 0)
        .filter_map(open_table)
        .collect()
}

/// This container's table and those of the containers that share the PID namespace.
fn open_or_mine() -> Vec<&'static Table> {
    table().into_iter().chain(peers()).collect()
}

/// Which containers share the namespace from now on (their first processes). Answers those that no
/// longer do.
pub fn set_peers(roots: &[u32]) -> Vec<u32> {
    let Some(t) = table() else { return Vec::new() };
    let left = (t.peers.iter().map(|p| p.load(SeqCst)))
        .filter(|r| *r != 0 && !roots.contains(r))
        .collect();
    for (i, p) in t.peers.iter().enumerate() {
        p.store(roots.get(i).copied().unwrap_or(0), SeqCst);
    }
    // Opened while they are there: what one that is killed leaves is read from its table.
    peers();
    left
}

/// The pid this container shows for pid `vpid` of table `of`.
fn shown(of: &Table, vpid: u32) -> u32 {
    match table() {
        Some(t) if t.host_view.load(SeqCst) == 1 && !std::ptr::eq(t, of) && vpid < BASE => {
            of.number.load(SeqCst) * BASE + vpid
        }
        _ => vpid,
    }
}

fn self_pid() -> u32 {
    std::process::id()
}

fn name_event(root: u32, pid: u32) -> Vec<u16> {
    format!("Local\\elfo-{root}-{pid}\0")
        .encode_utf16()
        .collect()
}

/// In the initial process: creates the table with it as leader of its own group.
pub fn start() {
    // Zeroed pages are an empty table.
    let Some((base, used)) = section::share(&name_table(self_pid())) else {
        return;
    };
    let base = base.cast_mut();
    // The pid was that of an earlier container whose table someone still holds.
    if used {
        // SAFETY: the view has the size of the table, which is all atomics.
        unsafe { base.write_bytes(0, 1) };
    }
    TABLE.store(base, SeqCst);
    let t = table().expect("freshly mapped table");
    set_pids_max(crate::limits::num("pids"));
    t.root.store(self_pid(), SeqCst);
    let number = std::env::var(VAR_PIDSLOT)
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(0);
    let mode = std::env::var(VAR_PIDNS).unwrap_or_default();
    t.number.store(number, SeqCst);
    t.host_view.store(u32::from(mode == "host"), SeqCst);
    let first = if mode.is_empty() {
        1
    } else {
        number * BASE + 1
    };
    t.taken.store(1, SeqCst);
    let v = &t.slots[0];
    v.pid.store(self_pid(), SeqCst);
    v.vpid.store(first, SeqCst);
    v.ppid.store(1, SeqCst);
    v.pgid.store(first, SeqCst);
    v.sid.store(first, SeqCst);
    t.next.store(first, SeqCst);
    register(self_pid(), first);
    MY_VIRTUAL.store(first, SeqCst);
    listen();
}

/// Next virtual pid (or tid): that of the process being born or of a new thread.
pub fn new_id() -> u32 {
    let Some(t) = table() else {
        return self_pid();
    };
    let n = t.next.fetch_add(1, SeqCst).wrapping_add(1);
    (n.wrapping_sub(2)) % (PID_MAX - 2) + 2
}

fn thread_entry(tid: u32) -> Option<(&'static AtomicU64, u64)> {
    let entry = &table()?.threads[tid as usize % HISTORY];
    Some((entry, u64::from(self_pid()) << 32 | u64::from(tid)))
}

/// This process has thread `tid`.
pub fn thread_began(tid: u32) {
    if let Some((entry, value)) = thread_entry(tid) {
        // That of a process that was killed is free.
        let held = entry.load(SeqCst);
        if held == 0 || gone((held >> 32) as u32) {
            entry.store(value, SeqCst);
        }
    }
}

pub fn thread_ended(tid: u32) {
    if let Some((entry, value)) = thread_entry(tid) {
        let _ = entry.compare_exchange(value, 0, SeqCst, SeqCst);
    }
}

/// The threads of process `real` besides its first.
pub fn threads_of(real: u32) -> Vec<u32> {
    let mut all: Vec<u32> = table().map_or_else(Vec::new, |t| {
        t.threads
            .iter()
            .map(|v| v.load(SeqCst))
            .filter(|v| (v >> 32) as u32 == real)
            .map(|v| v as u32)
            .collect()
    });
    all.sort_unstable();
    all
}

/// The living process of this container that has the thread, or is the process, `tid`.
pub fn owner(tid: u32) -> Option<u32> {
    process_of_thread(tid).or_else(|| real(tid).filter(|&p| exist(p)))
}

/// The living process of this container that has `tid` as a thread besides its first.
pub fn process_of_thread(tid: u32) -> Option<u32> {
    let entry = table()?.threads[tid as usize % HISTORY].load(SeqCst);
    let holder = (entry as u32 == tid && entry != 0).then_some((entry >> 32) as u32);
    holder.filter(|&p| exist(p))
}

/// The `oom_score_adj` process `real` was given, if one was written.
pub fn oom_score_adj(real: u32) -> Option<i64> {
    match slot(real)?.adj.load(SeqCst) {
        0 => None,
        v => Some(i64::from(v) - ADJ),
    }
}

/// False if the process is not there any more.
pub fn set_oom_score_adj(real: u32, v: i64) -> bool {
    slot(real).is_some_and(|s| {
        s.adj.store((v + ADJ) as u32, SeqCst);
        true
    })
}

fn register(real: u32, virt: u32) {
    if let Some(t) = table() {
        t.history[virt as usize % HISTORY].store(u64::from(real) << 32 | u64::from(virt), SeqCst);
    }
}

/// The pid the guest sees for Windows process `real`; 0 if it is not the guest's.
pub fn virt(real: u32) -> u32 {
    let Some(t) = table() else { return real };
    if real == self_pid() {
        return my();
    }
    // Free slots have pid 0: it is nobody, the sender outside the namespace.
    if real == 0 {
        return 0;
    }
    let living = t
        .taken()
        .iter()
        .filter(|v| v.pid.load(SeqCst) == real)
        .map(|v| v.vpid.load(SeqCst));
    // If Windows reused the pid, the newest pair wins.
    t.history
        .iter()
        .map(|h| h.load(SeqCst))
        .filter(|&h| (h >> 32) as u32 == real)
        .map(|h| h as u32)
        .chain(living)
        .max()
        .or_else(|| process::child_virt(real))
        .or_else(|| {
            peers().into_iter().find_map(|p| {
                let v = p.taken().iter().find(|v| v.pid.load(SeqCst) == real)?;
                Some(shown(p, v.vpid.load(SeqCst)))
            })
        })
        .unwrap_or(0)
}

/// The Windows process of pid `virt` that the guest uses; `None` if it never existed.
pub fn real(virt: u32) -> Option<u32> {
    let Some(t) = table() else { return Some(virt) };
    let h = t.history[virt as usize % HISTORY].load(SeqCst);
    if virt == 0 {
        return None;
    }
    if h as u32 == virt {
        return Some((h >> 32) as u32);
    }
    let living = t.taken().iter().find_map(|v| {
        let pid = v.pid.load(SeqCst);
        (pid != 0 && pid != u32::MAX && v.vpid.load(SeqCst) == virt).then_some(pid)
    });
    if let Some(pid) = living.or_else(|| process::child_real(virt)) {
        return Some(pid);
    }
    peers().into_iter().find_map(|p| {
        p.taken().iter().find_map(|v| {
            let pid = v.pid.load(SeqCst);
            (pid != 0 && pid != u32::MAX && shown(p, v.vpid.load(SeqCst)) == virt).then_some(pid)
        })
    })
}

/// Puts an init in front of the program, as `docker run --init` does: it takes pid 1 (signals sent
/// to it reach the program, which is its child) and the program becomes pid 2.
pub fn enable_init() {
    let Some(t) = table() else { return };
    if INIT.swap(1, SeqCst) == 1 {
        return;
    }
    t.slots[0].vpid.store(2, SeqCst);
    // tini gives the program a group of its own, in its session.
    t.slots[0].pgid.store(2, SeqCst);
    t.next.store(2, SeqCst);
    register(self_pid(), 2);
    MY_VIRTUAL.store(2, SeqCst);
}

pub fn has_init() -> bool {
    INIT.load(SeqCst) == 1
}

/// This process is the init of its PID namespace (`getpid()` is 1). With `--init` the program is
/// not: docker-init is.
pub fn is_init() -> bool {
    MY_VIRTUAL.load(SeqCst) == 1
}

/// pid_namespaces(7): SIGKILL and SIGSTOP sent from inside a namespace to its init are dropped
/// (`kill` still answers 0). `pid` is the real one. Other signals are dropped by the init itself
/// when it has no handler, whoever sent them (see `signals::without_handler`).
pub fn shielded(pid: u32, signal: u32) -> bool {
    matches!(signal, SIGKILL | SIGSTOP) && virt(pid) == 1
}

/// What docker-init (tini) hands on to the program of a signal that reaches pid 1: not those it
/// leaves for its own faults and terminal reads, nor SIGCHLD. SIGSTOP would stop only itself.
fn init_forwards(signal: u32) -> bool {
    const SIGSYS: u32 = 31;
    const SIGTTIN: u32 = 21;
    const SIGTTOU: u32 = 22;
    !matches!(
        signal,
        SIGILL
            | SIGTRAP
            | SIGABRT
            | SIGBUS
            | SIGFPE
            | SIGSEGV
            | SIGCHLD
            | SIGSTOP
            | SIGTTIN
            | SIGTTOU
            | SIGSYS
    )
}

/// A signal a process of the container sends to the process it knows as `pid`.
pub fn guest_signal(pid: u32, info: Info) -> i64 {
    if pid == 1 && has_init() {
        // docker-init cannot be killed from inside.
        if info.signal == SIGKILL || !init_forwards(info.signal) {
            return 0;
        }
        return send_signal(root(), info);
    }
    match real(pid) {
        None => -ESRCH,
        Some(r) if shielded(r, info.signal) => 0,
        Some(r) => send_signal(r, info),
    }
}

/// A signal from outside the container (`kill -s`, `stop`): it goes to pid 1 alone, from a
/// parent namespace, so the sender's pid is 0.
pub fn container_signal(signal: u32) {
    // SIGKILL of docker-init takes the whole namespace with it.
    if has_init() && !init_forwards(signal) {
        return;
    }
    send_signal(root(), Info::new(signal, SI_USER, 0));
}

/// The pid of this process, as the guest sees it.
pub fn my() -> u32 {
    match MY_VIRTUAL.load(SeqCst) {
        0 => self_pid(),
        v => v,
    }
}

/// Creates the process event and the thread that brings in signals from the others; hooks up the console.
fn listen() {
    let Some(t) = table() else { return };
    // It starts set: what was asked of this process before it was there, as to stop, is seen to.
    // SAFETY: NUL-terminated name; auto-reset event.
    let e = unsafe {
        CreateEventW(
            std::ptr::null(),
            0,
            1,
            name_event(t.root.load(SeqCst), self_pid()).as_ptr(),
        )
    };
    EVENT.store(e as usize, SeqCst);
    let r = std::thread::Builder::new()
        .stack_size(64 << 10)
        .spawn(move || {
            let e = EVENT.load(SeqCst) as HANDLE;
            // How long to wait before poking again the threads that did not look yet, in ms.
            let mut again = INFINITE;
            loop {
                // SAFETY: process event.
                let came = unsafe { WaitForSingleObject(e, again) };
                if came == WAIT_TIMEOUT {
                    let _p = threads::port_host();
                    threads::insist();
                    again = if threads::unheeded() {
                        (again * 2).min(16)
                    } else {
                        INFINITE
                    };
                    continue;
                }
                if came != WAIT_OBJECT_0 {
                    return;
                }
                halt_or_go_on();
                let _p = threads::port_host();
                receive();
                // Orphans given to a subreaper ring the same bell. Not in `receive`, which
                // `wait` calls holding the list of children.
                crate::process::adopt_given();
                if crate::ports::detached() {
                    crate::files::leave_published();
                }
                again = if threads::unheeded() { 1 } else { INFINITE };
            }
        });
    match r {
        Ok(thread) => threads::answers_others(&thread),
        Err(_) => crate::trace!("no thread to receive signals from other processes"),
    }
    // SAFETY: function with the console handler's signature.
    unsafe { SetConsoleCtrlHandler(Some(console), 1) };
}

unsafe extern "system" fn console(event: u32) -> BOOL {
    let signal = match event {
        CTRL_C_EVENT => SIGINT,
        CTRL_BREAK_EVENT => SIGQUIT,
        CTRL_CLOSE_EVENT => SIGHUP,
        _ => SIGTERM,
    };
    let _p = threads::port_host();
    if signal == SIGHUP && crate::tty::hang_up() {
        // What the program does about it, until Windows ends this.
        if is_init() && signals::takes_default(SIGHUP) {
            process::die_by_signal(SIGHUP);
        }
        drop(_p);
        loop {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    // Ctrl+C and the like are the user's terminal ending the run, as it ends a Docker client: an
    // init without a handler would drop them as signals and, with no other process of Elfo
    // above it, nothing would end it.
    if is_init() && signals::takes_default(signal) {
        process::die_by_signal(signal);
    }
    signals::send(Info::new(signal, 128, 0));
    1
}

/// Whoever is moving signals from the slot to the queue: the next one waits for it to finish.
static RECEIVING: Mutex<()> = Mutex::new(());

/// Moves the signals left in this process's slot to its queue. Also called before
/// counting a child's end: what it sent before exiting arrives first, as on Linux.
pub fn receive() {
    let Some(t) = table() else { return };
    crate::ptrace::tracee::look();
    receive_signals(t);
    if t.slots[MY.load(SeqCst)].warning_mq.swap(0, SeqCst) != 0 {
        crate::sysv::delivery_warnings_mq();
    }
    let looks = &t.slots[MY.load(SeqCst)].warning_memory;
    if looks.load(SeqCst) == RUNG {
        let serving = crate::vmaccess::serve() & crate::procpeer::serve();
        looks.store(if serving { SERVING } else { REFUSED }, SeqCst);
    }
}

const RUNG: u32 = 1;
const SERVING: u32 = 2;
const REFUSED: u32 = 3;

/// Whether a process answers the others that look into it (see `peer::ask_process`).
pub enum Peer {
    Rung,
    Serving,
    /// Gone, or Windows gave it no pipe.
    Refused,
}

/// Rings process `pid` to answer for itself, unless it already does or cannot.
pub fn ring_for_memory(pid: u32) -> Peer {
    let Some((t, v)) = find(pid) else {
        return Peer::Refused;
    };
    match v.warning_memory.compare_exchange(0, RUNG, SeqCst, SeqCst) {
        Err(SERVING) => return Peer::Serving,
        Err(REFUSED) => return Peer::Refused,
        // Rung again: the event may not have been there the first time.
        _ => {}
    }
    ring(t, pid);
    Peer::Rung
}

/// Has the thread that brings in the signals poke again whoever does not look at its own.
pub fn insist() {
    // SAFETY: event of this process (without one the call only fails).
    unsafe { SetEvent(EVENT.load(SeqCst) as HANDLE) };
}

/// Wakes process `pid`, to take the orphans given to it.
pub fn wake(pid: u32) {
    if let Some((t, _)) = find(pid) {
        ring(t, pid);
    }
}

/// Who traces whom in the container.
pub fn tracees() -> Option<&'static crate::ptrace::table::Table> {
    table().map(|t| &t.tracees)
}

/// The name of the event of an entry of [`tracees`]. No process has such a pid.
pub fn event_of_tracee(k: u32) -> Vec<u16> {
    name_event(table().map_or(0, |t| t.root.load(SeqCst)), 1 << 31 | k)
}

/// Tells process `pid` what happened to a thread it traces.
pub fn notify(pid: u32, info: Info) {
    send_to(pid, info);
}

/// The signal that has this process stopped.
pub fn stopped_by() -> Option<u32> {
    let s = slot(self_pid())?.stop.load(SeqCst);
    (s & !CONTINUED != 0).then_some(s & 0xff)
}

/// Wakes the thread that brings in the signals of process `pid`, of table `t`.
fn ring(t: &Table, pid: u32) {
    // SAFETY: NUL-terminated name; handle opened and closed here.
    unsafe {
        let name = name_event(t.root.load(SeqCst), pid);
        let e = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
        if !e.is_null() {
            SetEvent(e);
            CloseHandle(e);
        }
    }
}

/// Wakes process `pid`, of the container of root `root`, to deliver its `mq_notify` notices.
pub fn warn_mq(root: u32, pid: u32) {
    let Some(mine) = table() else { return };
    let t = if mine.root.load(SeqCst) == root {
        Some(mine)
    } else {
        open_table(root)
    };
    let Some(t) = t else { return };
    let Some(v) = t.taken().iter().find(|v| v.pid.load(SeqCst) == pid) else {
        return;
    };
    v.warning_mq.store(1, SeqCst);
    ring(t, pid);
}

fn receive_signals(t: &Table) {
    let _guard = RECEIVING.lock().expect("receiving mutex poisoned");
    let v = &t.slots[MY.load(SeqCst)];
    let mut bits = v.pending.swap(0, SeqCst);
    while bits != 0 {
        let signal = bits.trailing_zeros() + 1;
        bits &= bits - 1;
        let i = signal as usize;
        signals::send(Info {
            signal,
            code: v.code[i].load(SeqCst) as i32,
            virt: 0,
            pid: v.sender[i].load(SeqCst),
            value: v.value[i].load(SeqCst),
        });
        // After it is queued, and counted.
        v.passing.fetch_and(!(1 << i >> 1), SeqCst);
    }
}

pub fn alive(pid: u32) -> bool {
    // SAFETY: opens only to query; handle closed right after.
    unsafe {
        let h = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        );
        if h.is_null() {
            return false;
        }
        let r = WaitForSingleObject(h, 0) != WAIT_OBJECT_0;
        CloseHandle(h);
        r
    }
}

/// Frees the slot of `pid`, which was seen dead: only if it is still its own. It may have left the
/// slot by itself since it was found there, and a fork have taken it for a new process, which
/// would run with no slot, unknown to all who ask which processes there are.
fn free(v: &Slot, pid: u32) {
    let _ = v.pid.compare_exchange(pid, 0, SeqCst, SeqCst);
}

/// The table that has process `pid` (this container's or a peer's) and its slot.
fn find(pid: u32) -> Option<(&'static Table, &'static Slot)> {
    let t = table()?;
    let in_table = |t: &'static Table| {
        let v = t.taken().iter().find(|v| v.pid.load(SeqCst) == pid)?;
        Some((t, v))
    };
    if let Some((t, v)) = in_table(t) {
        // Whoever fell without notice frees the slot here.
        if pid != self_pid() && !alive(pid) {
            free(v, pid);
            return None;
        }
        return Some((t, v));
    }
    // Of another container the slot is left alone: a refused query is not a dead process.
    peers()
        .into_iter()
        .find_map(in_table)
        .filter(|_| !gone(pid))
}

/// The process certainly does not exist (not merely closed to this one).
pub fn gone(pid: u32) -> bool {
    // SAFETY: opens only to query; handle closed right after.
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if h.is_null() {
            return GetLastError() == ERROR_INVALID_PARAMETER;
        }
        let r = WaitForSingleObject(h, 0) == WAIT_OBJECT_0;
        CloseHandle(h);
        r
    }
}

/// Whether Windows is taking process `pid` down. Killed while the machine is busy, it stays for as
/// long as its threads take to be given a processor to end on, and does nothing more.
pub fn falling(pid: u32) -> bool {
    /// `ProcessBasicInformation`, in the extended form that has the flags.
    const BASIC: u32 = 0;
    /// `IsProcessDeleting`.
    const DELETING: u32 = 1 << 2;
    #[repr(C)]
    struct Extended {
        size: usize,
        basic: PROCESS_BASIC_INFORMATION,
        flags: u32,
    }
    // SAFETY: opens only to query, into a structure of the size it says; closed right after.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return false;
        }
        let mut info: Extended = std::mem::zeroed();
        info.size = size_of::<Extended>();
        let (at, size) = ((&raw mut info).cast(), info.size as u32);
        let st = NtQueryInformationProcess(h, BASIC, at, size, std::ptr::null_mut());
        CloseHandle(h);
        st >= 0 && info.flags & DELETING != 0
    }
}

fn slot(pid: u32) -> Option<&'static Slot> {
    find(pid).map(|(_, v)| v)
}

// Tasks ------------------------------------------------------------------------
//
// Linux's pids controller counts tasks: each process of the table is one, plus its other threads.

fn tasks_in(t: &Table) -> u64 {
    let living: u64 = (t.taken().iter())
        .filter(|v| v.pid.load(SeqCst) != 0)
        .map(|v| 1 + u64::from(v.extra.load(SeqCst)))
        .sum();
    living + unreaped::users(t).count() as u64
}

/// The tasks of the real user `uid`: its processes, their threads and its zombies.
fn user_tasks(t: &Table, uid: u32) -> u64 {
    let living: u64 = (t.taken().iter())
        .filter(|v| v.pid.load(SeqCst) != 0 && v.uid.load(SeqCst) == uid)
        .map(|v| 1 + u64::from(v.extra.load(SeqCst)))
        .sum();
    living + unreaped::users(t).filter(|&u| u == uid).count() as u64
}

/// `RLIMIT_NPROC`, as `copy_process` checks it: the tasks of the real user, the new one among
/// them. Root and who may override resource limits are not held to it.
fn past_nproc(t: &Table) -> bool {
    const CAP_SYS_ADMIN: usize = 21;
    const CAP_SYS_RESOURCE: usize = 24;
    let (limit, uid) = (crate::limits::nproc(), crate::cred::ids()[0]);
    if limit == crate::limits::INFINITY
        || uid == 0
        || crate::caps::has(CAP_SYS_ADMIN)
        || crate::caps::has(CAP_SYS_RESOURCE)
        || user_tasks(t, uid) <= limit
    {
        return false;
    }
    free_gone(t);
    user_tasks(t, uid) > limit
}

/// The user this process changed to had more tasks than `RLIMIT_NPROC` (Linux's
/// `PF_NPROC_EXCEEDED`): set*uid does not fail for it, the next `execve` does.
static EXCEEDED: AtomicBool = AtomicBool::new(false);

/// The real user of this process changed, and the table knows it. As `flag_nproc_exceeded`, which
/// counts before the change: the tasks of this process are not among those of the new user.
pub fn user_changed() {
    let (limit, uid) = (crate::limits::nproc(), crate::cred::ids()[0]);
    let over = limit != crate::limits::INFINITY
        && uid != 0
        && table().is_some_and(|t| {
            let mine = 1 + u64::from(t.slots[MY.load(SeqCst)].extra.load(SeqCst));
            let others = || user_tasks(t, uid).saturating_sub(mine);
            others() > limit && {
                free_gone(t);
                others() > limit
            }
        });
    EXCEEDED.store(over, SeqCst);
}

/// Whether `execve` fails with EAGAIN: the limit was past at the change of user and still is.
pub fn too_many_for_exec() -> bool {
    if !EXCEEDED.load(SeqCst) {
        return false;
    }
    let (limit, uid) = (crate::limits::nproc(), crate::cred::ids()[0]);
    let over = table().is_some_and(|t| {
        user_tasks(t, uid) > limit && {
            free_gone(t);
            user_tasks(t, uid) > limit
        }
    });
    EXCEEDED.store(over, SeqCst);
    over
}

pub fn set_subreaper(on: bool) {
    if let Some(t) = table() {
        t.slots[MY.load(SeqCst)]
            .subreaper
            .store(u32::from(on), SeqCst);
    }
}

pub fn is_subreaper() -> bool {
    table().is_some_and(|t| t.slots[MY.load(SeqCst)].subreaper.load(SeqCst) != 0)
}

/// The nearest ancestor of this process that is a child subreaper.
pub fn subreaper_above() -> Option<u32> {
    let mut at = self_pid();
    // Bounded: a pid taken again could make a ring of the chain.
    for _ in 0..SLOTS {
        if apart(at) {
            break;
        }
        let pid = ppid_real(at);
        // The first process of another container is the reaper itself.
        if pid == 1 || find_slot(table()?, pid).is_none() {
            break;
        }
        if slot(pid)?.subreaper.load(SeqCst) != 0 {
            return Some(pid);
        }
        at = pid;
    }
    None
}

/// Pid 1, when it is a program that takes orphans: docker-init needs no help, and who shares the
/// PID namespace of another container is not its first process.
fn first_reaper() -> Option<u32> {
    Some(root()).filter(|&r| virt(r) == 1)
}

/// Who takes orphans.
#[derive(Clone, Copy)]
pub struct Reaper {
    /// Their parent from then on.
    pub parent: u32,
    /// Who holds their handles: the parent or, when it is the first process of another container,
    /// the first of this one (see `across`).
    pub by: u32,
}

impl Reaper {
    fn itself(pid: u32) -> Self {
        Self {
            parent: pid,
            by: pid,
        }
    }
}

/// Who takes the orphans of this process: the nearest child subreaper above it, or pid 1.
pub fn reaper_above() -> Option<Reaper> {
    (subreaper_above().or_else(first_reaper))
        .map(Reaper::itself)
        .or_else(across::reaper)
        .filter(|r| r.parent != self_pid())
}

/// Who takes those of a child of this process.
pub fn reaper_from_here() -> Option<Reaper> {
    let me = self_pid();
    if is_subreaper() || first_reaper() == Some(me) {
        return Some(Reaper::itself(me));
    }
    reaper_above()
}

/// The running processes whose parent is `dead`, a child of this one that was killed, or, with no
/// subreaper to take them, any other that is gone: (real pid, guest pid, parent).
pub fn left_by(dead: u32) -> Vec<(u32, u32, u32)> {
    let Some(t) = table() else {
        return Vec::new();
    };
    let subreapers = t.taken().iter().any(|v| v.subreaper.load(SeqCst) != 0);
    let (me, first) = (self_pid(), root());
    // Looked at once: one that ends meanwhile still is a parent here, and an orphan itself.
    let running = pids();
    (t.taken().iter())
        .filter_map(|v| {
            let (pid, parent) = (v.pid.load(SeqCst), v.ppid.load(SeqCst));
            if pid == 0 || pid == u32::MAX || pid == me || pid == first {
                return None;
            }
            // A slot still being filled may name the parent of who had it before.
            let left = parent == dead || !subreapers && parent > 1 && !running.contains(&parent);
            (left && running.contains(&pid)).then(|| (pid, v.vpid.load(SeqCst), parent))
        })
        .collect()
}

/// `pid`, a child of `from`, becomes one of `to`: false if it no longer was.
pub fn claim(pid: u32, from: u32, to: u32) -> bool {
    let mine = slot(pid).is_some_and(|v| v.ppid.compare_exchange(from, to, SeqCst, SeqCst).is_ok());
    if mine {
        pass(pid, from, to);
    }
    mine
}

/// Gives a child of this process, running or a zombie, to `to`, in whose handle table (that of
/// `to.by`) `process` and `done` already are. False when too many are on their way.
pub fn give_to(to: Reaper, pid: u32, virt: u32, process: u64, done: u64) -> bool {
    let Some(t) = table() else { return false };
    let free = |a: &Adoption| {
        let old = a.to.load(SeqCst);
        let unused = old == 0 || (old != u32::MAX && slot(old).is_none());
        unused && a.to.compare_exchange(old, u32::MAX, SeqCst, SeqCst).is_ok()
    };
    let Some(a) = t.adoptions.iter().find(|a| free(a)) else {
        return false;
    };
    a.pid.store(pid, SeqCst);
    a.virt.store(virt, SeqCst);
    a.process.store(process, SeqCst);
    a.done.store(done, SeqCst);
    a.parent.store(to.parent, SeqCst);
    if let Some(v) = slot(pid) {
        v.ppid.store(to.parent, SeqCst);
    }
    pass(pid, self_pid(), to.parent);
    a.to.store(to.by, SeqCst);
    true
}

/// A child given to this process: (real pid, guest pid, parent, process handle, end event).
pub fn take_given() -> Option<(u32, u32, u32, u64, u64)> {
    let t = table()?;
    let me = self_pid();
    let a = t.adoptions.iter().find(|a| {
        a.to.load(SeqCst) == me && a.to.compare_exchange(me, u32::MAX, SeqCst, SeqCst).is_ok()
    })?;
    let got = (
        a.pid.load(SeqCst),
        a.virt.load(SeqCst),
        a.parent.load(SeqCst),
        a.process.load(SeqCst),
        a.done.load(SeqCst),
    );
    a.to.store(0, SeqCst);
    Some(got)
}

fn find_slot(t: &Table, pid: u32) -> Option<&Slot> {
    t.taken().iter().find(|v| v.pid.load(SeqCst) == pid)
}

/// How many signals wait in the queue of this process.
pub fn set_queued(n: usize) {
    if let Some(t) = table() {
        t.slots[MY.load(SeqCst)].queued.store(n as u32, SeqCst);
    }
}

/// The signals queued for the real user of this process, in all its processes (`SigQ`).
pub fn queued_signals() -> u64 {
    let Some(t) = table() else { return 0 };
    queued_of(t, t.slots[MY.load(SeqCst)].uid.load(SeqCst))
}

fn queued_of(t: &Table, uid: u32) -> u64 {
    (t.taken().iter())
        .filter(|v| v.uid.load(SeqCst) == uid)
        .map(|v| (v.pid.load(SeqCst), v.queued.load(SeqCst)))
        .filter(|&(pid, n)| n != 0 && slot(pid).is_some())
        .map(|(_, n)| u64::from(n))
        .sum()
}

pub fn set_sigpending_limit(limit: u64) {
    if let Some(t) = table() {
        t.slots[MY.load(SeqCst)]
            .sigpending
            .store(limit.saturating_add(1), SeqCst);
    }
}

/// How long a real-time signal waits for the one before it to be taken from the slot.
const PASSING: Duration = Duration::from_secs(1);

/// The real user of this process changed, or is being told for the first time.
pub fn set_uid(uid: u32) {
    let Some(t) = table() else { return };
    t.slots[MY.load(SeqCst)].uid.store(uid, SeqCst);
    unreaped::set_uid(t, uid);
}

pub fn set_deadline_bandwidth(bandwidth: u64) {
    if let Some(t) = table() {
        t.slots[MY.load(SeqCst)].deadline.store(bandwidth, SeqCst);
    }
}

/// The bandwidth the SCHED_DEADLINE threads of the other processes have.
pub fn deadline_bandwidth_of_others() -> u64 {
    let Some(t) = table() else { return 0 };
    let me = MY.load(SeqCst);
    (t.taken().iter().enumerate())
        .filter(|(i, v)| *i != me && v.deadline.load(SeqCst) != 0)
        .filter(|(_, v)| !matches!(v.pid.load(SeqCst), 0 | u32::MAX))
        .filter(|(_, v)| !gone(v.pid.load(SeqCst)))
        .map(|(_, v)| v.deadline.load(SeqCst))
        .sum()
}

/// The real user of process `pid`.
pub fn uid_of(pid: u32) -> Option<u32> {
    find(pid).map(|(_, v)| v.uid.load(SeqCst))
}

/// Frees the slots of the processes that fell without saying so.
fn free_gone(t: &Table) {
    for v in t.taken() {
        let pid = v.pid.load(SeqCst);
        if pid != 0 && pid != u32::MAX && pid != self_pid() && gone(pid) {
            let _ = v.pid.compare_exchange(pid, 0, SeqCst, SeqCst);
        }
    }
}

pub fn set_pids_max(max: Option<i64>) {
    if let Some(t) = table() {
        t.pids_max
            .store(max.and_then(|m| u64::try_from(m).ok()).unwrap_or(0), SeqCst);
    }
}

/// One more task, charged to this process: before a thread is made, or for the time a fork takes
/// to have its slot. False when the limit does not leave room for it.
pub fn add_task() -> bool {
    let Some(t) = table() else { return true };
    let mine = &t.slots[MY.load(SeqCst)].extra;
    mine.fetch_add(1, SeqCst);
    let max = t.pids_max.load(SeqCst);
    let mut n = tasks_in(t);
    if max != 0 && n > max {
        free_gone(t);
        n = tasks_in(t);
        if n > max {
            drop_task();
            t.tasks_refused.fetch_add(1, SeqCst);
            return false;
        }
    }
    if past_nproc(t) {
        drop_task();
        return false;
    }
    EXCEEDED.store(false, SeqCst);
    t.tasks_peak.fetch_max(n, SeqCst);
    true
}

pub fn drop_task() {
    // Each one follows an `add_task` of this process.
    if let Some(t) = table() {
        t.slots[MY.load(SeqCst)].extra.fetch_sub(1, SeqCst);
    }
}

/// `execve` left this process with one thread.
pub fn one_task() {
    if let Some(t) = table() {
        t.slots[MY.load(SeqCst)].extra.store(0, SeqCst);
    }
}

/// What `/sys/fs/cgroup/pids.*` show: current, maximum (0 = none), peak and refusals.
pub fn tasks() -> (u64, u64, u64, u64) {
    let Some(t) = table() else {
        return (1, 0, 1, 0);
    };
    free_gone(t);
    let n = tasks_in(t);
    (
        n,
        t.pids_max.load(SeqCst),
        t.tasks_peak.fetch_max(n, SeqCst).max(n),
        t.tasks_refused.load(SeqCst),
    )
}

/// The tasks of the container whose first process is `root`, for a process outside of it. The
/// table is not kept: another container may have the same `root` later.
pub fn tasks_of(root: u32) -> u64 {
    let name = name_table(root);
    let inside = name.in_sandbox().and_then(|n| section::shared(&n));
    let Some(table) = inside.or_else(|| section::shared(&name)) else {
        return 0;
    };
    // SAFETY: just mapped, all atomics, and unmapped only here, after the last use.
    unsafe {
        let t = &*table;
        let tasks = (t.taken().iter())
            .filter(|v| {
                let pid = v.pid.load(SeqCst);
                pid != 0 && pid != u32::MAX && !gone(pid)
            })
            .map(|v| 1 + u64::from(v.extra.load(SeqCst)))
            .sum::<u64>()
            + unreaped::users(t).count() as u64;
        section::unmap(table as u64);
        tasks
    }
}

/// Before the fork: a slot for the child (marked `u32::MAX` until it has a pid), with all that it
/// has from its parent. `apart` is a process that comes from outside (`exec`, a health check): it
/// leads a session of its own, as runc's `setsid` gives it, and a signal to its group does not
/// reach the first process's. Its parent is outside the container: it has PPid 0 there and tells
/// nobody in it of its stops.
pub fn reserve(apart: bool) -> Option<usize> {
    let t = table()?;
    let free_slot = |v: &Slot| v.pid.compare_exchange(0, u32::MAX, SeqCst, SeqCst).is_ok();
    // Signals left for whoever used the slot before do not pass to the child.
    let clear = |i: usize| {
        unreaped::leave_slot(t, i);
        t.slots[i].pending.store(0, SeqCst);
        t.slots[i].extra.store(0, SeqCst);
        t.slots[i].warning_memory.store(0, SeqCst);
        t.slots[i].subreaper.store(0, SeqCst);
        t.slots[i].apart.store(u32::from(apart), SeqCst);
        t.slots[i].queued.store(0, SeqCst);
        t.slots[i].passing.store(0, SeqCst);
        t.slots[i].deadline.store(0, SeqCst);
        t.slots[i].leaving.store(0, SeqCst);
        t.slots[i].freezer.store(0, SeqCst);
        t.slots[i].ppid.store(0, SeqCst);
        t.slots[i].stop.store(0, SeqCst);
        t.slots[i].warning_mq.store(0, SeqCst);
        t.slots[i].used.iter().for_each(|n| n.store(0, SeqCst));
        // Until it publishes its own, /proc shows the copy of its parent that it is.
        let (mine, new) = (&t.slots[MY.load(SeqCst)].record, &t.slots[i].record);
        let words = 1 + (mine[0].load(SeqCst) as usize).div_ceil(8);
        for (to, from) in new.iter().zip(mine).take(words) {
            to.store(from.load(SeqCst), SeqCst);
        }
        i
    };
    let number = |i: usize| {
        let (p, v, id) = (&t.slots[MY.load(SeqCst)], &t.slots[i], new_id());
        v.vpid.store(id, SeqCst);
        let own = |of_parent: u32| if apart { id } else { of_parent };
        v.pgid.store(own(p.pgid.load(SeqCst)), SeqCst);
        v.sid.store(own(p.sid.load(SeqCst)), SeqCst);
        v.adj.store(p.adj.load(SeqCst), SeqCst);
        v.uid.store(p.uid.load(SeqCst), SeqCst);
        v.sigpending.store(p.sigpending.load(SeqCst), SeqCst);
        t.taken.fetch_max(i + 1, SeqCst);
        i
    };
    if let Some(i) = t.slots.iter().position(free_slot) {
        return Some(number(clear(i)));
    }
    for v in t.taken() {
        let pid = v.pid.load(SeqCst);
        if pid != u32::MAX && !alive(pid) {
            free(v, pid);
        }
    }
    t.slots.iter().position(free_slot).map(clear).map(number)
}

/// The child of slot `i` exists. Both it and its parent say so. Nothing else is written here: one
/// of the two may come late, when the child was already stopped or changed its group.
pub fn was_born(i: usize, child: u32, parent: u32) {
    let Some(t) = table() else { return };
    let v = &t.slots[i];
    // The second leaves the parent as it finds it: the first may have ended already, and the
    // child been given to another.
    let _ = v.ppid.compare_exchange(0, parent, SeqCst, SeqCst);
    let first = (v.pid.compare_exchange(u32::MAX, child, SeqCst, SeqCst)).is_ok();
    if first || v.pid.load(SeqCst) == child {
        register(child, v.vpid.load(SeqCst));
    }
}

pub fn give_up(i: usize) {
    if let Some(t) = table() {
        t.slots[i].pid.store(0, SeqCst);
    }
}

/// In the fork child: starts using the reserved slot.
pub fn in_child(i: usize) {
    // SAFETY: inherited handle of the parent's event.
    unsafe { CloseHandle(EVENT.swap(0, SeqCst) as HANDLE) };
    MY.store(i, SeqCst);
    if let Some(t) = table() {
        MY_VIRTUAL.store(t.slots[i].vpid.load(SeqCst), SeqCst);
    }
    crate::procfs::publish();
    listen();
    // Signals that arrived before the event existed.
    receive();
}

/// The end of this process begins, with this code. As in Linux, it is settled before anything the
/// process holds is let go, and a signal that comes later does not change it. Answers the code
/// that counts: that of the first thread to end the process.
pub fn leaves(code: u32) -> u32 {
    let Some(t) = table() else { return code };
    let pid = u64::from(self_pid()) << 32;
    let entry = &t.slots[MY.load(SeqCst)].leaving;
    match entry.compare_exchange(0, pid | u64::from(code), SeqCst, SeqCst) {
        Err(e) if e & !u64::from(u32::MAX) == pid => e as u32,
        _ => code,
    }
}

/// The code process `pid` is ending with, once its end has begun.
fn leaving(pid: u32) -> Option<u32> {
    let e = slot(pid)?.leaving.load(SeqCst);
    ((e >> 32) as u32 == pid).then_some(e as u32)
}

/// Records the exit code for the parent. False when there is no table to record it in.
pub fn ended(code: u32) -> bool {
    let Some(t) = table() else { return false };
    let v = MY_VIRTUAL.load(SeqCst) as usize;
    let entry = u64::from(self_pid()) << 32 | u64::from(code);
    t.ends[v % HISTORY].store(entry, SeqCst);
    unreaped::ends_with(t, code);
    true
}

/// Leaves what this process, which is ending, had of memory in the counts of the container.
pub fn leave_memory() {
    if let Some(t) = table() {
        // The killer looks four times a second when there is no limit: what a large one had
        // meanwhile adds to what the others have.
        const LARGE: usize = 16 << 20;
        let (mut peak, faults) = crate::oom::own_peak();
        if peak > LARGE {
            let c = crate::oom::own_exactly();
            let me = self_pid();
            let others: Vec<u32> = pids().into_iter().filter(|&p| p != me).collect();
            let o = crate::oom::together(&others);
            peak = o.private + o.shared.max(c.shared) + c.peak.saturating_sub(c.shared);
        }
        if let Some(most) = crate::limits::num("memory").filter(|m| *m > 0) {
            peak = peak.min(most as usize);
        }
        t.memory_peak.fetch_max(peak as u64, SeqCst);
        t.faults.fetch_add(faults, SeqCst);
    }
}

/// `(peak, faults)` of the processes that ended.
pub fn left_memory() -> (u64, u64) {
    table().map_or((0, 0), |t| {
        (t.memory_peak.load(SeqCst), t.faults.load(SeqCst))
    })
}

/// The exit code process `pid`, `virt` for the guest, recorded in `ended`. None if a newer process
/// took the entry.
pub fn exit_of(pid: u32, virt: u32) -> Option<u32> {
    reported(table()?, pid, virt)
}

fn reported(t: &Table, pid: u32, virt: u32) -> Option<u32> {
    let e = t.ends[virt as usize % HISTORY].load(SeqCst);
    ((e >> 32) as u32 == pid).then_some(e as u32)
}

/// When the first process of the container ends, the kernel kills what is left of its PID
/// namespace: nothing of the container runs on after it. Containers that share the namespace are
/// left alone. One that was already ending does so by itself, with the code it had.
pub fn end_others() {
    /// For one that does not get to its end: it is ended from here, with that code.
    const TO_LEAVE: Duration = Duration::from_secs(2);
    let start = Instant::now();
    let Some(t) = table() else { return };
    let me = self_pid();
    if t.root.load(SeqCst) != me {
        return;
    }
    // A slot taken for a child that is still being born has no pid yet, and stays so if the parent
    // was killed before it made the child: waited for only so long.
    let mut unborn = 100;
    for _ in 0..5000 {
        let (mut running, mut reserved) = (false, false);
        for v in t.taken() {
            match v.pid.load(SeqCst) {
                u32::MAX => reserved = true,
                p if p != 0 && p != me && !gone(p) => {
                    running = true;
                    match leaving(p) {
                        Some(code) if start.elapsed() > TO_LEAVE => finish_off(p, code),
                        _ => {
                            send_signal(p, Info::new(SIGKILL, SI_USER, me));
                        }
                    }
                }
                _ => {}
            }
        }
        if !running {
            if !reserved || unborn == 0 {
                return;
            }
            unborn -= 1;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn finish_off(pid: u32, code: u32) {
    // SAFETY: process in the tree; handle closed right after.
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !h.is_null() {
            TerminateProcess(h, code);
            CloseHandle(h);
        }
    }
}

/// SIGKILL of the whole container from outside (`kill`, the end of `stop`'s grace period). Each
/// process is told to end by itself, so that what it holds is given back and what it wrote is
/// kept, as the Linux kernel does for a killed process; the first one goes last.
pub fn teardown() -> ! {
    let me = self_pid();
    let others: Vec<u32> = pids().into_iter().filter(|&p| p != me).collect();
    for &p in &others {
        proceed(p);
        send_to(p, Info::new(SIGKILL, SI_USER, 0));
    }
    for _ in 0..1000 {
        if others.iter().all(|&p| gone(p)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    process::exit(128 + u64::from(SIGKILL))
}

/// On process exit.
pub fn left() {
    if let Some(t) = table() {
        let v = &t.slots[MY.load(SeqCst)];
        let _ = v.pid.compare_exchange(self_pid(), 0, SeqCst, SeqCst);
    }
}

/// The pid of the process that started the tree.
pub fn root() -> u32 {
    table().map_or_else(self_pid, |t| t.root.load(SeqCst))
}

pub fn exist(pid: u32) -> bool {
    slot(pid).is_some()
}

/// Stores this process's record for the others; what does not fit is cut.
pub fn publish(data: &[u8]) {
    let Some(t) = table() else { return };
    let words = &t.slots[MY.load(SeqCst)].record;
    let data = &data[..data.len().min((RECORD_WORDS - 1) * 8)];
    words[0].store(0, SeqCst);
    for (w, chunk) in words[1..].iter().zip(data.chunks(8)) {
        let mut b = [0u8; 8];
        b[..chunk.len()].copy_from_slice(chunk);
        w.store(u64::from_le_bytes(b), SeqCst);
    }
    words[0].store(data.len() as u64, SeqCst);
}

/// The record published by process `pid`, and whether it is stopped.
pub fn record(pid: u32) -> Option<(Vec<u8>, bool)> {
    let v = slot(pid)?;
    // Empty while the process writes it.
    let mut tries = 0;
    while v.record[0].load(SeqCst) == 0 && tries < 1000 && v.pid.load(SeqCst) == pid {
        std::thread::yield_now();
        tries += 1;
    }
    let len = (v.record[0].load(SeqCst) as usize).min((RECORD_WORDS - 1) * 8);
    let mut data: Vec<u8> = v.record[1..]
        .iter()
        .take(len.div_ceil(8))
        .flat_map(|w| w.load(SeqCst).to_le_bytes())
        .collect();
    data.truncate(len);
    let stop = v.stop.load(SeqCst);
    Some((data, stop != 0 && stop & (CONTINUED | ASKED) == 0))
}

pub fn pids() -> Vec<u32> {
    table().map_or_else(Vec::new, |t| {
        t.taken()
            .iter()
            .map(|v| v.pid.load(SeqCst))
            .filter(|&p| p != 0 && p != u32::MAX)
            .filter(|&p| slot(p).is_some())
            .collect()
    })
}

/// The processes of the container whose first process is `root`.
pub fn pids_of(root: u32) -> Vec<u32> {
    open_table(root).map_or_else(Vec::new, |t| {
        t.taken()
            .iter()
            .map(|v| v.pid.load(SeqCst))
            .filter(|&p| p != 0 && p != u32::MAX && !gone(p))
            .collect()
    })
}

/// The processes the namespace shows: this container's and the peers'.
pub fn visible() -> Vec<u32> {
    let mut all = pids();
    for p in peers() {
        all.extend(
            p.taken()
                .iter()
                .map(|v| v.pid.load(SeqCst))
                .filter(|&pid| pid != 0 && pid != u32::MAX && !gone(pid)),
        );
    }
    all
}

/// The processes of this container whose parent ended: nobody is told when they end.
pub fn orphans() -> Vec<u32> {
    let me = self_pid();
    pids()
        .into_iter()
        .filter(|&p| p != me && p != root() && ppid_real(p) == 1)
        .collect()
}

/// Whether the parent of `pid` is outside the container (see [`was_born`]).
fn apart(pid: u32) -> bool {
    slot(pid).is_some_and(|v| v.apart.load(SeqCst) != 0)
}

/// The Windows pid of the parent, while it is a process of the container.
pub fn parent(pid: u32) -> Option<u32> {
    Some(ppid_real(pid)).filter(|&p| p != 1 && !apart(pid))
}

/// Whether process `pid` is `above` or descends from it (`task_is_descendant` of Yama).
pub fn descends(pid: u32, above: u32) -> bool {
    let mut at = pid;
    // A chain is no longer than the table.
    for _ in 0..SLOTS {
        if at == above {
            return true;
        }
        if apart(at) {
            return false;
        }
        match ppid_real(at) {
            0 | 1 => return false,
            p => at = p,
        }
    }
    false
}

fn ppid_real(pid: u32) -> u32 {
    let Some(v) = slot(pid) else { return 1 };
    loop {
        let p = v.ppid.load(SeqCst);
        if p == 1 || slot(p).is_some() {
            return p;
        }
        // It may have given this one away before it left.
        if v.ppid.load(SeqCst) == p {
            return 1;
        }
    }
}

/// Parent of the process, as a guest pid: 0 for the first process and for one that came with
/// `exec` (they have no parent inside the container) and 1 when the parent already ended.
pub fn ppid(pid: u32) -> u32 {
    if pid == root() {
        // The first process of a joiner has its parent outside the namespace.
        return u32::from(has_init() && my() < BASE);
    }
    if apart(pid) {
        return 0;
    }
    if find(pid).is_some_and(|(t, _)| t.root.load(SeqCst) == pid) {
        return 0;
    }
    for _ in 0..4 {
        match ppid_real(pid) {
            1 => return 1,
            // 0: it left right now, and its children have another.
            p => match virt(p) {
                0 => {}
                v => return v,
            },
        }
    }
    1
}

pub fn group(pid: u32) -> Option<u32> {
    (find(pid).map(|(t, v)| shown(t, v.pgid.load(SeqCst)))).or_else(|| zombie(pid).map(|z| z.pgid))
}

pub fn session(pid: u32) -> Option<u32> {
    (find(pid).map(|(t, v)| shown(t, v.sid.load(SeqCst)))).or_else(|| zombie(pid).map(|z| z.sid))
}

/// The session of the group `g`, or, with nobody in it, that of the process `g`.
pub fn session_of_group(g: u32) -> Option<u32> {
    (visible().into_iter())
        .find(|&p| group(p) == Some(g))
        .and_then(session)
        .or_else(|| zombies().iter().find(|z| z.pgid == g).map(|z| z.sid))
        .or_else(|| session(real(g)?))
}

/// Whether nobody of the session is left to look after the group `g` (`is_orphaned_pgrp`): no
/// member has a parent in another group of its session. `without`: as if that process had ended.
pub fn orphaned(g: u32, without: Option<u32>) -> bool {
    let looked_after = |p: u32| {
        let above = match ppid_real(p) {
            0 | 1 => root(),
            r if Some(r) == without => root(),
            r => r,
        };
        // docker-init has a group of its own.
        (above == p && has_init())
            || (above != p && group(above) != Some(g) && session(above) == session(p))
    };
    !(visible().into_iter())
        .filter(|&p| Some(p) != without && group(p) == Some(g) && !apart(p))
        .any(looked_after)
}

/// This process is past the point where a signal does something to it.
static LEAVING: AtomicBool = AtomicBool::new(false);

/// The kernel's own signal to every process of the group `g`.
pub fn signal_group(g: u32, signal: u32) {
    let mut targets = visible();
    targets.retain(|&p| group(p) == Some(g));
    if LEAVING.load(SeqCst) {
        targets.retain(|&p| p != self_pid());
    }
    // The process itself last: the signal may kill it.
    targets.sort_by_key(|&p| p == self_pid());
    for p in targets {
        send_signal(p, Info::new(signal, SI_KERNEL, 0));
    }
}

/// The same to one process.
pub fn signal_process(virt: u32, signal: u32) {
    if let Some(p) = real(virt) {
        send_signal(p, Info::new(signal, SI_KERNEL, 0));
    }
}

/// This process is ending (`exit_notify`): its terminal is let go if it led a session, and the
/// groups with stopped processes that lose who looked after them are told to go on and end.
pub fn leave_groups() {
    LEAVING.store(true, SeqCst);
    let me = self_pid();
    crate::files::pty::leader_ends(my(), session(me).unwrap_or(0));
    let mut told = BTreeSet::new();
    let stopped = |p: u32| {
        find(p).is_some_and(
            |(_, v)| matches!(v.stop.load(SeqCst) & !ASKED, s if s != 0 && s & CONTINUED == 0),
        )
    };
    let mine = group(me);
    for p in visible() {
        if p == me || !stopped(p) {
            continue;
        }
        let Some(g) = group(p) else { continue };
        let was_ours = mine == Some(g) || ppid_real(p) == me;
        if was_ours && !orphaned(g, None) && orphaned(g, Some(me)) && told.insert(g) {
            signal_group(g, SIGHUP);
            signal_group(g, SIGCONT);
        }
    }
}

/// setpgid(pid, pgid): the process itself or a child.
pub fn define_group(pid: u32, pgid: u32) -> i64 {
    let pid = if pid == 0 { my() } else { pid };
    let pgid = if pgid == 0 { pid } else { pgid };
    let Some(real) = real(pid) else { return -ESRCH };
    let Some(v) = slot(real) else { return -ESRCH };
    if real != self_pid() && v.ppid.load(SeqCst) != self_pid() {
        return -ESRCH;
    }
    if v.sid.load(SeqCst) == pid {
        return -EPERM;
    }
    v.pgid.store(pgid, SeqCst);
    0
}

pub fn new_session() -> i64 {
    let Some(v) = slot(self_pid()) else {
        return i64::from(my());
    };
    if v.pgid.load(SeqCst) == my() {
        return -EPERM;
    }
    v.pgid.store(my(), SeqCst);
    v.sid.store(my(), SeqCst);
    i64::from(my())
}

/// Stop (SIGSTOP and the like) of the process itself or another, which sees to it: see
/// [`halt_or_go_on`]. One already stopped stays as it is.
pub fn stop(pid: u32, signal: u32) {
    let Some((t, v)) = find(pid) else { return };
    let asked = change_stop(v, |s| (s & !CONTINUED == 0).then_some(signal | ASKED));
    if asked.is_none() {
        return;
    }
    ring(t, pid);
    if pid == self_pid() && threads::runs_guest() {
        // Nothing more of this thread runs before the stop.
        threads::run_blocking(|| {
            while v.stop.load(SeqCst) & ASKED != 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
        });
    }
}

/// Changes the state of a stop to what `to` says of it, and returns what it was; `None` leaves it.
fn change_stop(v: &Slot, to: impl Fn(u32) -> Option<u32>) -> Option<u32> {
    let mut s = v.stop.load(SeqCst);
    loop {
        match v.stop.compare_exchange(s, to(s)?, SeqCst, SeqCst) {
            Ok(s) => return Some(s),
            Err(now) => s = now,
        }
    }
}

/// `docker pause`, one look: asks each process of the container that has not been asked to hold
/// its guest threads, by itself, so that it goes on answering those that read it. Returns those
/// that hold them, and whether all of them do.
pub fn freeze() -> (Vec<u32>, bool) {
    let mut held = Vec::new();
    let Some(t) = table() else {
        return (held, true);
    };
    let mut all = true;
    for v in t.taken() {
        let pid = v.pid.load(SeqCst);
        if pid == 0 || pid == u32::MAX || gone(pid) {
            continue;
        }
        if v.freezer.load(SeqCst) == FROZEN {
            held.push(pid);
            continue;
        }
        all = false;
        if v.freezer
            .compare_exchange(0, FREEZE, SeqCst, SeqCst)
            .is_ok()
        {
            ring(t, pid);
        }
    }
    (held, all)
}

pub fn thaw() {
    let Some(t) = table() else { return };
    for v in t.taken() {
        let pid = v.pid.load(SeqCst);
        if v.freezer.swap(0, SeqCst) != 0 && pid != 0 && pid != u32::MAX {
            ring(t, pid);
        }
    }
}

/// Does what [`stop`] or [`proceed`] asked of this process. The parent hears of a stop once
/// nothing of the program runs.
fn halt_or_go_on() {
    let Some((_, v)) = find(self_pid()) else {
        return;
    };
    if v.freezer.load(SeqCst) != 0 {
        threads::freeze();
        let _ = (v.freezer).compare_exchange(FREEZE, FROZEN, SeqCst, SeqCst);
    } else if threads::frozen() {
        threads::thaw();
        let _p = threads::port_host();
        signals::went_on();
    }
    loop {
        let s = v.stop.load(SeqCst);
        let stops = s & !CONTINUED != 0;
        if s & ASKED != 0 {
            threads::halt();
            let done = s & !ASKED;
            let took = (v.stop.compare_exchange(s, done, SeqCst, SeqCst)).is_ok();
            if took && v.apart.load(SeqCst) == 0 {
                send_to(v.ppid.load(SeqCst), Info::new(SIGCHLD, 5, self_pid()));
            }
        } else if !stops && threads::stopped() {
            threads::go_on();
            let _p = threads::port_host();
            signals::went_on();
        } else {
            return;
        }
    }
}

fn proceed(pid: u32) {
    let Some((t, v)) = find(pid) else { return };
    // One that had not stopped yet does not, and nobody hears of it.
    let before = change_stop(v, |s| match s {
        0 | CONTINUED => None,
        _ if s & ASKED != 0 => Some(0),
        _ => Some(CONTINUED),
    });
    let Some(before) = before else { return };
    ring(t, pid);
    if before & ASKED == 0 && v.apart.load(SeqCst) == 0 {
        send_to(v.ppid.load(SeqCst), Info::new(SIGCHLD, 6, pid));
    }
}

/// State change that wait has not seen yet: the stop signal, or None if it continued.
pub fn change(pid: u32, stops: bool, continued: bool, consume: bool) -> Option<Option<u32>> {
    let v = slot(pid)?;
    let e = v.stop.load(SeqCst);
    if stops && e != 0 && e & (CONTINUED | SEEN | ASKED) == 0 {
        if consume {
            v.stop.store(e | SEEN, SeqCst);
        }
        return Some(Some(e));
    }
    if continued && e == CONTINUED {
        if consume {
            v.stop.store(0, SeqCst);
        }
        return Some(None);
    }
    None
}

/// Delivers `info` to another process in the tree (or to this one).
fn send_to(pid: u32, info: Info) -> i64 {
    if pid == self_pid() {
        if info.signal != 0 && !signals::send(info) {
            return -EAGAIN;
        }
        return 0;
    }
    let Some((t, v)) = find(pid) else {
        return -ESRCH;
    };
    let i = info.signal as usize;
    if info.signal >= TIME_REAL {
        let bit = 1 << (info.signal - 1);
        let start = Instant::now();
        while v.passing.fetch_or(bit, SeqCst) & bit != 0 && start.elapsed() < PASSING {
            ring(t, pid);
            std::thread::yield_now();
        }
        // `__sigqueue_alloc` goes by the limit of who the signal is for; `kill` is delivered
        // without what it carries, which the receiver sees to.
        let limit = v.sigpending.load(SeqCst).checked_sub(1);
        let full = limit.is_some_and(|l| queued_of(t, v.uid.load(SeqCst)) >= l);
        if full && info.code != SI_USER {
            v.passing.fetch_and(!bit, SeqCst);
            return -EAGAIN;
        }
    }
    v.code[i].store(info.code as u32, SeqCst);
    v.sender[i].store(info.pid, SeqCst);
    v.value[i].store(info.value, SeqCst);
    v.pending.fetch_or(1 << (info.signal - 1), SeqCst);
    ring(t, pid);
    0
}

/// A signal for process `pid`, with the effects that do not go through the program (kill, stop,
/// continue). `info.signal` 0 only queries.
pub fn send_signal(pid: u32, info: Info) -> i64 {
    if !exist(pid) {
        // A process that has not been reaped yet exists, and the signal does nothing to it.
        let there = process::is_child(pid) || zombie(pid).is_some();
        return if there { 0 } else { -ESRCH };
    }
    match info.signal {
        0 => 0,
        SIGKILL => {
            if pid == self_pid() {
                process::die_by_signal(SIGKILL);
            }
            // It is ending already, and may have let go of what others wait for: how it ends is
            // settled.
            if leaving(pid).is_some() {
                proceed(pid);
                return 0;
            }
            // What it wrote survives it, as in the Linux page cache.
            crate::files::cache::take_from(pid);
            // SAFETY: process in the tree; handle closed right after.
            unsafe {
                let h = OpenProcess(
                    PROCESS_TERMINATE
                        | PROCESS_SYNCHRONIZE
                        | PROCESS_QUERY_INFORMATION
                        | PROCESS_SUSPEND_RESUME
                        | PROCESS_DUP_HANDLE,
                    0,
                    pid,
                );
                if h.is_null() {
                    // Another container's process: it ends itself.
                    return send_to(pid, info);
                }
                let root = find(pid).is_some_and(|(t, _)| t.root.load(SeqCst) == pid);
                // With no loader outside the container, only its first process takes the record
                // away with it: it is told to die, and ended from here if it does not.
                if root && !crate::sandbox::is_child() {
                    proceed(pid);
                    send_to(pid, info);
                    WaitForSingleObject(h, 5000);
                }
                let led = (virt(pid), session(pid).unwrap_or(0));
                crate::charge::about_to_kill(pid);
                crate::files::socket::closing::close_of(h);
                TerminateProcess(h, process::code_by_signal(SIGKILL, root));
                if !root {
                    crate::files::pty::leader_ends(led.0, led.1);
                }
                CloseHandle(h);
            }
            0
        }
        // Who traces it has a say.
        SIGSTOP if crate::ptrace::table::traced(pid) => send_to(pid, info),
        SIGSTOP => {
            stop(pid, SIGSTOP);
            0
        }
        SIGCONT => {
            proceed(pid);
            send_to(pid, info)
        }
        _ => send_to(pid, info),
    }
}

/// kill(pid, signal): one process, a group (0 or -pgid) or all (-1).
pub fn kill(pid: i32, signal: u32) -> i64 {
    let info = Info::new(signal, SI_USER, self_pid());
    if pid > 0 {
        return guest_signal(pid as u32, info);
    }
    let mut targets = visible();
    if pid == -1 {
        // As on Linux, the caller and the init are left out.
        targets.retain(|&p| p != self_pid() && virt(p) != 1);
    } else {
        let g = if pid == 0 {
            group(self_pid()).unwrap_or(0)
        } else {
            pid.unsigned_abs()
        };
        targets.retain(|&p| group(p) == Some(g));
    }
    // The process itself last: the signal may kill it.
    targets.sort_by_key(|&p| p == self_pid());
    // A zombie is still of its group.
    let mut r = -ESRCH;
    if targets.is_empty() && pid != -1 {
        let g = pid.unsigned_abs();
        if zombies().iter().any(|z| z.pgid == g) {
            r = 0;
        }
    }
    for p in targets {
        if shielded(p, signal) || send_signal(p, info) == 0 {
            r = 0;
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_translation_is_cheap() {
        start();
        assert_eq!(virt(self_pid()), 1);
        assert_eq!(real(1), Some(self_pid()));
        // A thousand processes that were born and died: the history keeps translating the latest ones.
        for k in 0..1000u32 {
            register(100_000 + k, new_id());
        }
        let last = new_id() - 1;
        assert_eq!(virt(100_999), last);
        assert_eq!(real(last), Some(100_999));
        assert_eq!(virt(7), 0);
        // One pass over the two tables is all it may cost. That pass is timed beside it, and the
        // fastest of many short batches of each counts: what else the machine does slows both, and
        // a batch that ran undisturbed is enough.
        let shared = table().expect("table");
        let pass_over_tables = |real: u32| {
            let living = shared
                .taken()
                .iter()
                .filter(|v| v.pid.load(SeqCst) == real)
                .count();
            let died = shared
                .history
                .iter()
                .filter(|h| (h.load(SeqCst) >> 32) as u32 == real)
                .count();
            living + died
        };
        let timed = |f: &dyn Fn(u32)| {
            let t = std::time::Instant::now();
            for _ in 0..10 {
                f(std::hint::black_box(100_500));
            }
            t.elapsed()
        };
        let (mut best, mut base) = (std::time::Duration::MAX, std::time::Duration::MAX);
        for _ in 0..100 {
            base = base.min(timed(&|p| {
                std::hint::black_box(pass_over_tables(p));
            }));
            best = best.min(timed(&|p| {
                std::hint::black_box(virt(p));
            }));
        }
        eprintln!("virt: {best:?} for 10 calls, a pass over the tables {base:?}");
        assert!(best < base * 8, "{best:?} against {base:?}");
        // A process that is still there is translated however many came after it.
        let t = table().expect("table");
        let i = reserve(false).expect("slot");
        let old = t.slots[i].vpid.load(SeqCst);
        was_born(i, 99_999, self_pid());
        for k in 0..2 * HISTORY as u32 {
            register(200_000 + k, new_id());
        }
        assert_eq!((virt(99_999), real(old)), (old, Some(99_999)));
        assert_eq!((virt(self_pid()), real(1)), (1, Some(self_pid())));
        t.slots[i].pid.store(0, SeqCst);
        assert_eq!((virt(99_999), real(old)), (0, None));
        // A child is somebody's to wait for even if its parent was killed before it knew of it.
        let i = reserve(false).expect("slot");
        let v = t.slots[i].vpid.load(SeqCst);
        let e = expect_child(i).expect("entry");
        assert_eq!(zombies_of(99_998), []);
        has_child(e, 99_998, 99_997);
        assert_eq!(zombies_of(99_998), [], "it is being born");
        was_born(i, 99_997, self_pid());
        assert_eq!(zombies_of(99_998), []);
        t.slots[i].pid.store(0, SeqCst);
        assert_eq!(zombies_of(99_998), [(99_997, v)]);
        // Who saw the process dead frees its slot late, when a fork already took it.
        let i = reserve(false).expect("slot");
        free(&t.slots[i], 99_997);
        assert_eq!(t.slots[i].pid.load(SeqCst), u32::MAX, "of the next process");
        was_born(i, 99_996, self_pid());
        free(&t.slots[i], 99_997);
        assert_eq!(t.slots[i].pid.load(SeqCst), 99_996, "of the next process");
        free(&t.slots[i], 99_996);
        assert_eq!(t.slots[i].pid.load(SeqCst), 0);
        // The other of the two says so late.
        has_child(e, 99_998, 99_997);
        no_child(e);
        assert!(pass(99_997, 99_998, self_pid()));
        reaped(99_997);
        assert_eq!(zombies_of(self_pid()), []);
    }
}
