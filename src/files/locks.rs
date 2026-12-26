//! Linux file locks: `fcntl` (record, POSIX and OFD) and `flock`. Windows lacks
//! these semantics (its byte-range lock is mandatory and per process), so the table belongs to the
//! loader: a named memory section, shared by all Elfo processes.
//!
//! Owners, as on Linux: a POSIX lock belongs to the process and is dropped when it closes any descriptor of the
//! file; OFD and `flock` locks belong to the open description (duplicates and fork children share it) and
//! are dropped with the last descriptor. A dead process holds nothing: cleanup is done by whoever
//! finds the record.

use crate::ram::common::{self, Vector};
use crate::section::{self, Section};
use crate::shape::{Name, fixed, shared};
use crate::sys::errno::{EAGAIN, EDEADLK, ENOLCK};
use std::collections::BTreeSet;
use std::fs::File;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, OnceLock};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, FILETIME, GetLastError, HANDLE, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetProcessTimes, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, ReleaseMutex, SetEvent,
    WaitForMultipleObjects, WaitForSingleObject,
};

/// End of a lock that extends to infinity (`l_len` 0).
pub const END: u64 = u64::MAX;
const RECORDS: usize = 4096;
const WAITS: usize = 256;
/// Processes that may share one locked description.
const OWNERS: usize = 24;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Key {
    pub vol: u64,
    pub ino: u64,
}

impl Key {
    /// Temp FS file: the inode is already unique across processes.
    pub fn ram(ino: u64) -> Key {
        Key { vol: u64::MAX, ino }
    }

    /// The bell of whoever waits for a lock on this file, in any container.
    pub fn bell(self) -> u32 {
        crate::bell::shared(self.vol ^ self.ino)
    }

