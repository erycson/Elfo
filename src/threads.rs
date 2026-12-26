//! Guest threads: each is a Windows thread, with the fs base in its TEB.
//!
//! Guest code runs on the guest stack; the Windows thread's stack is reserved
//! for its end (and for `execve`), when the guest stack may already have been torn down.
//!
//! The "gate" marks when a thread is inside the loader and may hold its locks. Fork
//! waits for all the others to leave before cloning the process; blocking waits leave the gate.

use crate::sys::errno::{EAGAIN, EFAULT, EINVAL, EPERM};
use crate::{fsemu, mem, process, signals, trace, tree};
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{
    AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{Relaxed, SeqCst},
};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, GetThreadContext, SetThreadContext};
use windows_sys::Win32::System::IO::CancelSynchronousIo;
use windows_sys::Win32::System::Memory::{MEM_IMAGE, MEMORY_BASIC_INFORMATION, VirtualQuery};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::Threading::{
    CreateEventW, ExitThread, GetCurrentProcess, GetCurrentThread, GetCurrentThreadId, INFINITE,
    ResumeThread, SetEvent, SetThreadPriority, SuspendThread, THREAD_PRIORITY_TIME_CRITICAL,
    TerminateThread, WaitOnAddress, WakeByAddressAll,
};

/// Room for threads in a process. Linux has no limit of its own per process; the entries nobody
/// used take no memory, and nothing looks past `USED`.
const MAX: usize = 32_768;
/// Busy-entry marker for a thread that is still being born.
const BEING_BORN: u32 = u32::MAX;

const CLONE_SETTLS: u64 = 0x0008_0000;
const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;
const CLONE_CHILD_SETTID: u64 = 0x0100_0000;
const CONTEXT_FULL: u32 = 0x0010_000B;
/// Asks `GetThreadContext` to say whether the thread is in the kernel for an exception or a
/// system call; it answers with `CONTEXT_EXCEPTION_REPORTING` and one of the two "active" bits.
const CONTEXT_EXCEPTION_REQUEST: u32 = 0x4000_0000;
const CONTEXT_EXCEPTION_REPORTING: u32 = 0x8000_0000;
const CONTEXT_EXCEPTION_ACTIVE: u32 = 0x0800_0000;
const CONTEXT_SERVICE_ACTIVE: u32 = 0x1000_0000;
std::arch::global_asm!(".globl elfo_hijack", "elfo_hijack:", "int3", "ud2");

unsafe extern "C" {
    fn elfo_hijack();
}

/// The int3 that a thread moved by `poke` raises.
pub fn hijack_address() -> u64 {
    elfo_hijack as *const () as u64
}

/// CONTEXT must be 16-byte aligned (XMM); the windows-sys type does not guarantee it.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Records(CONTEXT);

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlRestoreContext(context: *const CONTEXT, registry: *const c_void) -> !;
}

/// State of a thread visible to the others. Atomics only: nothing here needs a lock.
pub struct Line {
    /// Windows thread id (0 = free entry).
    id: AtomicU32,
    /// tid the guest sees (the leader's is its pid).
    vtid: AtomicU32,
    leader: AtomicBool,
    event: AtomicUsize,
    handle: AtomicUsize,
    nice: AtomicI32,
    /// Scheduling policy and real-time priority (see `sys::sched`).
    sched: AtomicU32,
    /// Runtime, deadline, period and flags under SCHED_DEADLINE.
    deadline: [AtomicU64; 4],
    /// Copy of the signal mask, for whoever sends a signal.
    mask: AtomicU64,
    /// Where guest code was when `poke` moved the thread to `hijack` (rip 0 = not moved).
    hijacked_rip: AtomicU64,
    hijacked_rsp: AtomicU64,
    /// Top of the thread's Windows stack, below which nothing is alive while in guest code.
    host: AtomicU64,
    /// Inside the loader, possibly holding locks.
    inside: AtomicBool,
    /// In a blocking wait, outside the gate.
    waiting: AtomicBool,
    /// Poked, and it has not looked at its signals since (see [`insist`]).
    poked: AtomicBool,
    /// Odd while in a read that has to be interrupted (see [`read_blocking`]).
    reading: AtomicU32,
    /// The Windows id of the thread [`halt`] suspended here.
    held: AtomicU32,
    /// The name of a thread other than the leader (see [`name_of`]).
    name: Name,
    /// The entry of `ptrace::table` that traces it, plus one, and what it has to stop for.
    tracee: AtomicU32,
    traps: AtomicU32,
}

impl Line {
    const fn new() -> Line {
        Line {
            id: AtomicU32::new(0),
            vtid: AtomicU32::new(0),
            leader: AtomicBool::new(false),
            event: AtomicUsize::new(0),
            handle: AtomicUsize::new(0),
            nice: AtomicI32::new(0),
            sched: AtomicU32::new(0),
            deadline: [const { AtomicU64::new(0) }; 4],
            mask: AtomicU64::new(0),
            hijacked_rip: AtomicU64::new(0),
            hijacked_rsp: AtomicU64::new(0),
            host: AtomicU64::new(0),
            inside: AtomicBool::new(false),
            waiting: AtomicBool::new(false),
            poked: AtomicBool::new(false),
            reading: AtomicU32::new(0),
            held: AtomicU32::new(0),
            name: [AtomicU64::new(0), AtomicU64::new(0)],
            tracee: AtomicU32::new(0),
            traps: AtomicU32::new(0),
        }
    }
}

