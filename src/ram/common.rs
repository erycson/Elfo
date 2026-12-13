//! The memory the process tree shares for the temp FS: a reserved section, inherited by
//! fork at the same address (pointers are valid in all), with its own allocator and a single lock.

use crate::section;
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::Memory::PAGE_READWRITE;
use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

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
    /// The open FIFOs: (key, ring).
    fifos: u64,
    /// The inotify watches (0 = no instance yet).
    watches: u64,
    /// The registry of SysV IPC and POSIX queues (0 = none yet).
    sysv: u64,
    /// The pseudo-terminals (0 = none yet).
    ptys: u64,
    /// The table of virtual permissions of disk files (0 = none yet).
    perm: u64,
}

struct Heap {
    base: u64,
    mutex: HANDLE,
}

// SAFETY: the address and the handle are valid for the whole process; access is with the lock held.
unsafe impl Send for Heap {}
unsafe impl Sync for Heap {}

fn heap() -> &'static Heap {
    static HEAP: OnceLock<Heap> = OnceLock::new();
    HEAP.get_or_init(|| {
        let section = section::create_reserve(SIZE).expect("temp FS common memory");
        let base = section::map(&section, 0, SIZE, PAGE_READWRITE, None)
            .expect("view of the common memory")
            .base;
        section::commit(base, GRAIN).expect("commit of the common memory");
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 1,
        };
        // SAFETY: anonymous inheritable mutex.
        let mutex = unsafe { CreateMutexW(&sa, 0, std::ptr::null()) };
        assert!(!mutex.is_null(), "common memory mutex");
        // SAFETY: the first page was just committed and is zeroed.
        unsafe {
            let c = base as *mut Head;
            (*c).top = (size_of::<Head>() as u64).next_multiple_of(16);
            (*c).with = GRAIN;
        }
        // The view keeps the section alive after the handle closes.
        Heap { base, mutex }
    })
}

/// The tree lock (reentrant on the same thread). Everything in the common memory is read and
/// written with it.
pub struct Lock(());

impl Drop for Lock {
    fn drop(&mut self) {
        // SAFETY: taken in `lock`.
        unsafe { ReleaseMutex(heap().mutex) };
    }
}

pub fn lock() -> Lock {
    // SAFETY: process mutex. Abandoned (the owner died) also becomes ours.
    unsafe { WaitForSingleObject(heap().mutex, u32::MAX) };
    Lock(())
}

fn head() -> *mut Head {
    heap().base as *mut Head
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

/// Where the open FIFOs are (0 = not created yet). With the lock held.
pub fn fifos_root() -> *mut u64 {
    // SAFETY: header field.
    unsafe { &raw mut (*head()).fifos }
}

/// Where the inotify watches are. With the lock held, or just to check whether they exist yet.
pub fn watches_root() -> *mut u64 {
    // SAFETY: header field.
    unsafe { &raw mut (*head()).watches }
}

/// Where the SysV IPC registry is. With the lock held.
pub fn sysv_root() -> *mut u64 {
    // SAFETY: header field.
    unsafe { &raw mut (*head()).sysv }
}

/// Where the pseudo-terminals are. With the lock held.
pub fn ptys_root() -> *mut u64 {
    // SAFETY: header field.
    unsafe { &raw mut (*head()).ptys }
}

/// Where the virtual permissions table is. With the lock held, or just to check whether it exists.
pub fn permissions_root() -> *mut u64 {
    // SAFETY: header field.
    unsafe { &raw mut (*head()).perm }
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