    /// Object with no file behind it (directory, device): the guest path.
    fn name(name: &str) -> Key {
        // FNV-1a: stable across processes.
        let ino = name.bytes().fold(0xCBF2_9CE4_8422_2325u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100_0000_01B3)
        });
        Key {
            vol: u64::MAX - 1,
            ino,
        }
    }

    fn from_disk(h: HANDLE) -> Option<Key> {
        // SAFETY: structure of only integers, filled in by the call.
        let mut i: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: live file handle (belonging to whoever holds the mark).
        if unsafe { GetFileInformationByHandle(h, &mut i) } == 0 {
            return None;
        }
        Some(Key {
            vol: u64::from(i.dwVolumeSerialNumber),
            ino: (u64::from(i.nFileIndexHigh) << 32) | u64::from(i.nFileIndexLow),
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Class {
    Posix = 1,
    Ofd = 2,
    Flock = 3,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Registry {
    /// 0 = free; otherwise `Class`.
    class: u32,
    write: u32,
    vol: u64,
    ino: u64,
    start: u64,
    /// Last byte (inclusive).
    end: u64,
    /// POSIX: the process (`who`); OFD and flock: the description.
    owner: u64,
    /// Processes holding the record (0 = vacant).
    owners: [u64; OWNERS],
}
shared!(Registry {
    class,
    write,
    vol,
    ino,
    start,
    end,
    owner,
    owners
});

#[repr(C)]
#[derive(Clone, Copy)]
struct Wait {
    who: u64,
    por: u64,
}
shared!(Wait { who, por });

#[repr(C)]
struct Table {
    descriptions: u64,
    records: [Registry; RECORDS],
    waits: [Wait; WAITS],
}
shared!(Table {
    descriptions,
    records,
    waits
});
// Every version since 0.2.3 has this format, and sees the locks of the others.
fixed!(Table = 0xf975_82e1_b93c_9864);

struct Common {
    table: *mut Table,
    mutex: HANDLE,
    _section: Section,
}

// SAFETY: the pointer is only used with the system mutex held.
unsafe impl Send for Common {}
unsafe impl Sync for Common {}

fn common() -> Option<&'static Common> {
    static COMMON: OnceLock<Option<Common>> = OnceLock::new();
    COMMON
        .get_or_init(|| {
            let (section, mutex) = section::with_name(&Name::<Table>::fixed("locks-1"))?;
            let v = section::map(
                &section,
                0,
                size_of::<Table>() as u64,
                windows_sys::Win32::System::Memory::PAGE_READWRITE,
                None,
            )
            .ok()?;
            Some(Common {
                table: v.base as *mut Table,
                mutex,
                _section: section,
            })
        })
        .as_ref()
}

/// Runs `f` with the table locked across processes.
fn with<R>(f: impl FnOnce(&mut Table) -> R) -> Option<R> {
    // This process's own locks queue up first (the NT mutex is reentrant per thread).
    static LOCAL: Mutex<()> = Mutex::new(());
    let c = common()?;
    let _l = LOCAL.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: mutex valid for the rest of the process. Abandoned (dead owner) is ours too.
    unsafe { WaitForSingleObject(c.mutex, u32::MAX) };
    // SAFETY: the section has the size of `Table`, zeroed is valid, and the mutex gives exclusive access.
    let r = f(unsafe { &mut *c.table });
    // SAFETY: taken above.
    unsafe { ReleaseMutex(c.mutex) };
    Some(r)
}

fn creation(h: HANDLE) -> u32 {
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut c, mut s, mut k, mut u) = (zero, zero, zero, zero);
    // SAFETY: process handle and four output FILETIMEs.
    unsafe { GetProcessTimes(h, &mut c, &mut s, &mut k, &mut u) };
    c.dwLowDateTime
}

/// Identity of a process: the pid in the low part and the creation instant, against a reused pid.
fn who_of(h: HANDLE, pid: u32) -> u64 {
    (u64::from(creation(h)) << 32) | u64::from(pid)
}

fn self_pid() -> u64 {
    static EU: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let v = EU.load(SeqCst);
    // In the fork child the copied value is the parent's.
    if v as u32 == pid {
        return v;
    }
    // SAFETY: pseudo-handle of the process itself.
    let v = who_of(unsafe { GetCurrentProcess() }, pid);
    EU.store(v, SeqCst);
    v
}

fn alive(who: u64) -> bool {
    if who == self_pid() {
        return true;
    }
    // SAFETY: handle closed below.
    let h = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            who as u32,
        )
    };
    if h.is_null() {
        // SAFETY: reads the error of the call above.
        return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
    }
    // SAFETY: freshly opened handle.
    let r =
        creation(h) == (who >> 32) as u32 && unsafe { WaitForSingleObject(h, 0) } == WAIT_TIMEOUT;
    // SAFETY: same.
    unsafe { CloseHandle(h) };
    r
}

impl Registry {
    fn free_slot(&self) -> bool {
        self.class == 0
    }

    fn matches_file(&self, c: Key) -> bool {
        !self.free_slot() && self.vol == c.vol && self.ino == c.ino
    }

    fn flock(&self) -> bool {
        self.class == Class::Flock as u32
    }

    /// Drops dead owners; with none left, the record becomes free.
    fn scan(&mut self) -> bool {
        for d in &mut self.owners {
            if *d != 0 && !alive(*d) {
                *d = 0;
            }
        }
        if self.owners.iter().all(|&d| d == 0) {
            self.class = 0;
        }
        !self.free_slot()
    }

    fn release(&mut self, who: u64) {
        for d in &mut self.owners {
            if *d == who {
                *d = 0;
            }
        }
        if self.owners.iter().all(|&d| d == 0) {
            self.class = 0;
        }
    }
}

/// A lock or unlock request over a range.
#[derive(Clone, Copy)]
pub struct Request {
    pub class: Class,
    pub key: Key,
    pub start: u64,
    pub end: u64,
    /// `None` unlocks.
    pub write: Option<bool>,
}

