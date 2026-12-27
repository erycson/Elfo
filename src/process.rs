//! Guest processes: fork/vfork/clone are the native NT clone (`RtlCloneUserProcess`),
//! which copies the whole address space copy-on-write. Shared views stay
//! shared, and handles (descriptors, pipes) are inherited.

use crate::files::locks;
use crate::fsemu;
use crate::ptrace::tracer;
use crate::ram::common;
use crate::signals::Info;
use crate::sys::errno::{ECHILD, EFAULT, EINVAL, ENOMEM, ENOSYS, ERESTART};
use crate::{futex, mem, signals, threads, trace, tree};
use std::collections::BTreeSet;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use windows_sys::Wdk::System::Threading::NtQueryInformationProcess;
use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, FILETIME, GENERIC_READ, GENERIC_WRITE,
    HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, WriteFile,
};
use windows_sys::Win32::System::Console::{
    AttachConsole, FreeConsole, GetConsoleMode, GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE,
    STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
};
use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapLock, HeapUnlock};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::{
    CRITICAL_SECTION, CreateEventW, ExitProcess, GetCurrentProcess, GetCurrentThreadId,
    GetExitCodeProcess, GetProcessId, GetProcessTimes, INFINITE, OpenProcess, PROCESS_DUP_HANDLE,
    PROCESS_QUERY_INFORMATION, PROCESS_SYNCHRONIZE, SetEvent, TerminateProcess, TlsAlloc,
    WaitForMultipleObjects, WaitForSingleObject, WakeByAddressAll,
};

const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
const CLONE_SETTLS: u64 = 0x0008_0000;
const CLONE_THREAD: u64 = 0x0001_0000;
const CLONE_CHILD_SETTID: u64 = 0x0100_0000;

const WNOHANG: u64 = 1;
const WUNTRACED: u64 = 2;
const WCONTINUED: u64 = 8;
const WEXITED: u64 = 4;
const WNOWAIT: u64 = 0x0100_0000;
const P_ALL: u64 = 0;
const P_PID: u64 = 1;
const P_PGID: u64 = 2;
const CLD_EXITED: u32 = 1;
const CLD_KILLED: u32 = 2;
const CLD_TRAPPED: u32 = 4;
const CLD_STOPPED: u32 = 5;
const CLD_CONTINUED: u32 = 6;

/// Marks, in the Windows exit code, a death by signal (the number sits in the low byte).
const BY_SIGNAL: u32 = 0xE1F0_0000;
/// Marks there an end that is the container's own, for the process of Elfo that waits for it. One
/// without a mark came from outside: `taskkill` leaves 1, which a program may end with too.
const BY_ITSELF: u32 = 0xE1F1_0000;
/// Tells a process that the one that started it knows [`BY_ITSELF`].
pub const VAR_AWAITED: &str = "ELFO_END_AWAITED";
static AWAITED: AtomicBool = AtomicBool::new(false);
const STATUS_PROCESS_CLONED: i32 = 0x129;
const STATUS_NO_MEMORY: i32 = 0xC000_0017_u32 as i32;
const INHERIT_HANDLES: u32 = 2;
const PROCESS_HANDLE_INFORMATION: i32 = 51;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;

#[repr(C)]
struct InfoClone {
    len: u32,
    process: HANDLE,
    thread: HANDLE,
    pid: usize,
    tid: usize,
    image: [u8; 128],
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlCloneUserProcess(
        flags: u32,
        process_sd: *const c_void,
        thread_sd: *const c_void,
        port_debug: HANDLE,
        info: *mut InfoClone,
    ) -> i32;
}

/// A child not reaped yet. `done` is the event it sets when nothing of it is left but Windows taking
/// the process down, which costs as much as the rest of its life.
struct Child {
    pid: u32,
    /// Its pid for the guest: kept here because the tree only remembers the latest dead processes.
    virt: u32,
    process: usize,
    done: usize,
    /// Its `SIGCHLD` was sent (see [`tell_of`]).
    told: Arc<OnceLock<()>>,
}

/// In a forked process, its parent's `done` event.
static DONE: AtomicUsize = AtomicUsize::new(0);
/// Processes already reaped that Windows is still taking down: they count in the Job limits.
static DYING: Mutex<Vec<usize>> = Mutex::new(Vec::new());

static CHILDREN: Mutex<Vec<Child>> = Mutex::new(Vec::new());
/// Children from other containers that share the PID namespace: real and guest pid, and the event
/// that stands for the process, set when its container tells of its end (see `tree::across`).
static FOREIGN: Mutex<Vec<(u32, u32, usize)>> = Mutex::new(Vec::new());
/// This process was born from a fork. It is not registered with CSRSS, so it exits through the NT.
static CLONED: AtomicBool = AtomicBool::new(false);

fn children() -> std::sync::MutexGuard<'static, Vec<Child>> {
    CHILDREN.lock().expect("children mutex poisoned")
}

fn foreign() -> std::sync::MutexGuard<'static, Vec<(u32, u32, usize)>> {
    FOREIGN.lock().expect("foreign children mutex poisoned")
}

/// TEB offset of the stack requested by the clone: the trampoline swaps rsp when it is non-zero.
pub fn teb_stack_new() -> u32 {
    static SLOT: OnceLock<u32> = OnceLock::new();
    *SLOT.get_or_init(teb_slot)
}

/// TEB offset of the Windows stack pointer where the loader runs when the guest calls it.
pub fn teb_stack_host() -> u32 {
    static SLOT: OnceLock<u32> = OnceLock::new();
    *SLOT.get_or_init(teb_slot)
}

/// TEB offset of the guest's rsp at the syscall in progress: the loader runs on another stack.
pub fn teb_stack_guest() -> u32 {
    static SLOT: OnceLock<u32> = OnceLock::new();
    *SLOT.get_or_init(teb_slot)
}

/// The value of [`teb_stack_host`] in this thread.
pub fn host_rsp() -> u64 {
    let off = u64::from(teb_stack_host());
    let v: u64;
    // SAFETY: the TLS slot belongs to the loader.
    unsafe {
        std::arch::asm!("mov {v}, qword ptr gs:[{o}]", o = in(reg) off, v = out(reg) v,
            options(nostack, readonly, preserves_flags));
    }
    v
}

/// Records the guest's rsp for a syscall that arrived by exception.
pub fn keep_guest_rsp(rsp: u64) {
    let off = u64::from(teb_stack_guest());
    // SAFETY: the TLS slot belongs to the loader.
    unsafe {
        std::arch::asm!("mov qword ptr gs:[{o}], {v}", o = in(reg) off, v = in(reg) rsp,
            options(nostack, preserves_flags));
    }
}

/// The guest's rsp at the syscall in progress.
pub fn guest_rsp() -> u64 {
    let off = u64::from(teb_stack_guest());
    let v: u64;
    // SAFETY: the TLS slot belongs to the loader.
    unsafe {
        std::arch::asm!("mov {v}, qword ptr gs:[{o}]", v = out(reg) v, o = in(reg) off,
            options(nostack, readonly, preserves_flags));
    }
    v
}

/// A TLS slot of the loader, as an offset into the TEB, so generated code reaches it with gs:.
fn teb_slot() -> u32 {
    // SAFETY: no preconditions.
    let i = unsafe { TlsAlloc() };
    assert!(i < 64, "no TLS slot in the TEB");
    // TEB64.TlsSlots
    0x1480 + 8 * i
}

/// Reads and clears the stack requested by the clone (used by the VEH path).
pub fn take_stack_new() -> u64 {
    let off = u64::from(teb_stack_new());
    let v: u64;
    // SAFETY: the TLS slot belongs to the loader.
    unsafe {
        std::arch::asm!(
            "xor {v:e}, {v:e}",
            "xchg {v}, qword ptr gs:[{o}]",
            v = out(reg) v,
            o = in(reg) off,
            options(nostack),
        );
    }
    v
}