static LINES: [Line; MAX] = [const { Line::new() }; MAX];
/// A thread's name as the kernel keeps it (`comm`): 16 bytes with the NUL.
type Name = [AtomicU64; 2];
/// That of the leader, which stays as long as the process, also when its thread has ended.
static LEADER_NAME: Name = [AtomicU64::new(0), AtomicU64::new(0)];
/// Entries that were ever taken: the first ones.
static USED: AtomicUsize = AtomicUsize::new(0);
/// Live guest threads.
static ALIVE: AtomicUsize = AtomicUsize::new(1);
static STOPPING: AtomicBool = AtomicBool::new(false);
/// 1 while a signal has the process stopped: no guest thread leaves or enters the loader.
static STOPPED: AtomicU32 = AtomicU32::new(0);
/// Loader (non-guest) threads holding the gate.
static HOSTS: AtomicUsize = AtomicUsize::new(0);
/// `execve` in progress: the id of the only thread that survives.
static DYING: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static EU: Cell<usize> = const { Cell::new(usize::MAX) };
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    /// rsp of the Windows thread's stack, where to return when leaving the guest's.
    static RSP_HOST: Cell<u64> = const { Cell::new(0) };
    static CLEAR_TID: Cell<u64> = const { Cell::new(0) };
    /// How many `port_host` guards this thread holds.
    static HOSTED: Cell<usize> = const { Cell::new(0) };
    static ROBUST: Cell<u64> = const { Cell::new(0) };
    static LEAVING: Cell<bool> = const { Cell::new(false) };
    /// munmap of its own stack, deferred until the thread leaves it.
    static DEFERRED: RefCell<Vec<(u64, u64)>> = const { RefCell::new(Vec::new()) };
}

fn my() -> Option<&'static Line> {
    LINES.get(EU.get())
}

fn free_slot() -> Option<usize> {
    let i = LINES.iter().position(|l| {
        l.id.load(SeqCst) == 0
            && (l.id)
                .compare_exchange(0, BEING_BORN, SeqCst, SeqCst)
                .is_ok()
    })?;
    USED.fetch_max(i + 1, SeqCst);
    Some(i)
}

/// The entries that may have a thread.
fn lines() -> &'static [Line] {
    &LINES[..USED.load(SeqCst)]
}

fn new_event() -> usize {
    // SAFETY: anonymous, auto-reset event.
    unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) as usize }
}

/// Fills entry `i` with the current thread.
fn occupy(i: usize, leader: bool) {
    let l = &LINES[i];
    let mut h: HANDLE = std::ptr::null_mut();
    // SAFETY: duplicates the thread's own pseudo-handle into a real handle.
    unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentThread(),
            GetCurrentProcess(),
            &mut h,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        );
    }
    l.handle.store(h as usize, SeqCst);
    l.event.store(new_event(), SeqCst);
    l.leader.store(leader, SeqCst);
    let tid = if leader { 0 } else { tree::new_id() };
    if tid != 0 {
        tree::thread_began(tid);
    }
    l.vtid.store(tid, SeqCst);
    l.nice.store(crate::sys::sched::first_nice(), SeqCst);
    l.sched.store(0, SeqCst);
    l.mask.store(0, SeqCst);
    l.hijacked_rip.store(0, SeqCst);
    l.tracee.store(0, SeqCst);
    l.traps.store(0, SeqCst);
    l.host.store(host_top(RSP_HOST.get()), SeqCst);
    l.inside.store(false, SeqCst);
    l.waiting.store(false, SeqCst);
    l.poked.store(false, SeqCst);
    l.reading.store(0, SeqCst);
    // SAFETY: no preconditions.
    l.id.store(unsafe { GetCurrentThreadId() }, SeqCst);
    EU.set(i);
}

fn release_slot(l: &Line) {
    tree::thread_ended(l.vtid.load(SeqCst));
    for h in [l.handle.swap(0, SeqCst), l.event.swap(0, SeqCst)] {
        if h != 0 {
            // SAFETY: handles of the entry, which goes out of use.
            unsafe { CloseHandle(h as HANDLE) };
        }
    }
    l.inside.store(false, SeqCst);
    l.held.store(0, SeqCst);
    l.id.store(0, SeqCst);
}

/// The thread that loads the program is the leader (tid == pid).
pub fn register_main() {
    if EU.get() == usize::MAX
        && let Some(i) = free_slot()
    {
        occupy(i, true);
    }
}

/// Event that wakes this thread (signal, futex).
pub fn event() -> HANDLE {
    my().map_or(std::ptr::null_mut(), |l| l.event.load(SeqCst) as HANDLE)
}

pub fn index() -> usize {
    EU.get()
}

pub fn wake(i: usize) {
    let e = LINES[i].event.load(SeqCst);
    if e != 0 {
        // SAFETY: event of a live thread (a closed one only makes the call fail).
        unsafe { SetEvent(e as HANDLE) };
    }
}

pub fn wake_all() {
    for (i, l) in lines().iter().enumerate() {
        if l.id.load(SeqCst) != 0 {
            wake(i);
        }
    }
}

fn pid() -> u32 {
    tree::my()
}

/// Linux tid: the leader's is the pid.
fn tid_of(l: &Line) -> u32 {
    if l.leader.load(SeqCst) {
        pid()
    } else {
        l.vtid.load(SeqCst)
    }
}

pub fn gettid() -> u32 {
    my().map_or_else(pid, tid_of)
}

pub fn tids() -> Vec<u32> {
    lines()
        .iter()
        .filter(|l| !matches!(l.id.load(SeqCst), 0 | BEING_BORN))
        .map(tid_of)
        .collect()
}

/// Windows handle of guest thread `tid`.
pub fn handle(tid: u32) -> Option<HANDLE> {
    find(tid).map(|i| LINES[i].handle.load(SeqCst) as HANDLE)
}

