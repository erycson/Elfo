//! The memory the process tree shares for the temp FS: a reserved section, inherited by
//! fork at the same address (pointers are valid in all), with its own allocator and a single lock.

use crate::section;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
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
    /// Descriptors in transit via `SCM_RIGHTS`.
    passage: u64,
    /// The registry of SysV IPC and POSIX queues (0 = none yet).
    sysv: u64,
    /// Root processes of the containers of a shared IPC namespace.
    members: Vector,
    /// The /dev/shm of the namespace's first container (0 = not set) and its size.
    shm: u64,
    shm_size: u64,
    /// Bytes ever added to the files of the temp FS (never goes down): see `growth`.
    grown: u64,
    /// The lock: [`me`] of the owner, with [`CONTENDED`] when others may be waiting; 0 is free.
    owner: u64,
    /// Times the owner has taken it again.
    again: u64,
}

const CONTENDED: u64 = 1 << 63;
/// Tries before sleeping: the lock is held for well under a microsecond at a time.
const SPINS: u32 = 100;

/// What stays each container's own even when the IPC namespace (and so this memory) is shared.
#[repr(C)]
struct Private {
    fifos: u64,
    watches: u64,
    ptys: u64,
    perm: u64,
    uts: u64,
    scans: u64,
    sound: u64,
}

/// Where a shared namespace is mapped: the pointers inside are the same in every container.
const SHARED_AT: u64 = 0x2100_0000_0000;

fn namespace() -> Option<&'static str> {
    static NAME: OnceLock<Option<String>> = OnceLock::new();
    NAME.get_or_init(|| std::env::var(crate::ipcns::VAR_IPCNS).ok())
        .as_deref()
}

struct Heap {
    base: u64,
    /// Wakes one of those waiting for the lock.
    free: HANDLE,
}

// SAFETY: the address and the handle are valid for the whole process; access is with the lock held.
unsafe impl Send for Heap {}
unsafe impl Sync for Heap {}