fn ask_stack(sp: u64) {
    let off = u64::from(teb_stack_new());
    // SAFETY: the TLS slot belongs to the loader.
    unsafe {
        std::arch::asm!("mov qword ptr gs:[{o}], {v}", o = in(reg) off, v = in(reg) sp,
            options(nostack, preserves_flags));
    }
}

/// fork, vfork and clone without CLONE_THREAD. `stack` != 0 is the child's rsp.
pub fn clone(flags: u64, stack: u64, ptid: u64, ctid: u64, tls: u64) -> i64 {
    clone_process(flags, stack, ptid, ctid, tls, None)
}

/// Fork that the guest does not see (HEALTHCHECK): no SIGCHLD, outside `wait4`. Returns 0 in the child,
/// which continues on this thread, and the pid in the parent, with the child's handle in `h` (owned by the caller).
pub fn clone_hidden(h: &mut HANDLE) -> i64 {
    clone_process(17, 0, 0, 0, 0, Some(h))
}

/// Did the process end with exit code 0 (and not by a signal)?
pub fn exited_ok(code: u32) -> bool {
    decode(code) == (0, 0)
}

/// The Windows exit code with which a process killed by `signal` ends.
pub fn killed_code(signal: u32) -> u32 {
    BY_SIGNAL | signal
}

/// The exit status as a shell shows it: the code, or 128 + signal.
pub fn guest_exit_code(code: u32) -> i32 {
    match decode(code) {
        (0, c) => c as i32,
        (s, _) => 128 + s as i32,
    }
}

/// Whether the process above waits for the mark of [`own_end`]. Taken from the environment, so that
/// nothing this one starts has it. To be called while there is a single thread.
pub fn take_env() {
    if std::env::var_os(VAR_AWAITED).is_some() {
        AWAITED.store(true, Ordering::Relaxed);
        // SAFETY: a single thread, the caller's promise.
        unsafe { std::env::remove_var(VAR_AWAITED) };
    }
}

/// The Windows exit code with which the first process of a container, or one above it, ends with
/// `code` by itself.
fn own_end(code: u32) -> u32 {
    if AWAITED.load(Ordering::Relaxed) && !cloned() {
        BY_ITSELF | code & 0xff
    } else {
        code
    }
}

/// Ends this process of Elfo with `code`, with nothing of the container to be tidied.
pub fn leave(code: i32) -> ! {
    std::process::exit(own_end(code as u32) as i32)
}

/// The status of a run whose process, started with [`VAR_AWAITED`], left the Windows exit code
/// `code`. One that was ended from outside with its program `up` was killed, whatever the code, as
/// Docker says of a `SIGKILL`; one that never got there keeps the code, which tells of the start.
pub fn end_of_run(code: u32, up: bool) -> i32 {
    match decode(code) {
        (0, c) if code & 0xFFFF_FF00 == BY_ITSELF => c as i32,
        (0, _) if up => crate::status::KILLED,
        (_, _) if !up => code as i32,
        (signal, _) => 128 + signal as i32,
    }
}

/// The task charged for a process being forked, given back when it is dropped.
struct Charge(bool);

impl Drop for Charge {
    fn drop(&mut self) {
        if self.0 {
            crate::tree::drop_task();
        }
    }
}