/// Handle of the thread of entry `i`.
pub fn handle_at(i: usize) -> HANDLE {
    LINES[i].handle.load(SeqCst) as HANDLE
}

/// Entry of the thread a call names (0 = the caller).
pub fn entry(tid: u64) -> Option<usize> {
    if tid == 0 {
        my().map(|_| index())
    } else {
        find(tid as u32)
    }
}

pub fn nice(i: usize) -> i32 {
    LINES[i].nice.load(SeqCst)
}

pub fn set_nice(i: usize, nice: i32) {
    LINES[i].nice.store(nice, SeqCst);
}

pub fn sched(i: usize) -> u32 {
    LINES[i].sched.load(SeqCst)
}

pub fn set_sched(i: usize, sched: u32) {
    LINES[i].sched.store(sched, SeqCst);
}

pub fn deadline(i: usize) -> [u64; 4] {
    std::array::from_fn(|n| LINES[i].deadline[n].load(SeqCst))
}

pub fn set_deadline(i: usize, values: [u64; 4]) {
    for (to, v) in LINES[i].deadline.iter().zip(values) {
        to.store(v, SeqCst);
    }
}

/// Entry of guest thread `tid`.
pub fn find(tid: u32) -> Option<usize> {
    (0..lines().len())
        .find(|&i| !matches!(LINES[i].id.load(SeqCst), 0 | BEING_BORN) && tid_of(&LINES[i]) == tid)
}

// Signals ----------------------------------------------------------------------

pub fn public_mask(m: u64) {
    if let Some(l) = my() {
        l.mask.store(m, SeqCst);
    }
}

pub fn accept(i: usize, bit: u64) -> bool {
    !matches!(LINES[i].id.load(SeqCst), 0 | BEING_BORN) && LINES[i].mask.load(SeqCst) & bit == 0
}

/// Thread that can receive a process signal: the sender, if it can; otherwise the leader; otherwise
/// any.
pub fn choose(bit: u64) -> Option<usize> {
    let self_pid = EU.get();
    if self_pid < MAX && accept(self_pid, bit) {
        return Some(self_pid);
    }
    let leader = (0..lines().len()).find(|&i| LINES[i].leader.load(SeqCst) && accept(i, bit));
    leader.or_else(|| (0..lines().len()).find(|&i| accept(i, bit)))
}

/// Address inside an executable or DLL (loader or Windows). Only queries the kernel: can be
/// called with another thread suspended.
pub fn in_module(address: u64) -> bool {
    // SAFETY: zeroed structure filled in by VirtualQuery.
    unsafe {
        let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        VirtualQuery(
            address as *const c_void,
            &mut info,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        ) != 0
            && info.Type == MEM_IMAGE
    }
}

/// Makes thread `i` notice a signal: wakes the wait, cancels the blocking I/O or, if it is only in
/// guest code, moves it to an int3 on its Windows stack: an exception raised where it was would be
/// written on the guest stack, which can be a few KB (Go).
pub fn poke(i: usize) {
    let l = &LINES[i];
    if i == EU.get() || l.handle.load(SeqCst) == 0 {
        return wake(i);
    }
    l.poked.store(true, SeqCst);
    if !reach(i, 100) {
        tree::insist();
    }
}

/// This thread is about to look at its signals.
pub fn heeds() {
    if let Some(l) = my()
        && l.poked.load(SeqCst)
    {
        l.poked.store(false, SeqCst);
    }
}

/// Has a thread that was poked still to look at its signals?
pub fn unheeded() -> bool {
    lines().iter().any(is_unheeded)
}

fn is_unheeded(l: &Line) -> bool {
    l.poked.load(SeqCst) && !matches!(l.id.load(SeqCst), 0 | BEING_BORN)
}

/// Pokes again the threads that [`poke`] did not reach for sure: one on its way out of the loader
/// may have looked already, and one on its way into a system call of Windows is not in it yet.
pub fn insist() {
    for (i, l) in lines().iter().enumerate() {
        if is_unheeded(l) {
            reach(i, 1);
        }
    }
}

/// Tries to have thread `i` look at its signals. `true`: it surely does.
fn reach(i: usize, tries: u32) -> bool {
    wake(i);
    let l = &LINES[i];
    let h = l.handle.load(SeqCst) as HANDLE;
    let read = l.reading.load(SeqCst);
    if !read.is_multiple_of(2) {
        // It looks at its signals once out of the read.
        crate::files::console::interrupt(|| l.reading.load(SeqCst) != read);
        return true;
    }
    for _ in 0..tries {
        if l.waiting.load(SeqCst) {
            // SAFETY: thread handle; with no I/O in progress it does nothing.
            return unsafe { CancelSynchronousIo(h) } != 0;
        }
        // Inside the loader, it checks the signals on the way out, if it has not done that yet.
        if l.inside.load(SeqCst) {
            return false;
        }
        // SAFETY: handle of the thread itself, with full access; nothing is allocated while it is
        // suspended.
        let turn = crate::others::turn();
        unsafe {
            if SuspendThread(h) == u32::MAX {
                return false;
            }
            let mut r: Records = std::mem::zeroed();
            r.0.ContextFlags = CONTEXT_FULL | CONTEXT_EXCEPTION_REQUEST;
            let got = GetThreadContext(h, &mut r.0) != 0;
            // An exception being raised (the int3 of a site) has the registers in the kernel
            // still to be adjusted: moving the thread now would leave it one byte before `hijack`.
            let raising = r.0.ContextFlags & CONTEXT_EXCEPTION_REPORTING != 0
                && r.0.ContextFlags & (CONTEXT_EXCEPTION_ACTIVE | CONTEXT_SERVICE_ACTIVE) != 0;
            let ready = got
                && !raising
                && !l.inside.load(SeqCst)
                && !in_module(r.0.Rip)
                // Halfway through a trampoline the guest state is incomplete: try again.
                && !crate::rewrite::em_stub(r.0.Rip);
            if ready {
                l.hijacked_rsp.store(r.0.Rsp, SeqCst);
                l.hijacked_rip.store(r.0.Rip, SeqCst);
                let host = l.host.load(SeqCst);
                if host != 0 {
                    r.0.Rsp = host;
                }
                r.0.Rip = hijack_address();
                r.0.ContextFlags = CONTEXT_FULL;
                SetThreadContext(h, &r.0);
            }
            ResumeThread(h);
            if ready {
                return true;
            }
        }
        drop(turn);
        std::thread::yield_now();
    }
    false
}

