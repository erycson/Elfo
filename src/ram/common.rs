//! The memory the process tree shares for the temp FS: a reserved section, inherited by
//! fork at the same address (pointers are valid in all), with its own allocator and a single lock.
//!
//! A `tmpfs` volume has a heap of its own, a named section at an address its name decides, which
//! every running container that mounts it maps: its files are the same in all of them, and are
//! gone with the last one. The lock takes every heap of the process, its own first.
//!
//! The bus is one more heap, with a lock of its own ([`bus_lock`]), that every container of the
//! store maps: what Linux keeps in the kernel and containers that share a volume meet through
//! (FIFOs, inotify) and the addresses of the volumes' heaps.

use crate::section;
use crate::shape::{Name, Shared, fixed, many, mix, shapes, shared};
use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, HANDLE, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::Memory::PAGE_READWRITE;
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, GetCurrentProcessId, GetCurrentThreadId, GetProcessIdOfThread,
    OpenThread, ReleaseMutex, SetEvent, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SYNCHRONIZE,
    WaitForSingleObject,
};

/// Address reserved for the metadata; memory is charged as it is used.
const SIZE: u64 = 1 << 30;
const GRAIN: u64 = 1 << 16;
/// The shape of the memory ([`Head`]) is part of the names of what containers share, so that those
/// of two versions of Elfo that run at the same time do not see each other's. It follows the
/// structures by itself; this is only for what is there to MEAN something else (another unit, other
/// values of a field, another order of the locks) in the same structures: then it goes up.
const MEANING: u32 = 1;
/// Block classes: 2^4 to 2^29 bytes.
const SMALLER: u32 = 4;
const CLASSES: usize = 26;

#[repr(C)]
struct Head {
    /// Next never-used byte (offset) and end of the commit.
    top: u64,
    with: u64,
    /// Returned blocks, per class (address of the first; each one holds the next).
    free: [u64; CLASSES],
    /// List of all files.
    nodes: u64,
    /// The registry of SysV IPC and POSIX queues (0 = none yet).
    sysv: u64,
    /// Root processes of the containers of a shared IPC namespace.
    members: Vector,
    /// The process that holds the sections of the files in each of them (see `holder`).
    holders: Vector,
    /// The /dev/shm of the namespace's first container (0 = not set) and its size.
    shm: u64,
    shm_size: u64,
    /// Bytes ever added to the files of the temp FS (never goes down): see `growth`.
    grown: u64,
    /// The lock: [`me`] of the owner, with [`CONTENDED`] when others may be waiting; 0 is free.
    owner: u64,
    /// Times the owner has taken it again.
    again: u64,
    /// The rest is only used in the bus.
    bus: Bus,
}
shared!(Head {
    top, with, free, nodes, sysv, members, holders, shm, shm_size, grown, owner, again, bus,
} MEANING, SIZE, GRAIN, SMALLER, SHARED_AT, VOLUMES_AT, BUS_AT, all_kept());

/// What the modules keep in the memory besides [`Head`]: only these fit in a block or a [`Vector`]
/// ([`listed`]), and their shapes are part of that of the memory.
const KEPT: &[&[u64]] = &[
    shapes!(
        u8,
        u32,
        u64,
        (u32, u32),
        (u64, u64),
        (u32, u32, u64),
        Vector,
        Slot,
        Private
    ),
    super::KEPT,
    super::cursor::KEPT,
    super::space::KEPT,
    crate::audio::alsa::KEPT,
    crate::files::console::KEPT,
    crate::files::fifo::KEPT,
    crate::files::inotify::KEPT,
    crate::files::permissions::KEPT,
    crate::files::pty::KEPT,
    crate::files::scm_rights::KEPT,
    crate::files::wait::KEPT,
    crate::rewrite::built::KEPT,
    crate::scans::KEPT,
    crate::sysv::KEPT,
];

const fn all_kept() -> u64 {
    let (mut hash, mut i) = (many(&[]), 0);
    while i < KEPT.len() {
        hash = mix(hash, many(KEPT[i]));
        i += 1;
    }
    hash
}

/// Whether a type of this shape is in [`KEPT`].
const fn listed(shape: u64) -> bool {
    let mut i = 0;
    while i < KEPT.len() {
        let mut j = 0;
        while j < KEPT[i].len() {
            if KEPT[i][j] == shape {
                return true;
            }
            j += 1;
        }
        i += 1;
    }
    false
}

/// Told in the record of a container, for the commands of other versions.
pub fn shape() -> u64 {
    Head::SHAPE
}

/// What the containers of one store share (zeroed is empty).
#[repr(C)]
pub struct Bus {
    /// Where the open FIFOs and the inotify state are (0 = not created yet). Under [`bus_lock`].
    pub fifos: u64,
    pub watches: u64,
    /// What guests did to files on disk lately, to tell it from what Windows did.
    pub recent: u64,
    /// Descriptors in transit over `SCM_RIGHTS`, and `(pid, root)` of whoever listens.
    pub passage: u64,
    /// The mode and owner the guests gave to files on disk (see `files::permissions`).
    pub permissions: u64,
    /// The new names on disk that do not have them yet.
    pub creations: crate::files::permissions::Creations,
    pub listeners: Vector,
    /// The POSIX message queues (their addresses), which containers may pass to each other.
    pub mqueues: Vector,
    /// The addresses of the `tmpfs` volumes' heaps: a [`Vector`] of [`Slot`].
    slots: Vector,
    /// inotify watches on what other containers may see, so that they know to report changes.
    pub shared_watches: AtomicU32,
    /// Processes sleeping on each of the shared bells (see `bell`).
    pub bells: [AtomicU32; crate::bell::SHARED],
    /// Renames and removals of directories the guests did (see `files::follow`).
    pub moves: AtomicU64,
    /// Renames of directories on disk only.
    pub folders: AtomicU64,
    /// Modes and owners given to files on disk (see `files::permissions`).
    pub given: AtomicU64,
    /// Calls of the guests that may have changed what a directory lists (see `files::follow`).
    pub changes: AtomicU64,
    /// Times a file in memory lost bytes that somebody may have mapped (see `mm::follow`).
    pub cuts: AtomicU64,
    /// Who has each [`turn`] (see [`me`]; 0 is free).
    turns: [AtomicU64; TURNS],
    /// Starts and ends of the renames over a name on disk, by the turn of that name.
    replaced: [AtomicU64; TURNS],
    /// Odd while names on disk are on their way to another place (see `files::follow`).
    pub swaps: AtomicU64,
    /// Counts the journals started (see [`journals`]).
    journals: AtomicU64,
    /// Counts the handles that other processes put in, or closed in, those whose pid falls in each
    /// place (see [`handed`]).
    handed: [AtomicU32; HANDED],
    /// The positions of files on disk being used, each in the place its description falls on.
    positions: [Position; POSITIONS],
}
shared!(Bus {
    fifos,
    watches,
    recent,
    passage,
    permissions,
    creations,
    listeners,
    mqueues,
    slots,
    shared_watches,
    bells,
    moves,
    folders,
    given,
    changes,
    cuts,
    turns,
    replaced,
    swaps,
    journals,
    handed,
    positions,
});