/// The lock that blocks a request (for `F_GETLK`).
#[derive(Clone, Copy)]
pub struct Conflict {
    pub write: bool,
    pub start: u64,
    pub end: u64,
    /// pid of the owner; `None` for OFD (Linux returns -1).
    pub pid: Option<u32>,
    owner: u64,
}

/// The blocking lock that starts first: `F_GETLK` must not depend on which slot of the table
/// each record took.
fn conflict(t: &mut Table, p: &Request, owner: u64) -> Option<Conflict> {
    let write = p.write?;
    let flock = p.class == Class::Flock;
    let mut first: Option<Conflict> = None;
    for r in &mut t.records {
        if !r.matches_file(p.key)
            || r.flock() != flock
            || r.owner == owner
            || r.start > p.end
            || r.end < p.start
            || (!write && r.write == 0)
            || first.as_ref().is_some_and(|c| c.start <= r.start)
            || !r.scan()
        {
            continue;
        }
        first = Some(Conflict {
            write: r.write != 0,
            start: r.start,
            end: r.end,
            pid: (r.class == Class::Posix as u32).then_some(r.owner as u32),
            owner: r.owner,
        });
    }
    first
}

/// Replaces what `owner` has in the range with the request, merging and splitting as Linux does.
fn apply_in(t: &mut Table, p: &Request, owner: u64, who: u64) -> Result<(), i64> {
    let flock = p.class == Class::Flock;
    let (mut start, mut end) = (p.start, p.end);
    // Splitting a range in the middle and writing the new one need up to two slots: checked before touching anything.
    let mut slots = t.records.iter().filter(|r| r.free_slot()).take(2).count();
    if slots < 2 {
        for r in &mut t.records {
            if !r.free_slot() && !r.scan() {
                slots += 1;
            }
        }
        if slots < 2 {
            return Err(-ENOLCK);
        }
    }
    let mut owners = [0u64; OWNERS];
    owners[0] = who;
    let mut rest = None;
    for r in &mut t.records {
        if !r.matches_file(p.key) || r.flock() != flock || r.owner != owner {
            continue;
        }
        let same = p.write == Some(r.write != 0);
        // A neighbor of the same kind merges.
        let touch = r.start <= p.end.saturating_add(u64::from(same))
            && r.end.saturating_add(u64::from(same)) >= p.start;
        if !touch {
            continue;
        }
        if r.owners.iter().any(|&d| d != 0 && d != who) {
            owners = r.owners;
            if !owners.contains(&who)
                && let Some(v) = owners.iter_mut().find(|d| **d == 0)
            {
                *v = who;
            }
        }
        if same {
            start = start.min(r.start);
            end = end.max(r.end);
            r.class = 0;
        } else if r.start < p.start && r.end > p.end {
            rest = Some(Registry {
                start: p.end + 1,
                ..*r
            });
            r.end = p.start - 1;
        } else if r.start < p.start {
            r.end = p.start - 1;
        } else if r.end > p.end {
            r.start = p.end + 1;
        } else {
            r.class = 0;
        }
    }
    let new = p.write.map(|e| Registry {
        class: p.class as u32,
        write: u32::from(e),
        vol: p.key.vol,
        ino: p.key.ino,
        start,
        end,
        owner,
        owners,
    });
    for n in [rest, new].into_iter().flatten() {
        let v = t
            .records
            .iter_mut()
            .find(|r| r.free_slot())
            .ok_or(-ENOLCK)?;
        *v = n;
    }
    Ok(())
}

/// Does whoever waits for `who` close a cycle? (POSIX locks only, as on Linux)
fn cycle(t: &Table, self_pid: u64, mut por: u64) -> bool {
    for _ in 0..WAITS {
        if por == self_pid {
            return true;
        }
        match t.waits.iter().find(|e| e.who == por) {
            Some(e) => por = e.por,
            None => break,
        }
    }
    false
}