fn clone_process(
    flags: u64,
    stack: u64,
    ptid: u64,
    ctid: u64,
    tls: u64,
    hidden: Option<&mut HANDLE>,
) -> i64 {
    if flags & CLONE_THREAD != 0 {
        return -ENOSYS;
    }
    // `--pids-limit`: the child is charged to this process until it has its own slot. The
    // loader's forks (`exec`, health checks) enter the container as Docker's do, unrefused.
    let charged = threads::runs_guest();
    if charged && !crate::tree::add_task() {
        return -crate::sys::errno::EAGAIN;
    }
    let charge = Charge(charged);
    crate::oom::know_images();
    // Held until the child has its copies of the associations.
    crate::files::socket::table::open();
    let hubs = crate::files::sctp_hubs();
    let held: Vec<_> = hubs.iter().map(|h| h.before_fork()).collect();
    // The child has only this thread: no other can be holding a loader lock.
    threads::for_world();
    // In the AppContainer the child needs its own channel to the file broker.
    let channel = crate::hostfs::child_channel();
    // The child would see the file without what the volume cache has not yet written.
    crate::files::overlay::everything_now();
    crate::files::cache::give_up();
    // Clear the slot first: the child inherits the TEB as it is.
    take_stack_new();
    let base_fs = fsemu::base();
    let console = Console::current();
    // Asked before the temp FS lock: the descriptor table is always taken first.
    let locked = crate::files::has_locks()
        .then(locks::Warning::new)
        .flatten();
    // Also before it: the child holds what is open, and the last to close it is told apart.
    let open = crate::files::share_descriptions();
    crate::files::share_masters(false);
    // And the epoll sets, which parent and child go on sharing.
    crate::files::wait::before_fork();
    // The temp FS lock covers the child's registration (memory is created before it). The clone
    // itself is made without it, or the forks of the container would be made one at a time.
    let mut temp_fs = Some(common::lock());
    let handed = common::handed(std::process::id());
    inherit_handles();
    let parent = std::process::id();
    let slot = tree::reserve(hidden.is_some());
    let entry = (slot.filter(|_| hidden.is_none())).and_then(tree::expect_child);
    drop(charge);
    let done = inheritable_event();
    // The child does nothing before it is registered.
    let registered = inheritable_event();

    let mut info = InfoClone {
        len: size_of::<InfoClone>() as u32,
        process: ptr::null_mut(),
        thread: ptr::null_mut(),
        pid: 0,
        tid: 0,
        image: [0; 128],
    };
    let run = |info: &mut InfoClone| {
        // SAFETY: `info` has the layout of RTL_USER_PROCESS_INFORMATION.
        unsafe {
            RtlCloneUserProcess(
                INHERIT_HANDLES,
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                info,
            )
        }
    };
    // Threads that `for_world` does not see (one starting or ending, or one of Windows) also use
    // these locks. The clone leaves them free in the child, but not their lists of waiters.
    let locks = [heap_lock(), Some(peb_lock(0x38)), Some(peb_lock(0x110))];
    // Refused while there is nothing to undo: the lists of the parent take the child afterwards.
    let room = crate::ram::before_fork().is_some();
    let winsock = crate::afd::before_fork();
    assert!(!dies_in_fork(), "told to die in fork");
    let mut bus = None;
    let mut st = STATUS_NO_MEMORY;
    if room {
        if let Some(lock) = temp_fs.take() {
            common::cloning(lock);
        }
        st = run(&mut info);
        common::cloned();
        if st != STATUS_PROCESS_CLONED {
            temp_fs = Some(common::lock());
            bus = Some(common::bus_lock());
            // What others put in this process, or closed in it, the child may have or not: another
            // is made, with nobody at it. So it is when the room was taken by other forks.
            if st >= 0
                && (common::handed(std::process::id()) != handed
                    || crate::ram::before_fork().is_none())
            {
                trace!("fork: made again, the handles changed meanwhile");
                discard(&info);
                inherit_handles();
                st = match crate::ram::before_fork() {
                    Some(()) => run(&mut info),
                    None => STATUS_NO_MEMORY,
                };
            }
        }
    }
    // The limit may be taken by a child that was reaped and is not gone yet.
    if st < 0 && room {
        bus = None;
        if wait_dying() {
            bus = Some(common::bus_lock());
            inherit_handles();
            if crate::ram::before_fork().is_some() {
                st = run(&mut info);
            }
        }
    }
    if st == STATUS_PROCESS_CLONED {
        wait_registered(registered, parent);
        // First, while this process has only one thread.
        locks.into_iter().flatten().for_each(forget_waiters);
        CLONED.store(true, Ordering::Relaxed);
        DONE.store(done as usize, Ordering::Relaxed);
        crate::hostfs::in_child(channel);
        fsemu::set_base(if flags & CLONE_SETTLS != 0 {
            tls
        } else {
            base_fs
        });
        console.reattach(parent);
        if let Some(e) = entry {
            tree::has_child(e, parent, std::process::id());
        }
        if let Some(v) = slot {
            tree::was_born(v, std::process::id(), parent);
        }
        // The lock belongs to the parent: there is nothing to release here.
        std::mem::forget(bus);
        std::mem::forget(temp_fs);
        std::mem::forget(held);
        threads::in_child();
        crate::mm::in_child();
        crate::smaps::in_child();
        crate::neighbors::in_child();
        crate::gpu::in_child();
        crate::limits::publish_to_oom_killer();
        futex::in_child();
        // By the child itself: it may close before its parent learns its pid.
        open.iter()
            .for_each(|&at| locks::handed(at, std::process::id()));
        crate::files::in_child();
        crate::afd::in_child(winsock);
        crate::bell::in_child();
        crate::sysv::in_child();
        locks::in_child();
        if let Some(warning) = locked {
            crate::files::inherit_locks();
            warning.warn();
        }
        signals::in_child();
        // Last: collect the signals the parent already sent, which the cleanup above would erase.
        if let Some(v) = slot {
            tree::in_child(v);
        }
        // The parent's children are siblings of this process, not children.
        for f in children().drain(..) {
            // SAFETY: inherited copy of the handle, only for this process.
            unsafe {
                CloseHandle(f.process as HANDLE);
                CloseHandle(f.done as HANDLE);
            }
        }
        for h in dying().drain(..) {
            // SAFETY: inherited copy.
            unsafe { CloseHandle(h as HANDLE) };
        }
        for f in foreign().drain(..) {
            // SAFETY: inherited copy.
            unsafe { CloseHandle(f.2 as HANDLE) };
        }
        if hidden.is_some() {
            return 0;
        }
        if flags & CLONE_CHILD_SETTID != 0 && ctid != 0 {
            // SAFETY: guest int.
            unsafe { mem::write(ctid, 4, u64::from(tree::my())) };
        }
        if let Some(h) = crate::ptrace::tracee::heir() {
            crate::ptrace::tracee::born(h);
        }
        ask_stack(stack);
        return 0;
    }
    if st >= 0 {
        crate::cpusets::inherit(info.process);
        // Already in the tree before releasing the temp FS: whatever is created from here on reaches it.
        if let Some(e) = entry {
            tree::has_child(e, parent, info.pid as u32);
        }
        if let Some(v) = slot {
            tree::was_born(v, info.pid as u32, parent);
        }
        crate::ram::to_child(info.pid as u32);
        crate::files::scm_rights::to_child(info.pid as u32);
        crate::files::wait::to_child(info.pid as u32);
        crate::files::fifo::to_child(info.pid as u32);
        crate::files::inotify::to_child(info.pid as u32);
        crate::sysv::to_child(info.pid as u32);
        for hub in &hubs {
            hub.to_child(info.process, info.pid as u32);
        }
    }
    drop(held);
    if st < 0 {
        open.iter().for_each(|&at| locks::handed(at, 0));
        crate::files::share_masters(true);
    }
    drop(bus);
    drop(temp_fs);
    // SAFETY: the event made above, which the child has a handle of its own to.
    unsafe {
        SetEvent(registered);
        CloseHandle(registered);
    }
    // A guest thread holds back the next fork by itself; a loader one (health check, `docker
    // exec`) enters its gate before letting it go.
    let _gate = if threads::runs_guest() {
        threads::resume_world();
        None
    } else {
        Some(threads::resume_world_hosted())
    };
    crate::hostfs::release_child_channel(channel);
    if st < 0 {
        trace!("RtlCloneUserProcess failed: {st:#x}");
        if let Some(v) = slot {
            tree::give_up(v);
        }
        if let Some(e) = entry {
            tree::no_child(e);
        }
        // SAFETY: nobody else has the event.
        unsafe { CloseHandle(done) };
        return -ENOMEM;
    }
    // Before the guest runs here again: the child must have taken over the inherited locks.
    if let Some(warning) = locked {
        warning.wait(info.process);
    }
    // SAFETY: handles returned to the parent.
    unsafe { CloseHandle(info.thread) };
    if let Some(h) = hidden {
        *h = info.process;
        // SAFETY: hidden processes are waited on through their handle.
        unsafe { CloseHandle(done) };
        return info.pid as i64;
    }
    let child_virtual = match tree::virt(info.pid as u32) {
        0 => info.pid as u32,
        v => v,
    };
    let child = Child {
        pid: info.pid as u32,
        virt: child_virtual,
        process: info.process as usize,
        done: done as usize,
        told: Arc::default(),
    };
    watch(&child);
    children().push(child);
    if flags & CLONE_PARENT_SETTID != 0 && ptid != 0 {
        // SAFETY: guest int.
        unsafe { mem::write(ptid, 4, u64::from(child_virtual)) };
    }
    i64::from(child_virtual)
}

/// Ends a clone that is still waiting to be registered.
fn discard(clone: &InfoClone) {
    // SAFETY: the handles are of the clone, and only this call has them.
    unsafe {
        TerminateProcess(clone.process, 0);
        // It counts for the limit of processes until it is gone.
        WaitForSingleObject(clone.process, INFINITE);
        CloseHandle(clone.process);
        CloseHandle(clone.thread);
    }
}

/// In the child: waits until its parent told the others of it, or ended before that.
fn wait_registered(registered: HANDLE, parent: u32) {
    // SAFETY: the inherited handle of the event, closed once.
    unsafe {
        while WaitForSingleObject(registered, 10) == WAIT_TIMEOUT && !tree::gone(parent) {}
        CloseHandle(registered);
    }
}

/// The critical section of the process heap (an NT heap): the pointer in the heap's header whose
/// target names this thread as the owner while it holds the heap. Found once, as its place varies
/// with the version of Windows.
fn heap_lock() -> Option<usize> {
    static LOCK: OnceLock<Option<usize>> = OnceLock::new();
    *LOCK.get_or_init(|| {
        // SAFETY: the default heap of the process.
        let heap = unsafe { GetProcessHeap() };
        // SAFETY: as above; unlocked below.
        if unsafe { HeapLock(heap) } == 0 {
            return None;
        }
        let base = heap as usize;
        // SAFETY: the id of the calling thread.
        let me = unsafe { GetCurrentThreadId() } as usize;
        let found = (0..0x400).step_by(size_of::<usize>()).find_map(|at| {
            // SAFETY: the first page of a heap is its header, always committed.
            let p = unsafe { *((base + at) as *const usize) };
            // SAFETY: inside that page: the owner of a CRITICAL_SECTION is at offset 16.
            (p > base
                && p < base + 0xFE0
                && p % 8 == 0
                && unsafe { *((p + 16) as *const usize) } == me)
                .then_some(p)
        });
        // SAFETY: locked above.
        unsafe { HeapUnlock(heap) };
        found
    })
}

/// A critical section that the PEB points to: `FastPebLock` (0x38) or `LoaderLock` (0x110).
fn peb_lock(offset: usize) -> usize {
    let lock: usize;
    // SAFETY: the PEB is at gs:[0x60] and both fields are pointers, at fixed places on x64.
    unsafe {
        std::arch::asm!("mov {p}, qword ptr gs:[0x60]", "mov {p}, qword ptr [{p} + {o}]",
            p = out(reg) lock, o = in(reg) offset, options(nostack, readonly, preserves_flags));
    }
    lock
}

/// Who waits for a lock does so in a list of the process, which the clone copies: threads of the
/// parent stay in it, and the next release would wake one of them instead of a thread that exists
/// here. Waking all of them empties the list.
fn forget_waiters(lock: usize) {
    for field in (0..size_of::<CRITICAL_SECTION>()).step_by(4) {
        // SAFETY: only wakes whoever waits on the address.
        unsafe { WakeByAddressAll((lock + field) as *const c_void) };
    }
}