/// Where the guest was before `poke` moved this thread.
pub fn take_hijack() -> Option<(u64, u64)> {
    let l = my()?;
    let rip = l.hijacked_rip.swap(0, SeqCst);
    (rip != 0).then(|| (rip, l.hijacked_rsp.load(SeqCst)))
}

/// Milliseconds since Windows started, until which other programs are taken to want the
/// processors that this one runs on.
static CROWDED: AtomicU64 = AtomicU64::new(0);

/// Whether others want the processors, as far as the last waits told.
pub fn crowded() -> bool {
    // SAFETY: no arguments.
    unsafe { GetTickCount64() < CROWDED.load(Relaxed) }
}

/// This thread lost the processor to another program for `lost`. Taken to go on for many times
/// that: finding out again costs at most a hundredth of the time.
pub fn crowd(lost: Duration) {
    const REST: u32 = 100;
    /// More is not a turn of the scheduler: the machine was asleep, or the program stopped.
    const LONGEST: Duration = Duration::from_millis(100);
    // SAFETY: no arguments.
    let now = unsafe { GetTickCount64() };
    let rest = lost.min(LONGEST) * REST;
    CROWDED.store(now + rest.as_millis() as u64, Relaxed);
}

/// Yields the processor in a wait for something that is usually a few microseconds away. False
/// when it did not, because others want this processor: they would keep it for a whole turn of
/// the scheduler, while whoever sleeps on an event runs as soon as it is set.
pub fn yield_briefly() -> bool {
    /// More than the other end takes to answer, and less than the shortest turn.
    const TURN: Duration = Duration::from_millis(1);
    if crowded() {
        return false;
    }
    let start = Instant::now();
    run_blocking(std::thread::yield_now);
    let took = start.elapsed();
    if took >= TURN {
        crowd(took);
    }
    true
}

/// One step of a wait on the gate: spins a little, then sleeps. Under a CPU limit, spinning
/// would take the quota from the very thread being waited for.
pub fn pause(turns: &mut u32) {
    if *turns < 64 {
        *turns += 1;
        std::thread::yield_now();
    } else {
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// For a loader thread that others wait on: it runs above the threads of the guest whatever the
/// `nice` of the process, which lowers its Windows priority class. Linux answers about a process
/// from the kernel, at the pace of who asks. Whoever starts the thread calls this: a new thread
/// of a process of low priority may not get to run to ask for itself.
pub fn answers_others(thread: &std::thread::JoinHandle<()>) {
    // SAFETY: a live handle. Short of the real-time classes this is the highest level, and the
    // same in every class.
    unsafe {
        SetThreadPriority(thread.as_raw_handle(), THREAD_PRIORITY_TIME_CRITICAL);
    }
}

/// Gate for a loader thread that is going to use locks: fork waits for it. Every such thread
/// needs it: a lock held while the process is cloned stays held forever in the child. It must
/// be released before a fork by the same thread.
pub struct Host(());

pub fn port_host() -> Host {
    come_in(1);
    HOSTED.set(HOSTED.get() + 1);
    Host(())
}

fn come_in(n: usize) {
    let mut turns = 0;
    loop {
        while STOPPING.load(SeqCst) {
            pause(&mut turns);
        }
        HOSTS.fetch_add(n, SeqCst);
        if !STOPPING.load(SeqCst) {
            return;
        }
        step_out(n);
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        HOSTED.set(HOSTED.get() - 1);
        step_out(1);
    }
}

/// Leaves the gate; the last one out wakes a fork that waits for it.
fn step_out(n: usize) {
    if HOSTS.fetch_sub(n, SeqCst) == n && STOPPING.load(SeqCst) {
        // SAFETY: only wakes the threads waiting on this address.
        unsafe { WakeByAddressAll(HOSTS.as_ptr() as *const c_void) };
    }
}

// Gate ---------------------------------------------------------------------

fn close(l: &Line) {
    let mut turns = 0;
    loop {
        while STOPPING.load(SeqCst) {
            pause(&mut turns);
        }
        loop {
            let held = STOPPED.load(SeqCst);
            if !holds(l, held) {
                break;
            }
            // SAFETY: the address of a static, compared with a local of the same size.
            unsafe {
                WaitOnAddress(
                    STOPPED.as_ptr() as *const c_void,
                    (&raw const held).cast(),
                    size_of::<u32>(),
                    INFINITE,
                )
            };
        }
        l.inside.store(true, SeqCst);
        if !STOPPING.load(SeqCst) && !holds(l, STOPPED.load(SeqCst)) {
            break;
        }
        l.inside.store(false, SeqCst);
    }
    l.waiting.store(false, SeqCst);
}

/// What holds the guest threads, a bit each in `STOPPED`: a stop signal, and `docker pause`.
const BY_SIGNAL: u32 = 1;
const BY_FREEZER: u32 = 2;

/// Does `by`, of [`STOPPED`], hold this thread? A traced one stops for its tracer instead.
fn holds(l: &Line, by: u32) -> bool {
    by & !BY_SIGNAL != 0 || by != 0 && !crate::ptrace::tracee::traced(place(l))
}

fn place(l: &Line) -> usize {
    (std::ptr::from_ref(l) as usize - LINES.as_ptr() as usize) / size_of::<Line>()
}

pub fn tracee_of(i: usize) -> &'static AtomicU32 {
    &LINES[i].tracee
}

/// See `ptrace::tracee`.
pub fn traps_of(i: usize) -> &'static AtomicU32 {
    &LINES[i].traps
}