fn wait_let(t: &mut Table, who: u64) {
    for e in &mut t.waits {
        if e.who == who {
            *e = Wait { who: 0, por: 0 };
        }
    }
}

/// The mark of an open file description.
struct Description {
    /// Identification across processes, given on first use.
    id: AtomicU64,
    key: OnceLock<Key>,
    /// The server's file it was locked on, for a file of an NFS volume; 0 = none.
    remote: AtomicU64,
    /// The processes that hold the description, once it is in more than one: a [`Vector`] in
    /// the bus, with one entry for each process (0 = a descriptor, or a child, on its way). 0 = only here.
    holders: AtomicU64,
    /// Opened with O_PATH, which names the file without giving access to it: the flags that open
    /// kept, or 0.
    path: AtomicU64,
    /// The credentials of the open, as `cred::stamp` gives them.
    cred: AtomicU64,
}

fn holders<'a>(at: u64) -> &'a mut Vector {
    // SAFETY: a block of the bus that lives while it has entries; with the bus lock held.
    unsafe { &mut *(at as *mut Vector) }
}

/// The process (`pid`, or 0 to give up) that a description on its way reached.
pub fn handed(at: u64, pid: u32) {
    let _b = common::bus_lock();
    let v = holders(at);
    // SAFETY: the vector is of u32.
    match unsafe { v.slice::<u32>() }.iter().position(|&p| p == 0) {
        Some(i) if pid == 0 => v.remove::<u32>(i),
        // SAFETY: as above.
        Some(i) => unsafe { v.slice::<u32>()[i] = pid },
        None if pid != 0 => common::sure(|| v.push_of(pid, |&p| p)),
        None => {}
    }
}

/// Takes this process out of the holders at `at`. Whether nobody else is left.
fn leave(at: u64) -> bool {
    let _b = common::bus_lock();
    let v = holders(at);
    let me = std::process::id();
    let mut mine = false;
    let mut i = v.len();
    while i > 0 {
        i -= 1;
        // SAFETY: the vector is of u32; `i` within it.
        let p = unsafe { v.slice::<u32>() }[i];
        if p == me && !mine {
            mine = true;
            v.remove::<u32>(i);
        } else if p != 0 && p != me && crate::tree::gone(p) {
            v.remove::<u32>(i);
        }
    }
    let last = v.len() == 0;
    if last {
        v.release::<u32>();
        common::release_of::<Vector>(at);
    }
    last
}

/// Who this process is in the POSIX locks: if it never locked, closing a descriptor costs nothing.
static HAS_POSIX: AtomicBool = AtomicBool::new(false);
static MY: Mutex<BTreeSet<Key>> = Mutex::new(BTreeSet::new());

/// A descriptor of a description. Goes along in the `Fd`, declared before the file so it is released
/// while the handle is still valid.
pub struct Mark {
    desc: Arc<Description>,
    /// Disk file handle (0: the key is already known).
    h: usize,
}

impl Mark {
    fn new(key: Option<Key>, h: usize) -> Mark {
        let c = OnceLock::new();
        if let Some(key) = key {
            let _ = c.set(key);
        }
        Mark {
            desc: Arc::new(Description {
                id: AtomicU64::new(0),
                key: c,
                remote: AtomicU64::new(0),
                holders: AtomicU64::new(0),
                path: AtomicU64::new(0),
                cred: AtomicU64::new(crate::cred::stamp()),
            }),
            h,
        }
    }

    pub fn disk(f: &File) -> Mark {
        Mark::new(None, f.as_raw_handle() as usize)
    }

    pub fn ram(ino: u64) -> Mark {
        Mark::new(Some(Key::ram(ino)), 0)
    }

    pub fn name(name: &str) -> Mark {
        Mark::new(Some(Key::name(name)), 0)
    }