/// The use of a position that Windows keeps, which any process with the description may move.
#[repr(C)]
struct Position {
    /// Who has the turn (see [`me`]; 0 is free).
    turn: AtomicU64,
    /// The description whose position is away from where it belongs, and that place; 0 = none.
    away: AtomicU64,
    back: AtomicU64,
}
shared!(Position { turn, away, back });

const POSITIONS: usize = 1024;

const HANDED: usize = 64;

const TURNS: usize = 64;

/// The address a `tmpfs` volume has while some container uses it.
#[repr(C)]
#[derive(Clone, Copy)]
struct Slot {
    key: u64,
    index: u64,
    members: Vector,
}
shared!(Slot {
    key,
    index,
    members
});

const CONTENDED: u64 = 1 << 63;
/// Tries before sleeping. The lock is held for well under a microsecond at a time, and a thread that
/// sleeps for it costs many times that to wake: with a few tries, all of them end up asleep and
/// each release wakes the next. Of 100, 1000, 3000 and 8000, more than 3000 gave no more.
const SPINS: u32 = 3000;
/// The same for a turn of the bus, which is held for longer.
const TURN_SPINS: u32 = 100;

/// What stays each container's own even when the IPC namespace (and so this memory) is shared.
#[repr(C)]
struct Private {
    watches: u64,
    ptys: u64,
    perm: u64,
    uts: u64,
    scans: u64,
    sound: u64,
    built: u64,
    typed: u64,
}
shared!(Private {
    watches,
    ptys,
    perm,
    uts,
    scans,
    sound,
    built,
    typed
});

/// Where a shared namespace is mapped: the pointers inside are the same in every container.
const SHARED_AT: u64 = 0x2100_0000_0000;

fn namespace() -> Option<&'static str> {
    static NAME: OnceLock<Option<String>> = OnceLock::new();
    NAME.get_or_init(|| std::env::var(crate::ipcns::VAR_IPCNS).ok())
        .as_deref()
}

struct Heap {
    base: u64,
    /// The handle of the section, which stays open.
    section: u64,
    /// Bytes it may use: [`SIZE`], or less for a test ([`VAR_LIMIT`]).
    limit: u64,
    /// The last of those bytes, which only [`sure`] gets.
    reserve: u64,
    /// Wakes one of those waiting for the lock.
    free: HANDLE,
}

// SAFETY: the address and the handle are valid for the whole process; access is with the lock held.
unsafe impl Send for Heap {}
unsafe impl Sync for Heap {}

/// For the tests: KB of the container's own common memory, to run out of it soon.
const VAR_LIMIT: &str = "ELFO_COMMON_KB";

fn limit() -> u64 {
    std::env::var(VAR_LIMIT)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map_or(SIZE, |kb| {
            (kb << 10).next_multiple_of(GRAIN).clamp(GRAIN, SIZE)
        })
}

static HEAP: OnceLock<Heap> = OnceLock::new();

fn heap() -> &'static Heap {
    HEAP.get_or_init(|| match namespace() {
        Some(n) => open(Some(n), Some(SHARED_AT)),
        None => open(None, None),
    })
}

/// Where the heaps of the `tmpfs` volumes go, one per gigabyte.
const VOLUMES_AT: u64 = 0x2200_0000_0000;
const BUS_AT: u64 = 0x2000_0000_0000;

static BUS: OnceLock<Heap> = OnceLock::new();

/// A hash that tells this store (`ELFO_HOME`) apart: another one is another host.
pub fn home_hash() -> u64 {
    static HOME: OnceLock<u64> = OnceLock::new();
    *HOME.get_or_init(|| {
        std::env::var("ELFO_HOME")
            .unwrap_or_default()
            .to_lowercase()
            .bytes()
            .fold(0xcbf2_9ce4_8422_2325u64, |h, c| {
                (h ^ u64::from(c)).wrapping_mul(0x0100_0000_01b3)
            })
    })
}

/// The bytes of addresses a heap has.
pub const HEAP_BYTES: u64 = SIZE;

/// The handle of the section of this process's own heap, and its address.
pub fn own_section() -> (u64, u64) {
    (heap().section, heap().base)
}

/// The bytes committed of the heap that is viewed at `view`.
pub fn committed(view: u64) -> u64 {
    // SAFETY: the first page of a heap is committed before anybody is told of it.
    unsafe { (*(view as *const Head)).with }.min(SIZE)
}

fn bus_heap() -> &'static Heap {
    BUS.get_or_init(|| open(Some(&format!("bus-{:016x}", home_hash())), Some(BUS_AT)))
}

/// The containers' shared state, mapped on first use.
pub fn bus() -> *mut Bus {
    // SAFETY: field of the bus heap's header.
    unsafe { &raw mut (*(bus_heap().base as *mut Head)).bus }
}

#[repr(C)]
struct Numbers {
    last: AtomicU64,
}
shared!(Numbers { last });
// 0.2.3 and 0.2.4 count here too. The versions before count from 1 by themselves.
fixed!(Numbers = 0x0b73_680a_655c_fa35);

/// The last number given to a file in memory, or to a piece of one (0: none yet). Not in the bus:
/// what the machine names by these numbers (the address of a Unix socket) is not one store's
/// alone, so all the stores, and versions, count in one place.
pub fn numbers() -> &'static AtomicU64 {
    static NUMBERS: OnceLock<u64> = OnceLock::new();
    let at = *NUMBERS.get_or_init(|| {
        let name = Name::<Numbers>::fixed("numbers");
        let section = section::create_named(GRAIN, &name).expect("file numbers");
        let at = section::map(&section, 0, GRAIN, PAGE_READWRITE, None)
            .expect("view of the file numbers")
            .base;
        section::commit(at, GRAIN).expect("commit of the file numbers");
        // The name lasts while a handle is open: this one stays until the process ends.
        std::mem::forget(section);
        at
    });
    // SAFETY: a committed view that is never unmapped, only touched atomically.
    unsafe { &(*(at as *const Numbers)).last }
}