fn inheritable_event() -> HANDLE {
    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: ptr::null_mut(),
        bInheritHandle: 1,
    };
    // SAFETY: anonymous manual-reset event, unsignaled.
    unsafe { CreateEventW(&sa, 1, 0, ptr::null()) }
}

fn duplicate(h: HANDLE) -> Option<HANDLE> {
    let mut copy: HANDLE = ptr::null_mut();
    // SAFETY: duplicates a live handle of this process.
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            h,
            GetCurrentProcess(),
            &mut copy,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    (ok != 0).then_some(copy)
}

fn signaled(h: usize) -> bool {
    // SAFETY: event or process handle of this process.
    unsafe { WaitForSingleObject(h as HANDLE, 0) == WAIT_OBJECT_0 }
}

/// The exit code of a child that ended: what it reported, or what Windows has when it was killed.
fn exit_code(f: &Child) -> Option<u32> {
    if signaled(f.done) {
        if let Some(code) = tree::exit_of(f.pid, f.virt) {
            return Some(code);
        }
        // A newer process recorded its end in the same entry. This one set the event as the last
        // thing it did before ending with that code. It cannot be left for the next look: the
        // guest may have had its SIGCHLD and have nothing else to wake it.
        // SAFETY: process handle of this process.
        unsafe { WaitForSingleObject(f.process as HANDLE, INFINITE) };
    } else if !signaled(f.process) {
        return None;
    }
    let mut code = 0;
    // SAFETY: terminated process, or the event that stands for one (see `zombie`), which has no
    // id: `GetExitCodeProcess` answers 0 for it, and says it did well.
    unsafe {
        if GetProcessId(f.process as HANDLE) != 0 {
            GetExitCodeProcess(f.process as HANDLE, &mut code);
        } else {
            // Nothing else ends a process with no time to leave its code.
            code = tree::code_left(f.pid, f.virt)
                .unwrap_or_else(|| code_by_signal(signals::SIGKILL, false));
        }
    }
    crate::trace!("process {} was killed: 0x{code:x}", f.virt);
    Some(code)
}

/// Whether a child that ended may have been killed, which leaves its own children to nobody.
/// `done` alone does not tell: that of an orphan taken from a killed parent is its process.
fn fell(f: &Child) -> bool {
    !signaled(f.done) || tree::exit_of(f.pid, f.virt).is_none()
}

/// The child left the list: its handle is kept while Windows still counts the process.
fn retire(f: Child) {
    tree::reaped(f.pid);
    let mut list = dying();
    list.push(f.process);
    list.retain(|&h| {
        let gone = signaled(h);
        if gone {
            // SAFETY: handle from the list, closed once.
            unsafe { CloseHandle(h as HANDLE) };
        }
        !gone
    });
    // SAFETY: the child's event, not waited on once it left the list.
    unsafe { CloseHandle(f.done as HANDLE) };
}

fn dying() -> std::sync::MutexGuard<'static, Vec<usize>> {
    DYING.lock().expect("dying mutex poisoned")
}

/// Waits for the reaped processes to be gone. False if there was none.
fn wait_dying() -> bool {
    let list = std::mem::take(&mut *dying());
    for &h in &list {
        // SAFETY: handle from the list, closed once.
        unsafe {
            WaitForSingleObject(h as HANDLE, INFINITE);
            CloseHandle(h as HANDLE);
        }
    }
    !list.is_empty()
}

/// Raises SIGCHLD for a child that ended with `code`, once. As on Linux, it comes before anyone can
/// have waited for the child: a `wait` that is faster than the thread that watches does it, and one
/// that is not lets that thread finish.
fn tell_of(told: &OnceLock<()>, pid: u32, virt: u32, code: u32) {
    told.get_or_init(|| {
        let (signal, output) = decode(code);
        let (como, value) = if signal != 0 {
            (CLD_KILLED, signal)
        } else {
            (CLD_EXITED, output)
        };
        let mut info = Info::new(signals::SIGCHLD, como as i32, pid);
        info.virt = virt;
        info.value = u64::from(value);
        signals::send(info);
    });
}

/// Raises SIGCHLD when the child ends.
fn watch(child: &Child) {
    // The thread has its own handles, independent of whoever reaps the child.
    let both = (
        duplicate(child.process as HANDLE),
        duplicate(child.done as HANDLE),
    );
    let (Some(process), Some(done)) = both else {
        return;
    };
    let child = Child {
        pid: child.pid,
        virt: child.virt,
        process: process as usize,
        done: done as usize,
        told: Arc::clone(&child.told),
    };
    let r = std::thread::Builder::new()
        .stack_size(64 << 10)
        .spawn(move || {
            let both = [child.done as HANDLE, child.process as HANDLE];
            // SAFETY: handles exclusive to this thread.
            unsafe { WaitForMultipleObjects(2, both.as_ptr(), 0, INFINITE) };
            let code = exit_code(&child).unwrap_or_default();
            if fell(&child) {
                let _p = threads::port_host();
                settle(child.pid);
            }
            for h in both {
                // SAFETY: closed once, here.
                unsafe { CloseHandle(h) };
            }
            let _p = threads::port_host();
            tree::receive();
            crate::ram::scan();
            watch_orphans();
            if signals::collect_alone() {
                collect_finished();
            }
            // Whoever traces it hears first.
            while tracer::elsewhere(child.virt) {
                threads::run_blocking(|| std::thread::sleep(std::time::Duration::from_millis(5)));
            }
            // `wait4` with too many children to watch their events.
            threads::wake_all();
            tell_of(&child.told, child.pid, child.virt, code);
        });
    if r.is_err() {
        trace!("no thread to watch the child: there will be no SIGCHLD");
    }
}

/// The orphans this process watches, and the pid of the process whose list it is: a fork copies
/// the list, but not the threads.
static ADOPTED: Mutex<(u32, BTreeSet<u32>)> = Mutex::new((0, BTreeSet::new()));

fn adopted() -> std::sync::MutexGuard<'static, (u32, BTreeSet<u32>)> {
    let mut a = ADOPTED.lock().expect("orphans mutex poisoned");
    let me = std::process::id();
    if a.0 != me {
        *a = (me, BTreeSet::new());
    }
    a
}

/// What a child that ended left running has no parent to notice its end, and may be killed with
/// no way to tidy up: whoever saw the child go watches it, to release what it held in RAM, as the
/// init that Linux would give it to does. With the gate of [`threads::port_host`].
fn watch_orphans() {
    for pid in tree::orphans() {
        if !adopted().1.insert(pid) {
            continue;
        }
        // SAFETY: opens only to wait; closed by the thread.
        let h = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) } as usize;
        let watcher = (h != 0).then(|| {
            std::thread::Builder::new()
                .stack_size(64 << 10)
                .spawn(move || {
                    // SAFETY: handle exclusive to this thread, closed once.
                    unsafe {
                        WaitForSingleObject(h as HANDLE, INFINITE);
                        CloseHandle(h as HANDLE);
                    }
                    let _p = threads::port_host();
                    adopted().1.remove(&pid);
                    settle(pid);
                    crate::ram::scan();
                    watch_orphans();
                })
        });
        if !matches!(watcher, Some(Ok(_))) {
            trace!("no thread to watch orphan {pid}");
            adopted().1.remove(&pid);
        }
    }
}