    /// Mark of a duplicate; `f` is the new handle, if it is a disk file.
    pub fn duplicate(&self, f: Option<&File>) -> Mark {
        Mark {
            desc: Arc::clone(&self.desc),
            h: f.map_or(0, |f| f.as_raw_handle() as usize),
        }
    }

    /// Marks the description as opened with O_PATH, giving what F_GETFL answers (0: it was not).
    pub fn set_path(&self, flags: u64) {
        self.desc.path.store(flags, SeqCst);
    }

    /// What F_GETFL answers for a description opened with O_PATH; 0 for the others.
    pub fn path_flags(&self) -> u64 {
        self.desc.path.load(SeqCst)
    }

    /// Whether the description was opened with O_PATH.
    pub fn path(&self) -> bool {
        self.path_flags() != 0
    }

    /// The credentials the description was opened with.
    pub fn cred(&self) -> u64 {
        self.desc.cred.load(SeqCst)
    }

    /// For a description received from the process that opened it.
    pub fn set_cred(&self, cred: u64) {
        self.desc.cred.store(cred, SeqCst);
    }

    /// Tells descriptions apart within this process.
    pub fn local_id(&self) -> usize {
        Arc::as_ptr(&self.desc) as usize
    }

    /// The description is about to be held by another process: its place in the holders is
    /// taken until [`handed`] says which.
    pub fn hand(&self) -> u64 {
        let _b = common::bus_lock();
        let mut at = self.desc.holders.load(SeqCst);
        if at == 0 {
            at = common::sure(|| common::allocate_of::<Vector>(common::bus_base()));
            common::sure(|| holders(at).push(std::process::id()));
            self.desc.holders.store(at, SeqCst);
        }
        common::sure(|| holders(at).push_of(0u32, |&p| p));
        at
    }

    /// The mark of a description that came from another process, holders included.
    pub fn arrived(&self, at: u64) {
        self.desc.holders.store(at, SeqCst);
        handed(at, std::process::id());
    }

    /// The descriptors of this process that have the description, `here` of them, are closing:
    /// whether that was the last of it anywhere, which is when Linux closes the file.
    pub fn closing(&self, here: usize) -> bool {
        if Arc::strong_count(&self.desc) > here {
            return false;
        }
        let at = self.desc.holders.swap(0, SeqCst);
        at == 0 || leave(at)
    }

    pub fn key(&self) -> Option<Key> {
        if let Some(c) = self.desc.key.get() {
            return Some(*c);
        }
        let c = Key::from_disk(self.h as HANDLE)?;
        Some(*self.desc.key.get_or_init(|| c))
    }

    /// The description of an incoming descriptor remains the sender's.
    pub fn define_id(&self, id: u64) {
        self.desc.id.store(id, SeqCst);
    }

    pub fn id(&self) -> u64 {
        let v = self.desc.id.load(SeqCst);
        if v != 0 {
            return v;
        }
        let new = with(|t| {
            t.descriptions += 1;
            t.descriptions
        })
        .unwrap_or(1);
        match self.desc.id.compare_exchange(0, new, SeqCst, SeqCst) {
            Ok(_) => new,
            Err(v) => v,
        }
    }

    fn owner(&self, class: Class) -> u64 {
        match class {
            Class::Posix => self_pid(),
            Class::Ofd | Class::Flock => self.id(),
        }
    }

    /// The name the server of the file `file` knows this lock's owner by. Closing what holds the
    /// lock gives it back there too.
    pub fn remote_owner(&self, class: Class, file: u64) -> u64 {
        self.desc.remote.store(file, SeqCst);
        match class {
            Class::Posix => posix_owner(),
            Class::Ofd | Class::Flock => 2 << 62 | self.id(),
        }
    }