/// An address in the bus, for [`allocate_of`].
pub fn bus_base() -> u64 {
    bus_heap().base
}

/// The bus lock (reentrant on the same thread). Taken after [`lock`], never before it.
pub struct BusLock(());

impl Drop for BusLock {
    fn drop(&mut self) {
        unlock(bus_heap(), me());
    }
}

pub fn bus_lock() -> BusLock {
    let me = me();
    take(bus_heap(), me);
    let lock = BusLock(());
    if ending(me) {
        drop(lock);
        park();
    }
    lock
}

/// Whether `addr` is in the bus; maps it if so, as an address may arrive before the mapping.
pub fn in_bus(addr: u64) -> bool {
    let inside = addr.wrapping_sub(BUS_AT) < SIZE;
    if inside {
        bus_heap();
    }
    inside
}

/// The base of the bus, if this process has mapped it.
pub fn mapped_bus() -> Option<u64> {
    BUS.get().map(|h| h.base)
}

/// The locks over what is at `addr`: the container's, and that of the bus for what is there.
pub fn lock_at(addr: u64) -> (Lock, Option<BusLock>) {
    (lock(), in_bus(addr).then(bus_lock))
}

/// The heaps of the `tmpfs` volumes this container mounts, in address order.
static VOLUMES: OnceLock<Vec<Heap>> = OnceLock::new();

fn heaps() -> impl DoubleEndedIterator<Item = &'static Heap> {
    let volumes = VOLUMES.get().map_or(&[][..], Vec::as_slice);
    std::iter::once(heap()).chain(volumes.iter())
}

/// The IPC namespace, when the container shares one.
pub fn ipc_namespace() -> Option<&'static str> {
    namespace()
}

/// The base of the volume's heap that holds `addr`; None for this process's own.
pub fn heap_base(addr: u64) -> Option<u64> {
    let base = heap_of(addr).base;
    (base != heap().base).then_some(base)
}

/// The heap that holds `addr`; this process's own for any other address.
fn heap_of(addr: u64) -> &'static Heap {
    if let Some(bus) = BUS.get().filter(|h| addr.wrapping_sub(h.base) < SIZE) {
        return bus;
    }
    VOLUMES
        .get()
        .and_then(|v| v.iter().find(|h| addr.wrapping_sub(h.base) < SIZE))
        .unwrap_or_else(heap)
}

/// Maps a heap, creating it if this is its first process. Without a `tag`, it is private.
fn open(tag: Option<&str>, at: Option<u64>) -> Heap {
    let name = |kind: &str| tag.map(|n| Name::<Head>::shaped(kind, n));
    let section = match name("ipc") {
        Some(n) => section::create_named(SIZE, &n),
        None => section::create_reserve(SIZE),
    };
    let section = section.expect("temp FS common memory");
    let base = section::map(&section, 0, SIZE, PAGE_READWRITE, at)
        .expect("view of the common memory")
        .base;
    section::commit(base, GRAIN).expect("commit of the common memory");
    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: 1,
    };
    let wide = |kind: &str| name(kind).map(|n| n.wide());
    let (lock_name, event_name) = (wide("lock"), wide("free"));
    let pointer = |n: &Option<Vec<u16>>| n.as_ref().map_or(std::ptr::null(), |n| n.as_ptr());
    // SAFETY: inheritable mutex and event; the names, if any, end in zero.
    let (mutex, free) = unsafe {
        (
            CreateMutexW(&sa, 0, pointer(&lock_name)),
            CreateEventW(&sa, 0, 0, pointer(&event_name)),
        )
    };
    assert!(!mutex.is_null() && !free.is_null(), "common memory lock");
    // SAFETY: the first page is committed; a new one is zeroed. The mutex keeps two
    // containers that share it from initializing it at once.
    unsafe {
        WaitForSingleObject(mutex, u32::MAX);
        let c = base as *mut Head;
        if (*c).top == 0 {
            (*c).top = (size_of::<Head>() as u64).next_multiple_of(16);
            (*c).with = GRAIN;
        }
        ReleaseMutex(mutex);
    }
    // A name lasts while a handle is open, and the process above this one takes the memory of the
    // container by its handle (see `salvage`): it stays.
    let handle = section.handle();
    std::mem::forget(section);
    // What containers share is never cut: it is not only this one's.
    let limit = if tag.is_none() { limit() } else { SIZE };
    Heap {
        base,
        section: handle,
        limit,
        reserve: RESERVE.min(limit / 8),
        free,
    }
}

/// Maps the heaps of the volumes named by `keys` and joins their users. The result is the base
/// of each, in the order given. Before the guest starts, and only once.
///
/// The bus keeps the address of each volume in use: the containers that mount one agree on it,
/// and two volumes never fall on the same.
pub fn attach(keys: &[u64]) -> Result<Vec<u64>, String> {
    let mut distinct = keys.to_vec();
    distinct.sort_unstable();
    distinct.dedup();
    let _b = bus_lock();
    let mut at = Vec::new();
    let mut heaps = Vec::new();
    for &k in &distinct {
        let base = VOLUMES_AT + slot(k)? * SIZE;
        heaps.push(open(
            Some(&format!("vol-{:016x}-{k:016x}", home_hash())),
            Some(base),
        ));
        at.push((k, base));
    }
    // The lock takes them in address order, the same in every container.
    heaps.sort_unstable_by_key(|h| h.base);
    VOLUMES
        .set(heaps)
        .map_err(|_| "tmpfs volumes already mounted".to_string())?;
    // The bus lock comes after those of the heaps, never before them.
    drop(_b);
    let _t = lock();
    for h in VOLUMES.get().into_iter().flatten() {
        // SAFETY: header field, with the lock held.
        join_members(unsafe { &mut *(h.base as *mut Head) });
    }
    Ok(keys
        .iter()
        .map(|k| at.iter().find(|(key, _)| key == k).expect("attached").1)
        .collect())
}