/// Thread `i` is traced from now on: the stop of the process lets go of it.
pub fn release(i: usize) {
    // SAFETY: only wakes the threads waiting on this address.
    unsafe { WakeByAddressAll(STOPPED.as_ptr() as *const c_void) };
    if !frozen() {
        resume(&LINES[i]);
    }
}

/// Undoes [`hold`].
fn resume(l: &Line) {
    let held = l.held.swap(0, SeqCst);
    if held != 0 && held == l.id.load(SeqCst) {
        // SAFETY: the thread suspended there, which cannot have ended.
        unsafe { ResumeThread(l.handle.load(SeqCst) as HANDLE) };
    }
}

/// Whether a signal has the process stopped.
pub fn stopped() -> bool {
    STOPPED.load(SeqCst) & BY_SIGNAL != 0
}

/// Whether the container is paused.
pub fn frozen() -> bool {
    STOPPED.load(SeqCst) & BY_FREEZER != 0
}

/// Whether no guest thread may run.
pub fn halted() -> bool {
    STOPPED.load(SeqCst) != 0
}

/// SIGSTOP and the like: no guest thread runs until [`go_on`]. None is held inside the loader,
/// so none keeps a lock, and the loader's own threads go on answering the other processes. Only
/// the thread that brings in the signals calls it, and holds nothing: a thread it waits for may
/// be forking.
pub fn halt() {
    hold_all(BY_SIGNAL);
}

/// `docker pause`, as [`halt`]: the guest sees nothing of it.
pub fn freeze() {
    hold_all(BY_FREEZER);
}

fn hold_all(by: u32) {
    /// How many looks at a thread that is in the code of Windows: it may have a lock of it. The
    /// gate stops it then.
    const LOOKS: u32 = 1000;
    STOPPED.fetch_or(by, SeqCst);
    for (i, l) in lines().iter().enumerate() {
        if by == BY_SIGNAL && crate::ptrace::tracee::traced(i) {
            crate::ptrace::tracee::trap(i, crate::ptrace::tracee::GROUP);
            continue;
        }
        let (mut turns, mut looks) = (0, 0);
        while l.id.load(SeqCst) != 0 && looks < LOOKS {
            if l.id.load(SeqCst) == BEING_BORN || l.inside.load(SeqCst) {
                pause(&mut turns);
            } else if hold(l) {
                break;
            } else {
                looks += 1;
                std::thread::yield_now();
            }
        }
    }
}

/// Suspends the thread of `l` if it is in guest code or in a system call of Windows.
fn hold(l: &Line) -> bool {
    // A fork waits for this.
    let _p = port_host();
    let _turn = crate::others::turn();
    let (id, h) = (l.id.load(SeqCst), l.handle.load(SeqCst) as HANDLE);
    if l.held.load(SeqCst) == id {
        // Asked again before it went on.
        return true;
    }
    if matches!(id, 0 | BEING_BORN) || h.is_null() {
        return false;
    }
    // SAFETY: handle of the thread itself, with full access; nothing is allocated while it is
    // suspended. What follows its last system call can be read.
    unsafe {
        if SuspendThread(h) == u32::MAX {
            return false;
        }
        let mut r: Records = std::mem::zeroed();
        r.0.ContextFlags = CONTEXT_FULL;
        let good = GetThreadContext(h, &mut r.0) != 0
            && !l.inside.load(SeqCst)
            && (!in_module(r.0.Rip)
                || (r.0.Rip as *const [u8; 2]).sub(1).read_unaligned() == [0x0F, 0x05]);
        if good {
            l.held.store(id, SeqCst);
        } else {
            ResumeThread(h);
        }
        good
    }
}

/// SIGCONT: undoes [`halt`].
pub fn go_on() {
    let_go(BY_SIGNAL);
}

pub fn thaw() {
    let_go(BY_FREEZER);
}

/// Lets the guest threads run again, unless something else holds them.
fn let_go(by: u32) {
    let left = STOPPED.fetch_and(!by, SeqCst) & !by;
    // SAFETY: only wakes the threads waiting on this address.
    unsafe { WakeByAddressAll(STOPPED.as_ptr() as *const c_void) };
    let _p = port_host();
    for (i, l) in lines().iter().enumerate() {
        if !holds(l, left) {
            resume(l);
        }
        if by == BY_SIGNAL && crate::ptrace::tracee::traced(i) {
            crate::ptrace::tracee::goes_on(i);
        }
    }
}

/// "Inside the loader" guard; can be nested.
pub struct Inside(());

pub fn enter() -> Inside {
    if DEPTH.get() == 0
        && let Some(l) = my()
    {
        close(l);
    }
    DEPTH.set(DEPTH.get() + 1);
    Inside(())
}