    /// One attempt, without blocking. `wait` records that this process will keep trying (EDEADLK).
    pub fn attempt(&self, p: Request, wait: bool) -> Result<(), i64> {
        let owner = self.owner(p.class);
        let who = self_pid();
        if p.class == Class::Posix {
            HAS_POSIX.store(true, SeqCst);
            MY.lock().unwrap_or_else(|e| e.into_inner()).insert(p.key);
        }
        let r = with(|t| {
            // The `flock` conversion releases the old lock before trying.
            if p.class == Class::Flock {
                let release = Request { write: None, ..p };
                apply_in(t, &release, owner, who)?;
            }
            wait_let(t, who);
            if let Some(c) = conflict(t, &p, owner) {
                if wait && p.class == Class::Posix && c.pid.is_some() {
                    if cycle(t, who, c.owner) {
                        return Err(-EDEADLK);
                    }
                    if let Some(v) = t.waits.iter_mut().find(|e| e.who == 0) {
                        *v = Wait { who, por: c.owner };
                    }
                }
                return Err(-EAGAIN);
            }
            apply_in(t, &p, owner, who)
        })
        .unwrap_or(Err(-ENOLCK));
        // Released or shared now: whoever waits may have it. (A write lock lets nobody in.)
        if r.is_ok() && p.write != Some(true) {
            crate::bell::sound(p.key.bell());
        }
        r
    }

    /// Gave up waiting (signal).
    pub fn give_up(&self) {
        with(|t| wait_let(t, self_pid()));
    }

    /// `F_GETLK`: the first lock that would block the request.
    pub fn query(&self, p: Request) -> Option<Conflict> {
        let owner = self.owner(p.class);
        with(|t| conflict(t, &p, owner)).flatten()
    }
}

fn posix_owner() -> u64 {
    1 << 62 | u64::from(std::process::id())
}

impl Drop for Mark {
    fn drop(&mut self) {
        let file = self.desc.remote.load(SeqCst);
        if file != 0 {
            crate::nfs::client::release_locks(|f, o| f == file && o == posix_owner());
        }
        // POSIX: closing any descriptor of the file releases the process's locks. Linux leaves
        // them alone when the descriptor is an O_PATH one.
        if HAS_POSIX.load(SeqCst)
            && !self.path()
            && let Some(key) = self.key()
            && MY.lock().unwrap_or_else(|e| e.into_inner()).remove(&key)
        {
            let who = self_pid();
            with(|t| {
                for r in &mut t.records {
                    if r.matches_file(key) && r.class == Class::Posix as u32 && r.owner == who {
                        r.class = 0;
                    }
                }
            });
            crate::bell::sound(key.bell());
        }
    }
}

impl Drop for Description {
    fn drop(&mut self) {
        let at = *self.holders.get_mut();
        if at != 0 {
            leave(at);
        }
        let id = *self.id.get_mut();
        if id == 0 {
            return;
        }
        let who = self_pid();
        if *self.remote.get_mut() != 0 {
            crate::nfs::client::release_locks(|_, o| o == 2 << 62 | id);
        }
        let mut released = None;
        with(|t| {
            for r in &mut t.records {
                if !r.free_slot() && r.class != Class::Posix as u32 && r.owner == id {
                    // All of them are of the file of the description.
                    released = Some(Key {
                        vol: r.vol,
                        ino: r.ino,
                    });
                    r.release(who);
                }
            }
        });
        if let Some(key) = released {
            crate::bell::sound(key.bell());
        }
    }
}

/// Has the description ever been locked?
pub fn marked(m: &Mark) -> bool {
    m.desc.id.load(SeqCst) != 0
}

/// Fork, in the child: starts holding the locks of the descriptions it inherited (`marks`).
pub fn inherit<'a>(marks: impl Iterator<Item = &'a Mark>) {
    let child = self_pid();
    let ids: BTreeSet<u64> = marks
        .map(|m| m.desc.id.load(SeqCst))
        .filter(|&i| i != 0)
        .collect();
    if ids.is_empty() {
        return;
    }
    with(|t| {
        for r in &mut t.records {
            if !r.free_slot()
                && r.class != Class::Posix as u32
                && ids.contains(&r.owner)
                && !r.owners.contains(&child)
                && let Some(v) = r.owners.iter_mut().find(|d| **d == 0)
            {
                *v = child;
            }
        }
    });
}