/// Takes the orphans given to this process, which is pid 1 or a child subreaper: from then on they
/// are its children, which it hears of and waits for.
pub fn adopt_given() {
    // Held throughout, so that a wait never sees a child neither given nor listed.
    let mut list = children();
    let mut any = false;
    while let Some((pid, virt, parent, process, done)) = tree::take_given() {
        let child = Child {
            pid,
            virt,
            process: process as usize,
            done: done as usize,
            told: Arc::default(),
        };
        if parent == std::process::id() {
            adopt(&mut list, child);
            any = true;
        } else {
            carry(child);
        }
    }
    while let Some((pid, virt)) = tree::take_foreign() {
        let Some(child) = stand_in(pid, virt, false) else {
            continue;
        };
        if let Some(event) = duplicate(child.process as HANDLE) {
            foreign().push((pid, virt, event as usize));
        }
        adopt(&mut list, child);
        any = true;
    }
    foreign().retain(|&(pid, virt, event)| {
        let runs = tree::code_left(pid, virt).is_none();
        if !runs {
            // SAFETY: handle of the list, closed once.
            unsafe {
                SetEvent(event as HANDLE);
                CloseHandle(event as HANDLE);
            }
        }
        runs
    });
    drop(list);
    if any {
        threads::wake_all();
    }
}

fn adopt(list: &mut Vec<Child>, child: Child) {
    watch(&child);
    list.push(child);
}

/// Watches an orphan of this container for its parent, the first process of another container that
/// shares its PID namespace, whose handles cannot leave this one.
fn carry(child: Child) {
    tree::hand_over(child.pid, child.virt);
    let r = std::thread::Builder::new()
        .stack_size(64 << 10)
        .spawn(move || {
            let both = [child.done as HANDLE, child.process as HANDLE];
            // SAFETY: handles exclusive to this thread.
            unsafe { WaitForMultipleObjects(2, both.as_ptr(), 0, INFINITE) };
            let code = exit_code(&child).unwrap_or_default();
            let _p = threads::port_host();
            if fell(&child) {
                settle(child.pid);
            }
            tree::tell_end(child.pid, child.virt, code, times(both[1]));
            crate::ram::scan();
            for h in both {
                // SAFETY: closed once, here.
                unsafe { CloseHandle(h) };
            }
        });
    if r.is_err() {
        trace!("no thread to watch an orphan for another container");
    }
}

/// A process that takes orphans, and the right to put handles in it.
struct Reaper {
    of: tree::Reaper,
    process: HANDLE,
}

impl Reaper {
    fn of(of: tree::Reaper) -> Option<Self> {
        // SAFETY: opens only to duplicate handles into it; closed by `drop`.
        let process = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, of.by) };
        if process.is_null() {
            trace!("process {} cannot be opened: it takes no orphans", of.by);
            return None;
        }
        Some(Self { of, process })
    }

    /// Its own handle for what `h` is here.
    fn handle(&self, h: usize) -> Option<u64> {
        let mut theirs: HANDLE = ptr::null_mut();
        // SAFETY: duplicates a live handle of this process into the other.
        let ok = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                h as HANDLE,
                self.process,
                &mut theirs,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        (ok != 0).then_some(theirs as u64)
    }

    fn give(&self, f: &Child) {
        let (Some(process), Some(done)) = (self.handle(f.process), self.handle(f.done)) else {
            return;
        };
        // Whoever takes them makes room at once, unless it is stopped.
        for _ in 0..1000 {
            if tree::give_to(self.of, f.pid, f.virt, process, done) {
                tree::wake(self.of.by);
                return;
            }
            tree::wake(self.of.by);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        trace!("no room to give child {} to {}", f.virt, self.of.by);
    }
}

impl Drop for Reaper {
    fn drop(&mut self) {
        // SAFETY: opened by `of`.
        unsafe { CloseHandle(self.process) };
    }
}

/// This process is ending: what it leaves, running or not yet waited for, goes to the nearest
/// child subreaper above it or, without one, to pid 1. docker-init (`--init`) reaps by itself.
fn give_children_away() {
    adopt_given();
    let list = std::mem::take(&mut *children());
    if list.is_empty() {
        return;
    }
    match tree::reaper_above().and_then(Reaper::of) {
        Some(reaper) => list.iter().for_each(|f| reaper.give(f)),
        None => tree::forget(std::process::id()),
    }
}

/// A child that was killed gave nothing away: its parent does it, with what still runs. Before the
/// last handle of the child is closed, while its pid is nobody else's. With the gate of
/// [`threads::port_host`].
pub fn settle(dead: u32) {
    // A `wait` and the thread that watches the child both do it: the second one to come finds the
    // orphans already listed, not on their way.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().expect("orphans mutex poisoned");
    settle_alone(dead);
}

fn settle_alone(dead: u32) {
    settle_running(dead);
    // Those it had not waited for. One killed with it left its own, which go to the same reaper.
    for (pid, virt) in tree::zombies_of(dead) {
        if !tree::exist(pid) {
            settle_alone(pid);
        }
        let Some(to) = tree::reaper_from_here() else {
            continue;
        };
        let here = to.by == std::process::id();
        let reaper = if here { None } else { Reaper::of(to) };
        if !here && reaper.is_none() || !tree::pass(pid, dead, to.parent) {
            continue;
        }
        let Some(child) = stand_in(pid, virt, true) else {
            continue;
        };
        let Some(reaper) = reaper else {
            take(child, to);
            continue;
        };
        reaper.give(&child);
        // SAFETY: handles of this function.
        unsafe {
            CloseHandle(child.process as HANDLE);
            CloseHandle(child.done as HANDLE);
        }
    }
    if tree::reaper_from_here().is_none() {
        tree::forget(dead);
    }
}

/// An orphan whose handles are already in this process, which is its reaper or watches it for one.
fn take(child: Child, to: tree::Reaper) {
    if to.parent == to.by {
        adopt(&mut children(), child);
        threads::wake_all();
    } else {
        carry(child);
    }
}

/// A child whose handles are not to be had, as they went with its parent or are in another
/// container: an event stands for them, set once it ended. What it left is in the tree.
fn stand_in(pid: u32, virt: u32, ended: bool) -> Option<Child> {
    // SAFETY: anonymous manual-reset event.
    let process = unsafe { CreateEventW(ptr::null(), 1, i32::from(ended), ptr::null()) };
    let done = (!process.is_null()).then(|| duplicate(process)).flatten()?;
    Some(Child {
        pid,
        virt,
        process: process as usize,
        done: done as usize,
        told: Arc::default(),
    })
}

fn settle_running(dead: u32) {
    for (pid, virt, from) in tree::left_by(dead) {
        let Some(to) = tree::reaper_from_here() else {
            return;
        };
        let here = to.by == std::process::id();
        // SAFETY: opens to wait and to query; closed by whoever reaps it, or below.
        let h = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_INFORMATION, 0, pid) };
        // Its event is lost with the parent that made it: the process itself tells of its end.
        let Some(done) = (!h.is_null()).then(|| duplicate(h)).flatten() else {
            // It ended too, killed with its parent, and leaves its own.
            if tree::gone(pid) {
                settle_alone(pid);
            }
            continue;
        };
        let child = Child {
            pid,
            virt,
            process: h as usize,
            done: done as usize,
            told: Arc::default(),
        };
        let reaper = if here { None } else { Reaper::of(to) };
        // Of all who see the end of `dead`, one does it.
        if (here || reaper.is_some()) && tree::claim(pid, from, to.parent) {
            let Some(reaper) = reaper else {
                take(child, to);
                continue;
            };
            reaper.give(&child);
        } else if tree::gone(pid) {
            settle_alone(pid);
        }
        // SAFETY: handles of this function.
        unsafe {
            CloseHandle(h);
            CloseHandle(done);
        }
    }
}

/// Removes from the list, without counting them for anyone, the children that already ended.
fn collect_finished() {
    // The thread that watches a child and a `wait` both do it: the one that finds no child left
    // must not say so before the other has done away with it.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().expect("collecting mutex poisoned");
    let ended: Vec<Child> = children()
        .extract_if(.., |f| signaled(f.done) || signaled(f.process))
        .collect();
    for f in ended {
        if fell(&f) {
            settle(f.pid);
        }
        retire(f);
    }
}