/// The index of the address of volume `key`: the one its users have, or a free one. Joins them.
/// With the bus lock held.
fn slot(key: u64) -> Result<u64, String> {
    // SAFETY: the bus header, with its lock held; the vector is of `Slot`.
    let slots = unsafe { &mut (*bus()).slots };
    let mut i = slots.len();
    while i > 0 {
        i -= 1;
        // SAFETY: as above.
        let s = &mut unsafe { slots.slice::<Slot>() }[i];
        prune(&mut s.members);
        if s.members.len() == 0 {
            s.members.release::<u32>();
            slots.remove::<Slot>(i);
        }
    }
    // SAFETY: as above.
    let all = unsafe { slots.slice::<Slot>() };
    let full = || "out of memory for the shared state of the containers".to_string();
    if let Some(s) = all.iter_mut().find(|s| s.key == key) {
        s.members.push(std::process::id()).ok_or_else(full)?;
        return Ok(s.index);
    }
    let index = (0..1 << 16)
        .find(|i| all.iter().all(|s| s.index != *i))
        .ok_or("too many tmpfs volumes in use")?;
    slots
        .push(Slot {
            key,
            index,
            members: Vector::EMPTY,
        })
        .ok_or_else(full)?;
    // SAFETY: as above; the slot just pushed is the last.
    let new = unsafe { slots.slice::<Slot>() }.last_mut().expect("pushed");
    // The address of the field, in the bus: its elements are allocated there.
    new.members.push(std::process::id()).ok_or_else(full)?;
    Ok(index)
}

/// Whether every process of a list of them ended without leaving it. 0 is a descriptor, or a
/// child, on its way: whoever carries it counts. With the lock held.
pub fn abandoned(pids: &Vector) -> bool {
    // SAFETY: the vector is of u32.
    unsafe { pids.slice::<u32>() }
        .iter()
        .all(|&p| p != 0 && p != std::process::id() && crate::tree::gone(p))
}

/// Adds `block` to `list`, the blocks of its kind that processes hold. The last holder frees its
/// block, unless it is killed: before the list grows, `free` gets the blocks for which `ended`,
/// and takes them out of the list. With the lock held.
pub fn enlist(
    list: fn(u64) -> &'static mut Vector,
    block: u64,
    ended: impl Fn(u64) -> bool,
    free: impl Fn(u64),
) -> Option<()> {
    if list(block).full() {
        // SAFETY: the vector is of u64.
        let mut dead = unsafe { list(block).slice::<u64>() }.to_vec();
        dead.retain(|&b| ended(b));
        for b in dead {
            // Freeing one may free others.
            // SAFETY: as above.
            if unsafe { list(block).slice::<u64>() }.contains(&b) {
                free(b);
            }
        }
        let l = list(block);
        if l.len * 2 > l.cap {
            l.grow::<u64>()?;
        }
    }
    list(block).push(block)
}

/// Takes `block` out of `list`: it is about to be freed.
pub fn delist(list: &mut Vector, block: u64) {
    // SAFETY: the vector is of u64. The newest go first, most of the time.
    if let Some(i) = unsafe { list.slice::<u64>() }
        .iter()
        .rposition(|&b| b == block)
    {
        list.remove::<u64>(i);
    }
}

/// Drops the processes that ended from a vector of pids. With the lock held.
fn prune(members: &mut Vector) {
    members.retain(|&pid: &u32| !crate::tree::gone(pid));
}

/// Adds this container's root to the users of a heap, dropping those that ended.
fn join_members(head: &mut Head) {
    for (list, pid) in [
        (&mut head.members, std::process::id()),
        (&mut head.holders, super::holder::pid()),
    ] {
        prune(list);
        sure(|| list.push(pid));
    }
}

/// The processes that hold the sections of the files in the heap of `near`: this container's,
/// and that of each of the others that share it. With the lock held.
pub fn holders(near: u64) -> Vec<u32> {
    let mut all = vec![super::holder::pid()];
    // SAFETY: header field; the vector is of u32.
    let others = unsafe { (*(heap_of(near).base as *mut Head)).holders.slice::<u32>() };
    all.extend(others.iter().filter(|&&p| p != super::holder::pid()));
    all
}

/// Where the list of files of a volume is (0 = not filled yet). With the lock held.
pub fn volume_root(base: u64) -> *mut u64 {
    // SAFETY: header field of a volume's heap.
    unsafe { &raw mut (*(base as *mut Head)).shm }
}

/// The calling thread, as written in the lock.
fn me() -> u64 {
    // SAFETY: no preconditions; both only read the thread's block.
    unsafe { u64::from(GetCurrentProcessId()) << 32 | u64::from(GetCurrentThreadId()) }
}

/// Is the thread written in the lock gone, with its process killed while it held it?
fn gone(owner: u64) -> bool {
    let (pid, tid) = ((owner >> 32) as u32, owner as u32);
    // SAFETY: the handle, if any, is closed below.
    unsafe {
        let h = OpenThread(
            THREAD_SYNCHRONIZE | THREAD_QUERY_LIMITED_INFORMATION,
            0,
            tid,
        );
        if h.is_null() {
            return GetLastError() == ERROR_INVALID_PARAMETER;
        }
        // Ended, or its id is now another process's.
        let dead = WaitForSingleObject(h, 0) != WAIT_TIMEOUT || GetProcessIdOfThread(h) != pid;
        CloseHandle(h);
        dead
    }
}

/// A turn at one of the things that processes of any container do on disk one after the other.
pub struct Turn(&'static AtomicU64);

impl Drop for Turn {
    fn drop(&mut self) {
        // A forked child also has its parent's, which is not its own.
        let _ = self
            .0
            .compare_exchange(me(), 0, Ordering::Release, Ordering::Relaxed);
    }
}

/// The turns of two things, which others that need both take in the same order.
pub fn turns(a: u64, b: u64) -> (Turn, Option<Turn>) {
    let (first, second) = if turn_of(a) <= turn_of(b) {
        (a, b)
    } else {
        (b, a)
    };
    (
        turn(first),
        (turn_of(first) != turn_of(second)).then(|| turn(second)),
    )
}

fn turn_of(what: u64) -> usize {
    match what {
        0 => 0,
        what => 1 + what as usize % (TURNS - 1),
    }
}

/// Waits for the turn that `what` falls on: two things may share one. Not reentrant, and never
/// taken with a lock of the common memory held: whoever has it goes to the disk. 0 has a turn of
/// its own, taken after any other.
pub fn turn(what: u64) -> Turn {
    // SAFETY: a field of the bus, only touched atomically.
    turn_at(unsafe { &(*bus()).turns[turn_of(what)] })
}

/// The turn that the word of its own of something in the common memory gives, on the same terms.
pub fn turn_at(word: &'static AtomicU64) -> Turn {
    let me = me();
    let mut tries = 0u32;
    while let Err(now) = word.compare_exchange(0, me, Ordering::Acquire, Ordering::Relaxed) {
        tries += 1;
        match tries {
            ..TURN_SPINS => std::hint::spin_loop(),
            TURN_SPINS..1000 => std::thread::yield_now(),
            _ => {
                std::thread::sleep(std::time::Duration::from_millis(1));
                // Its process was killed in the middle.
                if now != 0 && gone(now) {
                    let _ = word.compare_exchange(now, 0, Ordering::Relaxed, Ordering::Relaxed);
                }
            }
        }
    }
    Turn(word)
}

/// The turn to use the position that Windows keeps of a file on disk open as the description
/// `id`, the same in all the processes that have it. Taken after any lock; two descriptions may
/// share one.
pub struct PositionTurn {
    at: &'static Position,
    id: u64,
    _turn: Turn,
}

/// A name no other description of a file on disk has.
pub fn position_id() -> u64 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    u64::from(std::process::id()) << 32 | u64::from(NEXT.fetch_add(1, Ordering::Relaxed))
}