impl Drop for Inside {
    fn drop(&mut self) {
        let p = DEPTH.get().saturating_sub(1);
        DEPTH.set(p);
        if p == 0
            && let Some(l) = my()
        {
            l.inside.store(false, SeqCst);
        }
    }
}

/// Runs a blocking wait outside the gate. `f` must not use loader locks.
pub fn run_blocking<T>(f: impl FnOnce() -> T) -> T {
    let p = DEPTH.replace(0);
    let l = my().filter(|_| p > 0);
    if let Some(l) = l {
        l.waiting.store(true, SeqCst);
        l.inside.store(false, SeqCst);
    }
    // A loader thread steps out of its gate too, so that a fork does not wait for this.
    let hosted = HOSTED.get();
    if hosted > 0 {
        step_out(hosted);
    }
    let r = f();
    if hosted > 0 {
        come_in(hosted);
    }
    if let Some(l) = l {
        close(l);
    }
    DEPTH.set(p);
    r
}

/// Runs a read of Windows that has no event to wait for next to it and that a signal has to end.
/// `None`: there is a signal to deliver, and it was not started. Whoever sends one finds the read
/// announced, or the announced read finds the signal.
pub fn read_blocking<T>(f: impl FnOnce() -> T) -> Option<T> {
    let l = my();
    if let Some(l) = l {
        l.reading.fetch_add(1, SeqCst);
    }
    let r = (!crate::signals::delivery() && !dying()).then(|| {
        run_blocking(|| {
            let r = f();
            // Before the gate, which whoever cancels it may hold back.
            if let Some(l) = l {
                l.reading.fetch_add(1, SeqCst);
            }
            r
        })
    });
    if r.is_none()
        && let Some(l) = l
    {
        l.reading.fetch_add(1, SeqCst);
    }
    r
}

/// Before the fork: waits for the other threads to leave the loader and holds back whoever tries to enter.
pub fn for_world() {
    while STOPPING
        .compare_exchange(false, true, SeqCst, SeqCst)
        .is_err()
    {
        run_blocking(std::thread::yield_now);
    }
    let mut turns = 0;
    for (i, l) in lines().iter().enumerate() {
        while i != EU.get() && l.inside.load(SeqCst) {
            pause(&mut turns);
        }
    }
    // Loader threads do short work: sleeping in `pause` would take a whole millisecond.
    loop {
        let inside = HOSTS.load(SeqCst);
        if inside == 0 {
            break;
        }
        // SAFETY: the address of a static, compared with a local of the same size.
        unsafe {
            WaitOnAddress(
                HOSTS.as_ptr() as *const c_void,
                (&raw const inside).cast(),
                size_of::<usize>(),
                1,
            )
        };
    }
}

/// The calling thread is one that runs guest code, not one of the loader's.
pub fn runs_guest() -> bool {
    my().is_some()
}

/// `resume_world` for a loader thread that forked: it stays in its gate, so that no other fork
/// starts while it still takes locks in the parent.
pub fn resume_world_hosted() -> Host {
    HOSTS.fetch_add(1, SeqCst);
    HOSTED.set(HOSTED.get() + 1);
    resume_world();
    Host(())
}

pub fn resume_world() {
    STOPPING.store(false, SeqCst);
}

/// In the fork's child only the thread that called it exists, and it becomes the leader.
/// How many threads run guest code.
pub fn alive() -> usize {
    ALIVE.load(SeqCst)
}

/// Only the calling thread runs guest code.
pub fn alone() -> bool {
    ALIVE.load(SeqCst) == 1
}

pub fn in_child() {
    crate::ptrace::tracee::in_child();
    crate::sys::proc::personality_of_the_leader();
    for (i, l) in lines().iter().enumerate() {
        if i != EU.get() && l.id.load(SeqCst) != 0 {
            release_slot(l);
        }
    }
    // The name of the thread that forked is that of the child.
    let name = comm_of(gettid());
    store_name(&LEADER_NAME, &name);
    let mut maker = None;
    if let Some(l) = my() {
        maker = Some(crate::sys::sched::of(EU.get()));
        // The inherited handles are the parent's thread's.
        let i = EU.get();
        let inside = l.inside.load(SeqCst);
        release_slot(l);
        l.id.store(BEING_BORN, SeqCst);
        occupy(i, true);
        l.inside.store(inside, SeqCst);
    }
    crate::sys::sched::in_child(EU.get(), maker);
    ALIVE.store(1, SeqCst);
    HOSTS.store(0, SeqCst);
    STOPPING.store(false, SeqCst);
    STOPPED.store(0, SeqCst);
    DYING.store(0, SeqCst);
    CLEAR_TID.set(0);
}

// Creation and end ---------------------------------------------------------------

/// Below anything alive at `rsp`, and aligned: the trampolines and the VEH run from it.
fn host_top(rsp: u64) -> u64 {
    if rsp == 0 { 0 } else { (rsp & !15) - 64 }
}

pub fn keep_rsp(rsp: u64) {
    if RSP_HOST.get() == 0 {
        RSP_HOST.set(rsp);
        let off = u64::from(process::teb_stack_host());
        let top = host_top(rsp);
        if let Some(l) = my() {
            l.host.store(top, SeqCst);
        }
        // SAFETY: the TLS slot belongs to the loader.
        unsafe {
            std::arch::asm!("mov qword ptr gs:[{o}], {v}", o = in(reg) off, v = in(reg) top,
                options(nostack, preserves_flags));
        }
    }
}