/// Is `pid` a child that has not been reaped yet?
pub fn is_child(pid: u32) -> bool {
    children().iter().any(|f| f.pid == pid)
}

/// The pid the guest has for child `real`, not reaped yet.
pub fn child_virt(real: u32) -> Option<u32> {
    let list = children();
    list.iter().find(|f| f.pid == real).map(|f| f.virt)
}

/// The Windows process of the child `virt`, not reaped yet.
pub fn child_real(virt: u32) -> Option<u32> {
    let list = children();
    list.iter().find(|f| f.virt == virt).map(|f| f.pid)
}

/// This process is part of a fork tree (it may share memory with another).
pub fn has_relatives() -> bool {
    CLONED.load(Ordering::Relaxed) || !children().is_empty()
}

/// The clone inherits only the inheritable handles: Linux fork inherits all of them.
fn inherit_handles() {
    let mut buf = vec![0u64; 1024];
    loop {
        let mut used = 0;
        // SAFETY: writable buffer of the stated size; -1 is the process itself.
        let st = unsafe {
            NtQueryInformationProcess(
                GetCurrentProcess(),
                PROCESS_HANDLE_INFORMATION,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
                &mut used,
            )
        };
        if st == STATUS_INFO_LENGTH_MISMATCH {
            let n = (used as usize / 8 + 512).max(buf.len() * 2);
            buf.resize(n, 0);
            continue;
        }
        if st < 0 {
            trace!("handle list unavailable: {st:#x}");
            return;
        }
        break;
    }
    // Header of 2 words; each entry is 40 bytes, starts with the handle and has its attributes
    // in the low half of the fifth word.
    const OBJ_INHERIT: u64 = 2;
    for i in 0..buf[0] as usize {
        // Most were already made inheritable by an earlier fork.
        // And those that only keep a section alive (see `section::KEPT_ACCESS`) stay here.
        if buf[2 + 5 * i + 4] & OBJ_INHERIT != 0
            || buf[2 + 5 * i + 3] as u32 == crate::section::KEPT_ACCESS
        {
            continue;
        }
        let h = buf[2 + 5 * i] as usize as HANDLE;
        // A handle closed since the list was taken only raises the invalid-handle exception.
        crate::veh::tolerate_invalid_handle(|| {
            // SAFETY: handle of the process itself; failure has no effect on those that do not accept the flag.
            unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) }
        });
    }
}

const DEFAULTS: [STD_HANDLE; 3] = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];

/// Which of the standard handles are the console. The clone is not attached to the console and must
/// reattach to it.
struct Console {
    handles: [HANDLE; 3],
    console: [bool; 3],
}

impl Console {
    fn current() -> Console {
        // SAFETY: no preconditions.
        let handles = DEFAULTS.map(|id| unsafe { GetStdHandle(id) });
        let console = handles.map(|h| {
            let mut mode = 0;
            // SAFETY: any handle; fails if it is not a console.
            unsafe { GetConsoleMode(h, &mut mode) != 0 }
        });
        Console { handles, console }
    }

    fn reattach(&self, parent: u32) {
        if !self.console.contains(&true) {
            return;
        }
        // SAFETY: swaps the console of the process itself.
        unsafe {
            FreeConsole();
            if AttachConsole(parent) == 0 {
                return;
            }
        }
        for (i, id) in DEFAULTS.into_iter().enumerate() {
            let h = if self.console[i] {
                let name: Vec<u16> = if i == 0 { "CONIN$\0" } else { "CONOUT$\0" }
                    .encode_utf16()
                    .collect();
                // SAFETY: NUL-terminated name.
                unsafe {
                    CreateFileW(
                        name.as_ptr(),
                        GENERIC_READ | GENERIC_WRITE,
                        FILE_SHARE_READ | FILE_SHARE_WRITE,
                        ptr::null(),
                        OPEN_EXISTING,
                        0,
                        ptr::null_mut(),
                    )
                }
            } else {
                // AttachConsole replaces the standard handles; the redirected ones are restored.
                self.handles[i]
            };
            // SAFETY: valid or null handle.
            unsafe { SetStdHandle(id, h) };
        }
    }
}

/// Ends the process with the Windows exit code already built.
fn end(code: u32) -> ! {
    crate::veh::tolerate_invalid_handle_from_now_on();
    let code = if CLONED.load(Ordering::Relaxed) {
        tree::leaves(code)
    } else {
        code
    };
    crate::trace::tell_calls();
    if CLONED.load(Ordering::Relaxed) {
        // Before anyone can learn of this end: who waits for it may look for them next.
        give_children_away();
    } else {
        // A `kill` from outside may find the program already at its end: that end goes on.
        static ENDING: AtomicU32 = AtomicU32::new(0);
        // SAFETY: a thread number, never 0.
        let me = unsafe { GetCurrentThreadId() };
        match ENDING.compare_exchange(0, me, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => {}
            // This very end failed: there is no more to do.
            // SAFETY: ends the whole process.
            Err(by) if by == me => unsafe { ExitProcess(own_end(code)) },
            Err(_) => loop {
                threads::run_blocking(|| std::thread::sleep(std::time::Duration::from_secs(1)));
            },
        }
        crate::charge::leaving();
        crate::oci_hooks::settle();
        // Before anything of the container is written back or saved: the others could still write.
        tree::end_others();
        // What they wrote on the terminal is all there now.
        crate::tty::finish();
        crate::requests::settle();
        tree::bequeath(code_by_signal(signals::SIGKILL, false));
    }
    if !CLONED.load(Ordering::Relaxed) {
        crate::oci_hooks::keep_rootfs();
    }
    crate::files::close_sockets();
    crate::files::overlay::everything();
    crate::files::cache::give_up();
    crate::files::cache::on_exit();
    crate::sysv::end();
    // Shared writable mappings must go back to the file before exiting.
    crate::nfs::client::finish();
    crate::mm::flush_shared();
    // Before the parent hears of the end, as on Linux.
    crate::files::report_closed();
    // A forked process tells its parent it ended before Windows takes it down, so what the parent
    // could notice is released here. With other threads still running, the parent waits for Windows.
    let tell = CLONED.load(Ordering::Relaxed) && threads::alone();
    if tell {
        crate::mm::release_disk_views();
        crate::files::close_all();
    }
    // Dockerfile `build`: whatever the RUN left in RAM becomes the next layer.
    if !CLONED.load(Ordering::Relaxed)
        && let Some(p) = std::env::var_os("ELFO_DUMP")
        && let Err(e) = crate::layer::write_all(p.as_ref())
    {
        eprintln!("[loader] ELFO_DUMP: {e}");
    }
    // The writable layer stays with the container record.
    if !CLONED.load(Ordering::Relaxed) {
        crate::layer::save_last();
        if !crate::sandbox::is_child()
            && let Some(id) = crate::status::current_id()
        {
            crate::layer::collect(id);
        }
    }
    // After the layer: without the sandbox this process owns the record, and its entry, which
    // tells where the layer is to go, leaves the registry here.
    crate::status::finish(guest_exit_code(code));
    if CLONED.load(Ordering::Relaxed) {
        tree::leave_groups();
    }
    crate::ptrace::tracee::process_ends(status_of(code));
    // Whoever finds it gone from the table finds its code.
    let recorded = CLONED.load(Ordering::Relaxed) && tree::ended(code);
    // Only now: the sweep of another process takes what a process outside the table holds in the
    // RAM files, and its descriptors and mappings were still being released above.
    tree::left();
    crate::mm::trace_arrivals();
    crate::ram::common::end();
    tree::leave_memory();
    // SAFETY: ends the whole process; there is no state to preserve.
    unsafe {
        if CLONED.load(Ordering::Relaxed) {
            let done = DONE.load(Ordering::Relaxed);
            if tell && done != 0 && recorded {
                SetEvent(done as HANDLE);
            }
            TerminateProcess(GetCurrentProcess(), code);
        }
        ExitProcess(own_end(code))
    }
}