/// Inheritable event that the fork child signals after taking over the inherited locks. Without it the
/// parent could close the descriptor first and the lock would drop.
pub struct Warning(HANDLE);

impl Warning {
    pub fn new() -> Option<Warning> {
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 1,
        };
        // SAFETY: anonymous event, unsignaled.
        let h = unsafe { CreateEventW(&sa, 1, 0, std::ptr::null()) };
        (!h.is_null()).then_some(Warning(h))
    }

    pub fn warn(self) {
        // SAFETY: live handle.
        unsafe { SetEvent(self.0) };
    }

    /// In the parent: until the child signals or dies.
    pub fn wait(self, child: HANDLE) {
        let h = [self.0, child];
        // SAFETY: two live handles.
        unsafe { WaitForMultipleObjects(2, h.as_ptr(), 0, u32::MAX) };
    }
}

impl Drop for Warning {
    fn drop(&mut self) {
        // SAFETY: handle created in `new`, closed once per process.
        unsafe { CloseHandle(self.0) };
    }
}

/// Fork, in the child: the parent's POSIX locks are not inherited.
pub fn in_child() {
    HAS_POSIX.store(false, SeqCst);
    MY.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(m: &Mark, class: Class, start: u64, end: u64, write: Option<bool>) -> Request {
        Request {
            class,
            key: m.key().unwrap(),
            start,
            end,
            write,
        }
    }

    #[test]
    fn ofd_splits_merges_and_conflicts_between_descriptions() {
        let name = format!("/test-{}", std::process::id());
        let (a, b) = (Mark::name(&name), Mark::name(&name));
        let ofd = |m: &Mark, i, f, e| m.attempt(request(m, Class::Ofd, i, f, e), false);
        assert_eq!(ofd(&a, 0, 99, Some(true)), Ok(()));
        assert_eq!(ofd(&b, 50, 60, Some(false)), Err(-EAGAIN));
        // Unlocking the middle splits the range.
        assert_eq!(ofd(&a, 40, 59, None), Ok(()));
        assert_eq!(ofd(&b, 40, 59, Some(true)), Ok(()));
        assert_eq!(ofd(&b, 39, 39, Some(false)), Err(-EAGAIN));
        let c = b
            .query(request(&b, Class::Ofd, 0, END, Some(true)))
            .unwrap();
        assert_eq!((c.start, c.end, c.write, c.pid), (0, 39, true, None));
        // Downgrading to read lets another read in.
        assert_eq!(ofd(&a, 0, 39, Some(false)), Ok(()));
        assert_eq!(ofd(&b, 0, 10, Some(false)), Ok(()));
        drop(a);
        assert_eq!(ofd(&b, 0, END, Some(true)), Ok(()));
    }

    #[test]
    fn flock_and_fcntl_do_not_see_each_other_and_the_duplicate_holds_the_lock() {
        let name = format!("/test-flock-{}", std::process::id());
        let (a, b) = (Mark::name(&name), Mark::name(&name));
        let f = |m: &Mark, class, e| m.attempt(request(m, class, 0, END, e), false);
        assert_eq!(f(&a, Class::Flock, Some(true)), Ok(()));
        assert_eq!(f(&b, Class::Ofd, Some(true)), Ok(()));
        assert_eq!(f(&b, Class::Flock, Some(false)), Err(-EAGAIN));
        let dup = a.duplicate(None);
        drop(a);
        assert_eq!(f(&b, Class::Flock, Some(false)), Err(-EAGAIN));
        drop(dup);
        assert_eq!(f(&b, Class::Flock, Some(false)), Ok(()));
    }
}