pub fn position_turn(id: u64) -> PositionTurn {
    let place = (id ^ id >> 32) as usize % POSITIONS;
    // SAFETY: a field of the bus, only touched atomically.
    let at = unsafe { &(&(*bus()).positions)[place] };
    let _turn = turn_at(&at.turn);
    PositionTurn { at, id, _turn }
}

impl PositionTurn {
    /// The position belongs at `back`, and is about to leave it until [`Self::is_back`].
    pub fn leaves(&self, back: u64) {
        // What another description lost stays for whoever has it.
        if self.at.away.load(Ordering::Relaxed) == 0 {
            self.at.back.store(back, Ordering::Relaxed);
            self.at.away.store(self.id, Ordering::Release);
        }
    }

    /// Where a process that was killed left it from, if one did.
    pub fn lost(&self) -> Option<u64> {
        (self.at.away.load(Ordering::Acquire) == self.id)
            .then(|| self.at.back.load(Ordering::Relaxed))
    }

    pub fn is_back(&self) {
        if self.at.away.load(Ordering::Relaxed) == self.id {
            self.at.away.store(0, Ordering::Release);
        }
    }
}

/// A rename over the name `what`, whose turn the caller has: counted now and when this is dropped.
pub struct Replacing(&'static AtomicU64);

impl Replacing {
    pub fn start(what: u64) -> Replacing {
        let count = replaced(what);
        count.fetch_add(1, Ordering::SeqCst);
        Replacing(count)
    }
}

impl Drop for Replacing {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn replaced(what: u64) -> &'static AtomicU64 {
    // SAFETY: a field of the bus, only touched atomically.
    unsafe { &(*bus()).replaced[turn_of(what)] }
}

/// The count of the renames over the name `what`, for [`replaced_since`].
pub fn replacements(what: u64) -> u64 {
    replaced(what).load(Ordering::SeqCst)
}

/// Whether a rename over the name `what` may have been under way at some moment since the count
/// was `seen`.
pub fn replaced_since(what: u64, seen: u64) -> bool {
    // SAFETY: a field of the bus, only touched atomically.
    let turn = unsafe { &(*bus()).turns[turn_of(what)] };
    // Who has the turn gives it up only after counting the end.
    turn.load(Ordering::SeqCst) != 0 || replacements(what) != seen
}

/// How many journals of `renames` the processes started, each counted once it is on disk and
/// before the first name it tells of changes.
pub fn journals() -> &'static AtomicU64 {
    // SAFETY: a field of the bus, only touched atomically.
    unsafe { &(*bus()).journals }
}