/// This process was made by `fork`: threads of the parent are not in it.
pub fn cloned() -> bool {
    CLONED.load(Ordering::Relaxed)
}

/// exit / exit_group.
pub fn exit(code: u64) -> ! {
    crate::charge::sync();
    end(code as u32 & 0xff)
}

/// Death by signal. The root process exits with 128+signal, as a shell would show.
pub fn die_by_signal(signal: u32) -> ! {
    crate::charge::sync();
    // SIGKILL of the first process takes the container down with nothing tidied: the volume cache is
    // left for recovery, and the new file that was still only in RAM is lost. In the others what was
    // written survives the process, as in the Linux page cache.
    if signal == crate::signals::SIGKILL && !CLONED.load(Ordering::Relaxed) {
        crate::files::overlay::abandon();
        crate::files::cache::abandon();
    }
    if CLONED.load(Ordering::Relaxed) {
        end(BY_SIGNAL | signal)
    }
    end(128 + signal)
}

/// The text of a panic, written with no memory and no lock: the other threads may be stopped with
/// either.
struct Text {
    bytes: [u8; 1024],
    len: usize,
}

impl std::fmt::Write for Text {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let n = s.len().min(self.bytes.len() - self.len);
        self.bytes[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

/// A panic of the loader in a guest thread, or with the lock of the common memory, ends the
/// process at once, as `SIGABRT` would. Unwinding stops at the exception handler, and the abort
/// and its backtrace may wait for a thread that `fork` stopped: the process would stay, with the
/// lock, and the container with it. Once it is gone the lock goes to who waits for it.
pub fn die_on_panic() {
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !threads::runs_guest() && !crate::ram::common::held() {
            return usual(info);
        }
        let mut text = Text {
            bytes: [0; 1024],
            len: 0,
        };
        let _ = std::fmt::Write::write_fmt(
            &mut text,
            format_args!("[loader] process {}: {info}\n", std::process::id()),
        );
        let root = !cloned();
        if root {
            crate::tty::restore_now();
        }
        let mut written = 0;
        // SAFETY: the buffer is on this stack; the process ends here.
        unsafe {
            WriteFile(
                GetStdHandle(STD_ERROR_HANDLE),
                text.bytes.as_ptr(),
                text.len as u32,
                &mut written,
                ptr::null_mut(),
            );
            let code = code_by_signal(signals::SIGABRT, root);
            TerminateProcess(GetCurrentProcess(), own_end(code));
        }
    }));
}

/// For the tests: the children panic as they fork, with the lock of the common memory.
fn dies_in_fork() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("ELFO_DIE_IN_FORK").is_some()) && cloned()
}

/// Windows exit code for a process killed from outside by the signal.
pub fn code_by_signal(signal: u32, root: bool) -> u32 {
    if root {
        128 + signal
    } else {
        BY_SIGNAL | signal
    }
}

/// The status `wait4` gives for a process that ended with `code`.
pub fn status_of(code: u32) -> u32 {
    let (signal, exit) = decode(code);
    exit << 8 | signal
}

/// State in the wait format: (signal or 0, exit code).
fn decode(code: u32) -> (u32, u32) {
    if code & 0xFFFF_FF00 == BY_SIGNAL {
        return (code & 0x7f, 0);
    }
    if code & 0xFFFF_FF00 == BY_ITSELF {
        return (0, code & 0xff);
    }
    match code {
        0xC000_013A => (2, 0), // Ctrl+C: SIGINT
        0xC000_001D => (4, 0), // illegal instruction: SIGILL
        0x8000_0003 => (5, 0), // breakpoint: SIGTRAP
        0xC000_0409 => (6, 0), // abort: SIGABRT
        0xC000_0094 => (8, 0), // division by zero: SIGFPE
        // Access violation, or a stack that could not grow: SIGSEGV.
        0xC000_0005 | 0xC000_00FD => (11, 0),
        c if c >= 0xC000_0000 => (9, 0),
        c => (0, c & 0xff),
    }
}

/// What wait can count.
struct Wants {
    finished: bool,
    stopped: bool,
    continued: bool,
    nohang: bool,
    /// Removes what it counted (the zombie stops existing).
    collect: bool,
}

/// Child that `serve` accepts and whose state changed. `None` with WNOHANG.
fn wait(serve: impl Fn(u32, u32) -> bool, q: Wants) -> Result<Option<Collected>, i64> {
    'again: loop {
        adopt_given();
        // `SIGCHLD` ignored: no child is left to be waited for.
        if signals::collect_alone() {
            collect_finished();
        }
        // The threads this process traces, then its children.
        let (traces, found) = tracer::found(&serve, q.finished, q.collect);
        if let Some((virt, what)) = found {
            let state = match what {
                tracer::What::Stopped(code) => State::Trapped(code),
                tracer::What::Ended(status) if status & 0x7f != 0 => State::Dead(status & 0x7f),
                tracer::What::Ended(status) => State::Left(status >> 8),
            };
            return Ok(Some(Collected {
                virt,
                state,
                spent: Spent::default(),
            }));
        }
        let mut hidden = false;
        let handles: Vec<HANDLE> = {
            let mut list = children();
            let mut candidates: Vec<usize> = (0..list.len())
                .filter(|&i| serve(list[i].virt, list[i].pid))
                .collect();
            if candidates.is_empty() && !traces {
                return Err(-ECHILD);
            }
            for &i in &candidates {
                let (pid, virt) = (list[i].pid, list[i].virt);
                if q.finished
                    && !tracer::elsewhere(virt)
                    && let Some(code) = exit_code(&list[i])
                {
                    if traces && tracer::threads_wait(pid, status_of(code)) {
                        drop(list);
                        continue 'again;
                    }
                    if signals::collect_alone() {
                        // It ended since the look above, and is nobody's to wait for.
                        drop(list);
                        continue 'again;
                    }
                    tree::receive();
                    let collected = collect(&list[i], code);
                    let told = Arc::clone(&list[i].told);
                    if !q.collect {
                        drop(list);
                        tell_of(&told, pid, virt, code);
                    } else {
                        let f = list.remove(i);
                        drop(list);
                        tracer::forget(pid);
                        tell_of(&told, pid, virt, code);
                        if fell(&f) {
                            settle(pid);
                        }
                        collected.spent.count();
                        retire(f);
                    }
                    return Ok(Some(collected));
                }
                // Of one it traces, it sees the stops of the tracing.
                if traces && tracer::mine(virt) {
                    continue;
                }
                if let Some(stopped) = tree::change(pid, q.stopped, q.continued, q.collect) {
                    return Ok(Some(Collected {
                        virt,
                        state: match stopped {
                            Some(s) => State::Stopped(s),
                            None => State::Continued,
                        },
                        spent: Spent::default(),
                    }));
                }
            }
            // The end of one that another process traces is not to be seen yet.
            candidates.retain(|&i| {
                let other = tracer::elsewhere(list[i].virt);
                hidden |= other;
                !other
            });
            // Up to 31 children, both ways of ending fit in one wait.
            let events = candidates.len() <= 31;
            candidates
                .iter()
                .flat_map(|&i| [events.then_some(list[i].done), Some(list[i].process)])
                .flatten()
                .map(|h| h as HANDLE)
                .collect()
        };
        if q.nohang {
            return Ok(None);
        }
        if threads::dying() || signals::delivery() {
            return Err(-ERESTART);
        }
        let n = handles.len().min(63);
        // With more children it does not fit in a single wait: look at all of them again from time to time.
        // Stops do not signal the handle; SIGCHLD wakes the event, with a safety margin.
        let ms = if handles.len() > n {
            10
        } else if q.stopped || q.continued || traces || hidden {
            50
        } else {
            INFINITE
        };
        // The thread's event wakes the wait when a signal arrives.
        let mut targets = handles[..n].to_vec();
        targets.push(threads::event());
        // SAFETY: valid handles.
        threads::run_blocking(|| unsafe {
            WaitForMultipleObjects(targets.len() as u32, targets.as_ptr(), 0, ms)
        });
    }
}