/// rip and rsp with which an exception context must continue to run `f` on the host stack.
pub fn context_host(f: extern "win64" fn() -> !) -> (u64, u64) {
    // As on function entry: rsp ≡ 8 (mod 16), with the 32 shadow bytes above.
    let rsp = (RSP_HOST.get() & !15) - 40;
    (f as *const () as u64, rsp)
}

/// Leaves the guest stack and runs `f`, with no return.
pub fn goes_for_host(f: extern "win64" fn() -> !) -> ! {
    let (rip, rsp) = context_host(f);
    // SAFETY: below RSP_HOST there is nothing alive; `f` does not return.
    unsafe {
        std::arch::asm!("mov rsp, rdx", "jmp rax", in("rax") rip, in("rdx") rsp,
            options(noreturn))
    }
}

/// clone(CLONE_THREAD): the new thread continues from the same point, with the same registers,
/// rax = 0 and the requested stack.
pub fn create(
    ctx: &CONTEXT,
    result_value: u64,
    flags: u64,
    stack: u64,
    ptid: u64,
    ctid: u64,
    tls: u64,
) -> i64 {
    if stack == 0 {
        return -EINVAL;
    }
    let _d = enter();
    if crate::sys::sched::may_not_fork() {
        return -EAGAIN;
    }
    // `--pids-limit` counts threads.
    if !tree::add_task() {
        return -EAGAIN;
    }
    let Some(i) = free_slot() else {
        tree::drop_task();
        return -EAGAIN;
    };
    if !crate::mm::commit_stack(stack, u64::MAX) {
        LINES[i].id.store(0, SeqCst);
        tree::drop_task();
        return -EAGAIN;
    }
    let mut r = Box::new(Records(*ctx));
    let new = &mut r.0;
    new.ContextFlags = CONTEXT_FULL;
    new.Rax = 0;
    new.Rsp = stack;
    new.Rip = result_value;
    new.Rcx = result_value;
    new.R11 = u64::from(ctx.EFlags);
    let base = if flags & CLONE_SETTLS != 0 {
        tls
    } else {
        fsemu::base()
    };
    let mask = signals::mask();
    let personality = crate::sys::proc::own_personality();
    let maker = my().map(|_| crate::sys::sched::of(index()));
    let heir = crate::ptrace::tracee::heir();
    // It has the name of its maker (`copy_process`).
    store_name(&LINES[i].name, &comm_of(gettid()));
    let (warn, was_born) = mpsc::channel();
    ALIVE.fetch_add(1, SeqCst);
    let r = std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(move || {
            let context: Records = *r;
            drop(r);
            occupy(i, false);
            if let Some(maker) = maker {
                crate::sys::sched::inherit(i, maker);
            }
            fsemu::set_base(base);
            signals::define_mask(mask);
            crate::sys::proc::set_personality(personality);
            let tid = gettid();
            if flags & CLONE_CHILD_CLEARTID != 0 {
                CLEAR_TID.set(ctid);
            }
            for (ask, location) in [(CLONE_PARENT_SETTID, ptid), (CLONE_CHILD_SETTID, ctid)] {
                if flags & ask != 0 && location != 0 {
                    // SAFETY: the guest's int.
                    unsafe { mem::write(location, 4, u64::from(tid)) };
                }
            }
            if let Some(h) = heir {
                crate::ptrace::tracee::born(h);
            }
            let _ = warn.send(tid);
            drop(warn);
            let rsp: u64;
            // SAFETY: only reads rsp.
            unsafe { std::arch::asm!("mov {}, rsp", out(reg) rsp, options(nomem, nostack)) };
            keep_rsp(rsp);
            crate::mm::thread_born();
            if heir.is_some() {
                signals::delivery::born(&context.0);
            }
            // SAFETY: context copied from the thread that called clone, with a valid stack and rip.
            unsafe { RtlRestoreContext(&context.0, std::ptr::null()) }
        });
    if r.is_err() {
        ALIVE.fetch_sub(1, SeqCst);
        LINES[i].id.store(0, SeqCst);
        tree::drop_task();
        return -EAGAIN;
    }
    match run_blocking(|| was_born.recv()) {
        Ok(tid) => i64::from(tid),
        Err(_) => -EAGAIN,
    }
}

/// exit(2): only the current thread ends; the last one takes the process with it.
pub fn exit(code: u64) -> i64 {
    if ALIVE.fetch_sub(1, SeqCst) <= 1 {
        process::exit(code);
    }
    // A leader that leaves before the others stays a task until they end, as on Linux.
    if !my().is_some_and(|l| l.leader.load(SeqCst)) {
        tree::drop_task();
    }
    crate::ptrace::tracee::thread_ends(code as u32);
    LEAVING.set(true);
    0
}

/// Does the syscall that just ran end this thread?
pub fn end_now() -> bool {
    LEAVING.get() || dying()
}

/// Another thread did `execve`: this one must leave.
pub fn dying() -> bool {
    let m = DYING.load(SeqCst);
    // SAFETY: no preconditions.
    m != 0 && m != unsafe { GetCurrentThreadId() }
}

/// End of a thread, already on the host stack.
pub extern "win64" fn end() -> ! {
    {
        let _d = enter();
        let tid = gettid();
        crate::ptrace::tracer::thread_ends(tid);
        for (addr, len) in DEFERRED.take() {
            crate::mm::munmap(addr, len);
        }
        crate::futex::died(ROBUST.get(), tid);
        let clear = CLEAR_TID.get();
        if clear != 0 && !dying() {
            // SAFETY: guest int registered with CLONE_CHILD_CLEARTID or set_tid_address.
            unsafe { mem::write(clear, 4, 0) };
            crate::futex::wake(clear, 1);
        }
    }
    if let Some(l) = my() {
        crate::sys::sched::ending(index());
        EU.set(usize::MAX);
        release_slot(l);
    }
    // SAFETY: ends only this thread; there is nothing on this stack to undo.
    unsafe { ExitThread(0) }
}