fn wait_for_lock(h: &Heap, me: u64) {
    let word = owner(h);
    // The lock of the container comes before the others: nothing is held while waiting for it.
    let first = HEAP.get().is_some_and(|own| own.base == h.base);
    // Free because the process is ending: taking it would only leave it behind.
    let released = |now: u64| {
        if now == 0 && first && ending(me) {
            // The event may have woken this thread in the place of another.
            // SAFETY: the event of the lock.
            unsafe { SetEvent(h.free) };
            park();
        }
        now == 0
    };
    for _ in 0..SPINS {
        std::hint::spin_loop();
        if released(word.load(Ordering::Acquire))
            && word
                .compare_exchange(0, me, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
        {
            return;
        }
    }
    loop {
        let now = word.load(Ordering::Acquire);
        // Taken as contended: whoever else is waiting is woken when this thread releases it.
        if released(now) {
            if word
                .compare_exchange(0, me | CONTENDED, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                return;
            }
            continue;
        }
        if now & CONTENDED == 0
            && word
                .compare_exchange(now, now | CONTENDED, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
        {
            continue;
        }
        // SAFETY: the event of the lock. The time limit is for an owner that was killed.
        if unsafe { WaitForSingleObject(h.free, 10) } == WAIT_TIMEOUT
            && gone(now & !CONTENDED)
            && word
                .compare_exchange(
                    now | CONTENDED,
                    me | CONTENDED,
                    Ordering::Acquire,
                    Ordering::Relaxed,
                )
                .is_ok()
        {
            crate::trace!("common memory: the lock was left by {:x}", now & !CONTENDED);
            // What the dead owner had taken again dies with it.
            again(h).store(0, Ordering::Relaxed);
            super::mend(h.base);
            return;
        }
    }
}

fn owner<'a>(h: &Heap) -> &'a AtomicU64 {
    // SAFETY: an aligned field of the header, only ever accessed atomically.
    unsafe { AtomicU64::from_ptr(&raw mut (*(h.base as *mut Head)).owner) }
}

fn again<'a>(h: &Heap) -> &'a AtomicU64 {
    // SAFETY: as above; only the owner of the lock touches it.
    unsafe { AtomicU64::from_ptr(&raw mut (*(h.base as *mut Head)).again) }
}

/// The tree lock (reentrant on the same thread). Everything in the common memory is read and
/// written with it.
pub struct Lock(());

impl Drop for Lock {
    fn drop(&mut self) {
        let me = me();
        for h in heaps().rev() {
            unlock(h, me);
        }
    }
}

fn unlock(h: &Heap, me: u64) {
    // A forked child also has its parent's guards, and they are not its own.
    if owner(h).load(Ordering::Relaxed) & !CONTENDED != me {
        return;
    }
    let again = again(h);
    let times = again.load(Ordering::Relaxed);
    if times > 0 {
        again.store(times - 1, Ordering::Relaxed);
    } else if owner(h).swap(0, Ordering::Release) & CONTENDED != 0 {
        // SAFETY: the event of the lock.
        unsafe { SetEvent(h.free) };
    }
}

fn take(h: &Heap, me: u64) {
    if let Err(now) = owner(h).compare_exchange(0, me, Ordering::Acquire, Ordering::Relaxed) {
        if now & !CONTENDED == me {
            again(h).fetch_add(1, Ordering::Relaxed);
        } else {
            wait_for_lock(h, me);
        }
    }
}

/// Does the calling thread hold the lock? Only of the heaps already in use.
pub fn held() -> bool {
    let me = me();
    HEAP.get()
        .into_iter()
        .chain(BUS.get())
        .any(|h| owner(h).load(Ordering::Relaxed) & !CONTENDED == me)
}

pub fn lock() -> Lock {
    let me = me();
    let lock = loop {
        for h in heaps() {
            take(h, me);
        }
        let lock = Lock(());
        let by = CLONING.load(Ordering::Relaxed);
        if by == 0 || by == me {
            break lock;
        }
        drop(lock);
        std::thread::sleep(std::time::Duration::from_millis(1));
    };
    if ending(me) {
        drop(lock);
        park();
    }
    lock
}

/// The thread that is cloning the process ([`me`]) without the lock; 0 is none.
static CLONING: AtomicU64 = AtomicU64::new(0);

/// Lets go of the lock while the process is cloned, which takes milliseconds: the other processes
/// go on, and no other thread of this one takes it until [`cloned`], or the clone would have what
/// it left half done.
pub fn cloning(lock: Lock) {
    CLONING.store(me(), Ordering::Relaxed);
    drop(lock);
}

/// The clone was made: in the parent, before it takes the lock again, and in the child.
pub fn cloned() {
    CLONING.store(0, Ordering::Relaxed);
}

/// How many times another process changed the handles of process `pid`, or of one that counts with
/// it. `None` if this process has not mapped the bus. With the lock of the bus, nobody is doing it.
pub fn handed(pid: u32) -> Option<u32> {
    // SAFETY: field of the bus, only accessed atomically.
    mapped_bus().map(|_| unsafe { &(&(*bus()).handed)[place(pid)] }.load(Ordering::Acquire))
}

/// After a handle was put in process `pid`, or closed there, with the lock that guards the list it
/// is in. Only what is in the bus has handles in the processes that use it.
pub fn hand(pid: u32) {
    if pid != std::process::id() && mapped_bus().is_some() {
        // SAFETY: as above.
        unsafe { &(&(*bus()).handed)[place(pid)] }.fetch_add(1, Ordering::Release);
    }
}

fn place(pid: u32) -> usize {
    // Windows gives multiples of 4.
    pid as usize / 4 % HANDED
}

/// The thread that is ending the process ([`me`]); 0 is none.
static ENDING: AtomicU64 = AtomicU64::new(0);

/// Whether a thread other than `me` is ending the process. For whoever took a lock, or saw it free,
/// after [`end`] had it.
fn ending(me: u64) -> bool {
    let by = ENDING.load(Ordering::Relaxed);
    by != 0 && by != me
}

/// The process ends before this thread is needed again.
fn park() -> ! {
    loop {
        std::thread::sleep(std::time::Duration::MAX);
    }
}

/// The calling thread is about to end the process: no other takes the locks from here on. Windows
/// stops them wherever they are, and one that looks after a child that ended would leave the
/// lists half changed, for the other processes to find.
pub fn end() {
    let _t = lock();
    let _b = mapped_bus().map(|_| bus_lock());
    ENDING.store(me(), Ordering::Relaxed);
}

fn head() -> *mut Head {
    heap().base as *mut Head
}

fn grown<'a>(h: &Heap) -> &'a AtomicU64 {
    // SAFETY: an aligned field of the header, only ever accessed atomically.
    unsafe { AtomicU64::from_ptr(&raw mut (*(h.base as *mut Head)).grown) }
}

/// Counts bytes added to a file of the temp FS (the one at `addr`), by any process that shares
/// its memory.
pub fn add_growth(addr: u64, bytes: u64) {
    grown(heap_of(addr)).fetch_add(bytes, Ordering::Relaxed);
}

pub fn growth() -> u64 {
    heaps()
        .chain(BUS.get())
        .map(|h| grown(h).load(Ordering::Relaxed))
        .sum()
}

fn class(bytes: usize) -> u32 {
    bytes.next_power_of_two().trailing_zeros().max(SMALLER)
}

/// What is kept for the small lists that cannot be refused. What a guest makes the most of
/// (files, names, segments, sockets) stops before it, with an error for the guest.
const RESERVE: u64 = 1 << 20;

thread_local! {
    /// This thread is inside [`sure`].
    static SURE: Cell<bool> = const { Cell::new(false) };
}

/// Does what needs a few more bytes and has no way to fail: a process that takes what it
/// inherited, a place in a list of holders. It may use what the rest leaves ([`RESERVE`]).
/// `f` allocates before it changes anything.
pub fn sure<T>(mut f: impl FnMut() -> Option<T>) -> T {
    f().or_else(|| {
        let before = SURE.replace(true);
        let r = f();
        SURE.set(before);
        r
    })
    .expect("common memory")
}

/// Zeroed block for a `T` (aligned to 16), in the heap that holds `near` (0 is this process's
/// own). With the lock held.
pub fn allocate_of<T: Shared>(near: u64) -> Option<u64> {
    allocate_with::<T>(near, 0)
}

/// The same with `more` bytes after the `T`.
pub fn allocate_with<T: Shared>(near: u64, more: usize) -> Option<u64> {
    const { assert!(listed(T::SHAPE), "not in the KEPT of its module") };
    allocate(near, size_of::<T>() + more)
}

/// The same for `n` of them.
pub fn allocate_row<T: Shared>(near: u64, n: usize) -> Option<u64> {
    const { assert!(listed(T::SHAPE), "not in the KEPT of its module") };
    allocate(near, n * size_of::<T>())
}

/// Returns a block, asked for in the same way. With the lock held.
pub fn release_of<T: Shared>(addr: u64) {
    release_with::<T>(addr, 0);
}

pub fn release_with<T: Shared>(addr: u64, more: usize) {
    release(addr, size_of::<T>() + more);
}

pub fn release_row<T: Shared>(addr: u64, n: usize) {
    release(addr, n * size_of::<T>());
}

fn allocate(near: u64, bytes: usize) -> Option<u64> {
    let h = heap_of(near);
    let k = class(bytes);
    let i = (k - SMALLER) as usize;
    if i >= CLASSES {
        return None;
    }
    let size = 1u64 << k;
    // SAFETY: the lock gives exclusive access; the free blocks are ours.
    unsafe {
        let c = h.base as *mut Head;
        let free_slot = (*c).free[i];
        if free_slot != 0 {
            (*c).free[i] = (free_slot as *const u64).read();
            (free_slot as *mut u8).write_bytes(0, size as usize);
            return Some(free_slot);
        }
        let sure = SURE.get();
        let begin = (*c).top;
        let limit = h.limit - if sure { 0 } else { h.reserve };
        if let Some(end) = begin.checked_add(size).filter(|&f| f <= limit) {
            // A little ahead, for `sure` not to depend on what Windows still has.
            let ahead = (end + GRAIN).min(h.limit);
            if ahead > (*c).with {
                let new = ahead.next_multiple_of(GRAIN);
                let with = (*c).with;
                if section::commit(h.base + with, new - with).is_ok() {
                    (*c).with = new;
                }
            }
            if (if sure { end } else { ahead }) <= (*c).with {
                (*c).top = end;
                return Some(h.base + begin);
            }
        }
        // No more room at the end: a bigger block that was returned is cut in halves.
        let from = (i + 1..CLASSES).find(|&j| (*c).free[j] != 0)?;
        let block = (*c).free[from];
        (*c).free[from] = (block as *const u64).read();
        for j in i..from {
            let half = block + (1 << (j as u32 + SMALLER));
            (half as *mut u64).write((*c).free[j]);
            (*c).free[j] = half;
        }
        (block as *mut u8).write_bytes(0, size as usize);
        Some(block)
    }
}

fn release(addr: u64, bytes: usize) {
    if addr == 0 {
        return;
    }
    let i = (class(bytes) - SMALLER) as usize;
    // SAFETY: block from `allocate`, nobody else using it.
    unsafe {
        let c = heap_of(addr).base as *mut Head;
        (addr as *mut u64).write((*c).free[i]);
        (*c).free[i] = addr;
    }
}

/// Where the list of the files in the heap of `near` is (0 = not created yet). With the lock
/// held.
pub fn nodes_root(near: u64) -> *mut u64 {
    // SAFETY: header field.
    unsafe { &raw mut (*(heap_of(near).base as *mut Head)).nodes }
}

/// One address in each heap this process maps: its own, the volumes' and the bus.
pub fn bases() -> Vec<u64> {
    heaps().chain(BUS.get()).map(|h| h.base).collect()
}

fn private() -> *mut Private {
    static PRIVATE: OnceLock<u64> = OnceLock::new();
    let a = *PRIVATE.get_or_init(|| {
        let _t = lock();
        sure(|| allocate_of::<Private>(0))
    });
    a as *mut Private
}

/// Registers this container's root in the namespace and tells whether the namespace is shared.
pub fn join() -> bool {
    if namespace().is_none() {
        return false;
    }
    let _t = lock();
    // SAFETY: header field, with the lock held.
    join_members(unsafe { &mut *head() });
    true
}

/// The roots of the containers that share the heap of `addr`.
pub fn members(addr: u64) -> Vec<u32> {
    let _t = lock();
    // SAFETY: the vector is of u32, with the lock held.
    unsafe {
        (*(heap_of(addr).base as *mut Head))
            .members
            .slice::<u32>()
            .to_vec()
    }
}

/// Whether the container of root `root` maps the `tmpfs` volume that holds `addr`.
pub fn volume_of(addr: u64, root: u32) -> bool {
    heap_base(addr).is_some_and(|base| {
        let _t = lock();
        // SAFETY: the vector is of u32, with the lock held.
        unsafe { (*(base as *mut Head)).members.slice::<u32>() }.contains(&root)
    })
}

/// The processes that map the heap of `near`: the container's and those of the others that
/// share it.
pub fn processes(near: u64) -> Vec<u32> {
    let mut all = crate::tree::pids();
    let h = heap_of(near);
    if h.base != heap().base || namespace().is_some() {
        let _t = lock();
        // SAFETY: the vector is of u32, with the lock held.
        for &root in unsafe { (*(h.base as *mut Head)).members.slice::<u32>() }.iter() {
            all.push(root);
            all.extend(crate::tree::pids_of(root));
        }
        all.sort_unstable();
        all.dedup();
    }
    all
}

/// The /dev/shm of the namespace: offers `own` (and its size) and gets the one that counts.
pub fn shm(own: u64, size: u64) -> (u64, u64) {
    let _t = lock();
    // SAFETY: header fields, with the lock held.
    unsafe {
        let c = head();
        if (*c).shm == 0 {
            ((*c).shm, (*c).shm_size) = (own, size);
        }
        ((*c).shm, (*c).shm_size)
    }
}

/// Where the hostname and domain are (0 = not created yet). With the lock held.
pub fn uts_root() -> *mut u64 {
    // SAFETY: field of the private block.
    unsafe { &raw mut (*private()).uts }
}

/// Where the watches on what only this container sees are. With the lock held, or just to check
/// whether there was ever an inotify instance here.
pub fn watches_root() -> *mut u64 {
    // SAFETY: field of the private block.
    unsafe { &raw mut (*private()).watches }
}

/// Where the SysV IPC registry is. With the lock held.
pub fn sysv_root() -> *mut u64 {
    // SAFETY: header field.
    unsafe { &raw mut (*head()).sysv }
}

/// Where the pseudo-terminals are. With the lock held.
pub fn ptys_root() -> *mut u64 {
    // SAFETY: field of the private block.
    unsafe { &raw mut (*private()).ptys }
}

/// Where the results of disassembly are (0 = none yet). With the lock held.
pub fn scans_root() -> *mut u64 {
    // SAFETY: field of the container's own roots.
    unsafe { &raw mut (*private()).scans }
}

/// Where the patched code is (0 = none yet). With the lock held.
pub fn built_root() -> *mut u64 {
    // SAFETY: field of the container's own roots.
    unsafe { &raw mut (*private()).built }
}

/// Where the state of the sound card is (0 = none yet). With the lock held.
pub fn sound_root() -> *mut u64 {
    // SAFETY: field of the container's own roots.
    unsafe { &raw mut (*private()).sound }
}

/// Where what was typed at the console is (0 = none yet). With the lock held.
pub fn typed_root() -> *mut u64 {
    // SAFETY: field of the container's own roots.
    unsafe { &raw mut (*private()).typed }
}

/// Vector in the common memory. Zeroed is an empty vector. Only touched with the lock held.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Vector {
    ptr: u64,
    // The heap is smaller than what 32 bits count.
    len: u32,
    cap: u32,
}
shared!(Vector { ptr, len, cap });

impl Vector {
    /// Where the elements are and how many, for one that reads them from outside.
    pub fn raw(&self) -> (u64, usize) {
        (self.ptr, self.len as usize)
    }

    pub const EMPTY: Vector = Vector {
        ptr: 0,
        len: 0,
        cap: 0,
    };

    pub fn len(&self) -> usize {
        self.len as usize
    }

    /// An address in the heap the vector's elements are in (or will be).
    pub fn home(&self) -> u64 {
        match self.ptr {
            0 => std::ptr::from_ref(self) as u64,
            at => at,
        }
    }

    /// # Safety
    /// `T` is the type the vector was filled with; the slice is valid until the next change.
    pub unsafe fn slice<'a, T: Copy + Shared>(&self) -> &'a mut [T] {
        if self.len == 0 {
            return &mut [];
        }
        // SAFETY: `len` elements written in `insert`.
        unsafe { std::slice::from_raw_parts_mut(self.ptr as *mut T, self.len()) }
    }

    pub fn insert<T: Copy + Shared>(&mut self, i: usize, v: T) -> Option<()> {
        const { assert!(align_of::<T>() <= 16) };
        if self.full() {
            self.grow::<T>()?;
        }
        let p = self.ptr as *mut T;
        // SAFETY: there is capacity for one more; `i <= len`.
        unsafe {
            std::ptr::copy(p.add(i), p.add(i + 1), self.len() - i);
            p.add(i).write(v);
        }
        self.len += 1;
        Some(())
    }

    pub fn push<T: Copy + Shared>(&mut self, v: T) -> Option<()> {
        self.insert(self.len(), v)
    }

    /// Whether the next element needs a bigger block.
    pub fn full(&self) -> bool {
        self.len == self.cap
    }

    /// [`Self::push`] for a list of processes (`pid` tells which one an element is of; 0 = none
    /// yet). A process that is killed does not take itself out, so before the list grows whoever
    /// adds to it drops the ones that ended: it stays within twice the most that lived at once.
    pub fn push_of<T: Copy + Shared>(&mut self, v: T, pid: impl Fn(&T) -> u32) -> Option<()> {
        self.room_of(pid)?;
        self.push(v)
    }

    /// The first half of [`Self::push_of`]: the next push fits.
    pub fn room_of<T: Copy + Shared>(&mut self, pid: impl Fn(&T) -> u32) -> Option<()> {
        if self.full() {
            let me = std::process::id();
            self.retain(|x: &T| matches!(pid(x), p if p == 0 || p == me || !crate::tree::gone(p)));
            // With most of it still alive, growing is cheaper than asking again next time.
            if self.len * 2 > self.cap || self.cap == 0 {
                self.grow::<T>()?;
            }
        }
        Some(())
    }

    /// Makes the next `more` pushes fit.
    pub fn room<T: Shared>(&mut self, more: usize) -> Option<()> {
        let need = u64::from(self.len) + more as u64;
        if need > u64::from(self.cap) {
            self.grow_to::<T>(need.max(u64::from(self.cap) * 2).max(Self::first::<T>()))?;
        }
        Some(())
    }

    /// Keeps the elements `keep` picks, in order.
    pub fn retain<T: Copy + Shared>(&mut self, mut keep: impl FnMut(&T) -> bool) {
        // SAFETY: the vector is of `T`, as the caller fills it.
        let all = unsafe { self.slice::<T>() };
        let mut kept = 0;
        for i in 0..all.len() {
            if keep(&all[i]) {
                if kept != i {
                    all[kept] = all[i];
                }
                kept += 1;
            }
        }
        self.len = kept as u32;
    }

    fn grow<T: Shared>(&mut self) -> Option<()> {
        self.grow_to::<T>((u64::from(self.cap) * 2).max(Self::first::<T>()))
    }

    /// The first capacity: what fits the smallest block. Most files have one segment, which one
    /// process holds, and there are tens of thousands of them.
    const fn first<T>() -> u64 {
        match (1 << SMALLER) / size_of::<T>() as u64 {
            0 => 1,
            n => n,
        }
    }

    fn grow_to<T: Shared>(&mut self, cap: u64) -> Option<()> {
        let new = allocate_row::<T>(self.home(), cap as usize)?;
        // SAFETY: distinct blocks with at least `len` elements.
        unsafe {
            std::ptr::copy_nonoverlapping(self.ptr as *const T, new as *mut T, self.len());
        }
        // The block goes back only once nothing points to it, for whoever is killed in between.
        let (old, had) = (self.ptr, self.cap);
        (self.ptr, self.cap) = (new, cap as u32);
        release_row::<T>(old, had as usize);
        Some(())
    }

    pub fn remove<T: Copy + Shared>(&mut self, i: usize) {
        let p = self.ptr as *mut T;
        // SAFETY: `i < len`.
        unsafe { std::ptr::copy(p.add(i + 1), p.add(i), self.len() - i - 1) };
        self.len -= 1;
    }

    /// Takes the elements of `range` out.
    pub fn cut<T: Copy + Shared>(&mut self, range: std::ops::Range<usize>) {
        // SAFETY: the vector is of `T`, as the caller fills it.
        unsafe { self.slice::<T>() }.copy_within(range.end.., range.start);
        self.len -= range.len() as u32;
    }

    /// Puts `more` at position `i`, all together.
    pub fn splice<T: Copy + Shared>(&mut self, i: usize, more: &[T]) -> Option<()> {
        self.room::<T>(more.len())?;
        // SAFETY: there is capacity for `more`; `i <= len`.
        unsafe {
            let p = (self.ptr as *mut T).add(i);
            std::ptr::copy(p, p.add(more.len()), self.len() - i);
            std::ptr::copy_nonoverlapping(more.as_ptr(), p, more.len());
        }
        self.len += more.len() as u32;
        Some(())
    }

    /// Puts the last element in the place of element `i`.
    pub fn swap_remove<T: Copy + Shared>(&mut self, i: usize) {
        // SAFETY: the vector is of `T`, as the caller fills it.
        let all = unsafe { self.slice::<T>() };
        all[i] = all[all.len() - 1];
        self.len -= 1;
    }

    pub fn release<T: Shared>(&mut self) {
        let old = std::mem::replace(self, Vector::EMPTY);
        release_row::<T>(old.ptr, old.cap as usize);
    }
}