fn heap() -> &'static Heap {
    static HEAP: OnceLock<Heap> = OnceLock::new();
    HEAP.get_or_init(|| {
        let name = |kind: &str| {
            namespace().map(|n| {
                format!("Local\\elfo-{kind}-{n}\0")
                    .encode_utf16()
                    .collect::<Vec<u16>>()
            })
        };
        let (section, at) = match name("ipc") {
            Some(n) => (section::create_named(SIZE, &n), Some(SHARED_AT)),
            None => (section::create_reserve(SIZE), None),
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
        let (lock_name, event_name) = (name("lock"), name("free"));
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
        // containers of a namespace from initializing it at once.
        unsafe {
            WaitForSingleObject(mutex, u32::MAX);
            let c = base as *mut Head;
            if (*c).top == 0 {
                (*c).top = (size_of::<Head>() as u64).next_multiple_of(16);
                (*c).with = GRAIN;
            }
            ReleaseMutex(mutex);
        }
        // The view keeps the section alive after the handle closes.
        // A name lasts while a handle is open: a shared namespace keeps it.
        if namespace().is_some() {
            std::mem::forget(section);
        }
        Heap { base, free }
    })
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

fn wait_for_lock(word: &AtomicU64, me: u64) {
    for _ in 0..SPINS {
        std::hint::spin_loop();
        if word.load(Ordering::Relaxed) == 0
            && word
                .compare_exchange(0, me, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
        {
            return;
        }
    }
    loop {
        let now = word.load(Ordering::Relaxed);
        // Taken as contended: whoever else is waiting is woken when this thread releases it.
        if now == 0 {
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
        if unsafe { WaitForSingleObject(heap().free, 10) } == WAIT_TIMEOUT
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
            // What the dead owner had taken again dies with it.
            again().store(0, Ordering::Relaxed);
            return;
        }
    }
}

fn owner<'a>() -> &'a AtomicU64 {
    // SAFETY: an aligned field of the header, only ever accessed atomically.
    unsafe { AtomicU64::from_ptr(&raw mut (*head()).owner) }
}

fn again<'a>() -> &'a AtomicU64 {
    // SAFETY: as above; only the owner of the lock touches it.
    unsafe { AtomicU64::from_ptr(&raw mut (*head()).again) }
}

/// The tree lock (reentrant on the same thread). Everything in the common memory is read and
/// written with it.
pub struct Lock(());

impl Drop for Lock {
    fn drop(&mut self) {
        // A forked child also has its parent's guards, and they are not its own.
        if owner().load(Ordering::Relaxed) & !CONTENDED != me() {
            return;
        }
        let again = again();
        let times = again.load(Ordering::Relaxed);
        if times > 0 {
            again.store(times - 1, Ordering::Relaxed);
        } else if owner().swap(0, Ordering::Release) & CONTENDED != 0 {
            // SAFETY: the event of the lock.
            unsafe { SetEvent(heap().free) };
        }
    }
}

pub fn lock() -> Lock {
    let (word, me) = (owner(), me());
    if let Err(now) = word.compare_exchange(0, me, Ordering::Acquire, Ordering::Relaxed) {
        if now & !CONTENDED == me {
            again().fetch_add(1, Ordering::Relaxed);
        } else {
            wait_for_lock(word, me);
        }
    }
    Lock(())
}

fn head() -> *mut Head {
    heap().base as *mut Head
}

fn grown<'a>() -> &'a AtomicU64 {
    // SAFETY: an aligned field of the header, only ever accessed atomically.
    unsafe { AtomicU64::from_ptr(&raw mut (*head()).grown) }
}

/// Counts bytes added to the files of the temp FS, by any process that shares this memory.
pub fn add_growth(bytes: u64) {
    grown().fetch_add(bytes, Ordering::Relaxed);
}

pub fn growth() -> u64 {
    grown().load(Ordering::Relaxed)
}

fn class(bytes: usize) -> u32 {
    bytes.next_power_of_two().trailing_zeros().max(SMALLER)
}

/// Zeroed block of at least `bytes` (aligned to 16). With the lock held.
pub fn allocate(bytes: usize) -> Option<u64> {
    let k = class(bytes);
    let i = (k - SMALLER) as usize;
    if i >= CLASSES {
        return None;
    }
    let size = 1u64 << k;
    // SAFETY: the lock gives exclusive access; the free blocks are ours.
    unsafe {
        let c = head();
        let free_slot = (*c).free[i];
        if free_slot != 0 {
            (*c).free[i] = (free_slot as *const u64).read();
            (free_slot as *mut u8).write_bytes(0, size as usize);
            return Some(free_slot);
        }
        let begin = (*c).top;
        let end = begin.checked_add(size).filter(|&f| f <= SIZE)?;
        if end > (*c).with {
            let new = end.next_multiple_of(GRAIN);
            section::commit(heap().base + (*c).with, new - (*c).with).ok()?;
            (*c).with = new;
        }
        (*c).top = end;
        Some(heap().base + begin)
    }
}

/// Returns a block of `bytes` (the same request as `allocate`). With the lock held.
pub fn release(addr: u64, bytes: usize) {
    if addr == 0 {
        return;
    }
    let i = (class(bytes) - SMALLER) as usize;
    // SAFETY: block from `allocate`, nobody else using it.
    unsafe {
        let c = head();
        (addr as *mut u64).write((*c).free[i]);
        (*c).free[i] = addr;
    }
}

/// Where the file list is (0 = not created yet). With the lock held.
pub fn nodes_root() -> *mut u64 {
    // SAFETY: header field.
    unsafe { &raw mut (*head()).nodes }
}

/// Where what is in transit is (0 = not created yet). With the lock held.
pub fn passage_root() -> *mut u64 {
    // SAFETY: header field.
    unsafe { &raw mut (*head()).passage }
}

fn private() -> *mut Private {
    static PRIVATE: OnceLock<u64> = OnceLock::new();
    let a = *PRIVATE.get_or_init(|| {
        let _t = lock();
        allocate(size_of::<Private>()).expect("common memory")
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
    let members = unsafe { &mut (*head()).members };
    members.push(std::process::id()).expect("common memory");
    true
}

/// The processes that map this memory: the container's and those of the others of the namespace.
pub fn processes() -> Vec<u32> {
    let mut all = crate::tree::pids();
    if namespace().is_some() {
        let _t = lock();
        // SAFETY: the vector is of u32, with the lock held.
        for &root in unsafe { (*head()).members.slice::<u32>() }.iter() {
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

/// Where the open FIFOs are (0 = not created yet). With the lock held.
pub fn fifos_root() -> *mut u64 {
    // SAFETY: field of the private block.
    unsafe { &raw mut (*private()).fifos }
}

/// Where the hostname and domain are (0 = not created yet). With the lock held.
pub fn uts_root() -> *mut u64 {
    // SAFETY: field of the private block.
    unsafe { &raw mut (*private()).uts }
}

/// Where the inotify watches are. With the lock held, or just to check whether they exist yet.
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

/// Where the virtual permissions table is. With the lock held, or just to check whether it exists.
pub fn permissions_root() -> *mut u64 {
    // SAFETY: field of the private block.
    unsafe { &raw mut (*private()).perm }
}

/// Where the results of disassembly are (0 = none yet). With the lock held.
pub fn scans_root() -> *mut u64 {
    // SAFETY: field of the container's own roots.
    unsafe { &raw mut (*private()).scans }
}

/// Where the state of the sound card is (0 = none yet). With the lock held.
pub fn sound_root() -> *mut u64 {
    // SAFETY: field of the container's own roots.
    unsafe { &raw mut (*private()).sound }
}

/// Vector in the common memory. Zeroed is an empty vector. Only touched with the lock held.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Vector {
    ptr: u64,
    len: u64,
    cap: u64,
}

impl Vector {
    pub const EMPTY: Vector = Vector {
        ptr: 0,
        len: 0,
        cap: 0,
    };

    pub fn len(&self) -> usize {
        self.len as usize
    }

    /// # Safety
    /// `T` is the type the vector was filled with; the slice is valid until the next change.
    pub unsafe fn slice<'a, T: Copy>(&self) -> &'a mut [T] {
        if self.len == 0 {
            return &mut [];
        }
        // SAFETY: `len` elements written in `insert`.
        unsafe { std::slice::from_raw_parts_mut(self.ptr as *mut T, self.len()) }
    }

    pub fn insert<T: Copy>(&mut self, i: usize, v: T) -> Option<()> {
        const { assert!(align_of::<T>() <= 16) };
        if self.len == self.cap {
            let cap = (self.cap * 2).max(4);
            let new = allocate(cap as usize * size_of::<T>())?;
            // SAFETY: distinct blocks with at least `len` elements.
            unsafe {
                std::ptr::copy_nonoverlapping(self.ptr as *const T, new as *mut T, self.len());
            }
            release(self.ptr, self.cap as usize * size_of::<T>());
            (self.ptr, self.cap) = (new, cap);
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

    pub fn push<T: Copy>(&mut self, v: T) -> Option<()> {
        self.insert(self.len(), v)
    }

    pub fn remove<T: Copy>(&mut self, i: usize) {
        let p = self.ptr as *mut T;
        // SAFETY: `i < len`.
        unsafe { std::ptr::copy(p.add(i + 1), p.add(i), self.len() - i - 1) };
        self.len -= 1;
    }

    pub fn release<T>(&mut self) {
        release(self.ptr, self.cap as usize * size_of::<T>());
        *self = Vector::EMPTY;
    }
}