#[derive(Clone, Copy)]
enum State {
    Left(u32),
    Dead(u32),
    Stopped(u32),
    /// Stopped for its tracer.
    Trapped(u32),
    Continued,
}

struct Collected {
    /// The child, as the guest knows it.
    virt: u32,
    state: State,
    spent: Spent,
}

/// What a child spent.
#[derive(Default)]
struct Spent {
    /// (user, system) in units of 100 ns.
    times: (u64, u64),
    /// The most memory it had, in bytes.
    memory: u64,
    /// What it kept for its parent (see `iocount`).
    used: [u64; tree::USED],
}

impl Spent {
    fn of(f: &Child) -> Spent {
        let h = f.process as HANDLE;
        // SAFETY: structure of integers only.
        let mut m: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
        m.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        // SAFETY: process handle, and a structure of the size it says.
        unsafe { K32GetProcessMemoryInfo(h, &mut m, m.cb) };
        Spent {
            times: tree::times_left(f.pid, f.virt).unwrap_or_else(|| times(h)),
            memory: m.PeakWorkingSetSize as u64,
            used: tree::used_in_life(f.pid, f.virt),
        }
    }

    /// Adds it to what the children of this process spent.
    fn count(&self) {
        crate::iocount::waited_for(self.used, self.times, self.memory);
    }

    /// The times and the memory, with those of the children it waited for (`RUSAGE_BOTH`).
    fn total(&self) -> ((u64, u64), u64) {
        let (user, kernel, memory) = crate::iocount::children(&self.used);
        (
            (self.times.0 + user, self.times.1 + kernel),
            self.memory.max(memory),
        )
    }
}

/// User and kernel times of a process, in units of 100 ns.
fn times(h: HANDLE) -> (u64, u64) {
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut c, mut s, mut k, mut u) = (zero, zero, zero, zero);
    // SAFETY: process handle and valid output pointers.
    unsafe {
        GetProcessTimes(h, &mut c, &mut s, &mut k, &mut u);
    }
    let t = |f: FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
    (t(u), t(k))
}

fn collect(f: &Child, raw: u32) -> Collected {
    let (signal, code) = decode(raw);
    let virt = f.virt;
    Collected {
        virt,
        state: if signal != 0 {
            State::Dead(signal)
        } else {
            State::Left(code)
        },
        spent: Spent::of(f),
    }
}

/// struct rusage: the two CPU times and the greatest memory.
pub fn write_rusage(end: u64, (times, memory): ((u64, u64), u64)) {
    if end == 0 {
        return;
    }
    // SAFETY: 144-byte guest struct rusage.
    let b = unsafe { mem::slice_mut(end, 144) };
    b.fill(0);
    for (i, t) in [times.0, times.1].into_iter().enumerate() {
        b[16 * i..16 * i + 8].copy_from_slice(&(t / 10_000_000).to_le_bytes());
        b[16 * i + 8..16 * i + 16].copy_from_slice(&(t % 10_000_000 / 10).to_le_bytes());
    }
    // ru_maxrss, in KiB.
    b[32..40].copy_from_slice(&(memory / 1024).to_le_bytes());
}

/// wait4(pid, status, options, rusage).
pub fn wait4(pid: u64, status: u64, options: u64, rusage: u64) -> i64 {
    adopt_given();
    let target = pid as i32;
    let self_pid = std::process::id();
    let serve = |virt: u32, real: u32| match target {
        -1 => true,
        a if a > 0 => virt == a as u32,
        // 0 is the process's own group; < -1, the group -pid. Without a record (already dead) it counts.
        a => {
            let g = if a == 0 {
                tree::group(self_pid)
            } else {
                Some(a.unsigned_abs())
            };
            tree::group(real).is_none_or(|x| Some(x) == g)
        }
    };
    let wants = Wants {
        finished: true,
        stopped: options & WUNTRACED != 0,
        continued: options & WCONTINUED != 0,
        nohang: options & WNOHANG != 0,
        collect: true,
    };
    match wait(serve, wants) {
        Ok(Some(c)) => {
            if status != 0 {
                let v = match c.state {
                    State::Left(code) => code << 8,
                    State::Dead(signal) => signal,
                    State::Stopped(code) | State::Trapped(code) => code << 8 | 0x7f,
                    State::Continued => 0xffff,
                };
                // SAFETY: guest int.
                unsafe { mem::write(status, 4, u64::from(v)) };
            }
            write_rusage(rusage, c.spent.total());
            i64::from(c.virt)
        }
        Ok(None) => 0,
        Err(e) => e,
    }
}

/// waitid(idtype, id, siginfo, options, rusage).
pub fn waitid(kind: u64, id: u64, info: u64, options: u64, rusage: u64) -> i64 {
    // In waitid, 2 is WSTOPPED.
    if options & (WEXITED | WUNTRACED | WCONTINUED) == 0 || !matches!(kind, P_ALL | P_PID | P_PGID)
    {
        return -EINVAL;
    }
    if info == 0 {
        return -EFAULT;
    }
    let serve = |virt: u32, real: u32| match kind {
        P_PID => virt == id as u32,
        P_PGID => tree::group(real).is_none_or(|g| g == id as u32),
        _ => true,
    };
    let wants = Wants {
        finished: options & WEXITED != 0,
        stopped: options & WUNTRACED != 0,
        continued: options & WCONTINUED != 0,
        nohang: options & WNOHANG != 0,
        collect: options & WNOWAIT == 0,
    };
    let r = wait(serve, wants);
    // SAFETY: 128-byte guest siginfo_t.
    let b = unsafe { mem::slice_mut(info, 128) };
    match r {
        Ok(c) => {
            b.fill(0);
            if let Some(c) = c {
                let (como, value) = match c.state {
                    State::Left(code) => (CLD_EXITED, code),
                    State::Dead(signal) => (CLD_KILLED, signal),
                    State::Stopped(signal) => (CLD_STOPPED, signal),
                    State::Trapped(code) => (CLD_TRAPPED, code),
                    State::Continued => (CLD_CONTINUED, signals::SIGCONT),
                };
                let mut si = Info::new(signals::SIGCHLD, como as i32, 0);
                si.virt = c.virt;
                si.value = u64::from(value);
                b.copy_from_slice(&si.bytes());
                write_rusage(rusage, c.spent.total());
            }
            0
        }
        Err(e) => e,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_code_becomes_signal_or_exit() {
        assert_eq!(decode(3), (0, 3));
        assert_eq!(decode(0x103), (0, 3));
        assert_eq!(decode(BY_SIGNAL | 13), (13, 0));
        assert_eq!(decode(0xC000_0005), (11, 0));
        assert_eq!(decode(BY_ITSELF | 3), (0, 3));
    }

    #[test]
    fn an_end_without_the_mark_came_from_outside() {
        // Its own, the one that a guest may leave too, of a crash and of the OOM killer.
        assert_eq!(end_of_run(BY_ITSELF | 1, true), 1);
        assert_eq!(end_of_run(BY_ITSELF, true), 0);
        assert_eq!(end_of_run(1, true), 137);
        assert_eq!(end_of_run(0, true), 137);
        assert_eq!(end_of_run(u32::MAX, true), 137);
        assert_eq!(end_of_run(0xC000_0005, true), 139);
        assert_eq!(end_of_run(killed_code(signals::SIGKILL), true), 137);
        // A start that failed.
        assert_eq!(end_of_run(BY_ITSELF | 127, false), 127);
        assert_eq!(end_of_run(101, false), 101);
    }
}