/// The thread is in guest code or in a wait: it can be terminated without taking a lock with it.
fn can_finish(l: &Line, h: HANDLE) -> bool {
    if l.inside.load(SeqCst) {
        return false;
    }
    if l.waiting.load(SeqCst) {
        return true;
    }
    // SAFETY: zeroed CONTEXT with the requested flags; the thread is suspended.
    let mut r: Records = unsafe { std::mem::zeroed() };
    let c = &mut r.0;
    c.ContextFlags = CONTEXT_FULL;
    // SAFETY: thread handle with full access.
    if unsafe { GetThreadContext(h, c) } == 0 {
        return false;
    }
    !in_module(c.Rip)
}

/// execve in a thread: the others die, and the caller becomes the leader.
pub fn end_other() {
    let self_pid = EU.get();
    // SAFETY: no preconditions.
    DYING.store(unsafe { GetCurrentThreadId() }, SeqCst);
    let mut turns = 0u32;
    loop {
        let mut remain = false;
        for (i, l) in lines().iter().enumerate() {
            if i == self_pid || l.id.load(SeqCst) == 0 {
                continue;
            }
            remain = true;
            wake(i);
            let h = l.handle.load(SeqCst) as HANDLE;
            // First it gives them time to leave on their own, on the return from a syscall.
            if turns < 20 || h.is_null() || l.inside.load(SeqCst) {
                continue;
            }
            let _turn = crate::others::turn();
            // SAFETY: handle of the thread itself, saved in the entry.
            unsafe {
                if SuspendThread(h) == u32::MAX {
                    continue;
                }
                if can_finish(l, h) {
                    TerminateThread(h, 0);
                    release_slot(l);
                } else {
                    ResumeThread(h);
                }
            }
        }
        if !remain {
            break;
        }
        turns += 1;
        run_blocking(|| std::thread::sleep(Duration::from_millis(1)));
    }
    DYING.store(0, SeqCst);
    ALIVE.store(1, SeqCst);
    tree::one_task();
    if let Some(l) = my() {
        l.leader.store(true, SeqCst);
    }
    CLEAR_TID.set(0);
    ROBUST.set(0);
    trace!("execve: one thread left");
}

pub fn set_tid_address(addr: u64) -> i64 {
    CLEAR_TID.set(addr);
    i64::from(gettid())
}

pub fn set_robust_list(head: u64, size: u64) -> i64 {
    if size != 24 {
        return -EINVAL;
    }
    ROBUST.set(head);
    0
}

/// get_robust_list: only the calling thread's list (the one the loader tracks).
pub fn get_robust_list(tid: u64, head: u64, size: u64) -> i64 {
    if tid != 0 && tid != u64::from(gettid()) {
        return -EPERM;
    }
    if head == 0 || size == 0 {
        return -EFAULT;
    }
    // SAFETY: the guest's out pointers.
    unsafe {
        mem::write(head, 8, ROBUST.get());
        mem::write(size, 8, 24);
    }
    0
}

/// The first 15 bytes of `name`, up to a NUL.
fn kept(name: &[u8]) -> [u8; 16] {
    let mut n = [0u8; 16];
    let k = name
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(name.len())
        .min(15);
    n[..k].copy_from_slice(&name[..k]);
    n
}

fn store_name(to: &Name, name: &[u8]) {
    let n = kept(name);
    for (word, bytes) in to.iter().zip(n.chunks(8)) {
        word.store(
            u64::from_le_bytes(bytes.try_into().expect("8 bytes")),
            SeqCst,
        );
    }
}

fn load_name(from: &Name) -> [u8; 16] {
    let mut n = [0u8; 16];
    for (word, bytes) in from.iter().zip(n.chunks_mut(8)) {
        bytes.copy_from_slice(&word.load(SeqCst).to_le_bytes());
    }
    n
}

fn name_at(tid: u32) -> &'static Name {
    let other = (tid != pid()).then(|| find(tid)).flatten();
    other.map_or(&LEADER_NAME, |i| &LINES[i].name)
}

/// The name of thread `tid` of this process, with the NULs after it.
pub fn name_of(tid: u32) -> [u8; 16] {
    load_name(name_at(tid))
}

/// The name of thread `tid` as `/proc` shows it.
pub fn comm_of(tid: u32) -> Vec<u8> {
    let n = name_of(tid);
    n.split(|&b| b == 0).next().unwrap_or_default().to_vec()
}

/// Renames thread `tid` (`set_task_comm`): the first 15 bytes of `name`.
pub fn set_name_of(tid: u32, name: &[u8]) {
    let to = name_at(tid);
    store_name(to, name);
    // The others read the name of the process from what it publishes.
    if std::ptr::eq(to, &LEADER_NAME) {
        crate::procfs::publish();
    }
}

/// The name a program starts with (`execve`), not published yet.
pub fn start_name(name: &[u8]) {
    store_name(&LEADER_NAME, name);
}

/// munmap that can reach the stack in use (musl tears down its own stack before exiting).
pub fn munmap(addr: u64, len: u64) -> i64 {
    let here = process::guest_rsp();
    // At the very top of its mapping rsp sits one past the range.
    if here > addr && here <= addr.saturating_add(len) && ALIVE.load(SeqCst) > 1 {
        DEFERRED.with_borrow_mut(|a| a.push((addr, len)));
        return 0;
    }
    crate::mm::munmap(addr, len)
}
