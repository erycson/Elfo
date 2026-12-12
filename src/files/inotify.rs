//! inotify: whoever changes files in this loader (any process in the tree) reports here, and the notice
//! goes to the queue of each instance watching the path. The watches and queues live in common
//! memory, so they hold across processes. A process only pays for this after the first
//! `inotify_init` in the tree.

use crate::ram::common;
use crate::sys::errno::*;
use crate::tree;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

pub const IN_ACCESS: u32 = 0x1;
pub const IN_MODIFY: u32 = 0x2;
pub const IN_ATTRIB: u32 = 0x4;
pub const IN_CLOSE_WRITE: u32 = 0x8;
pub const IN_CLOSE_NOWRITE: u32 = 0x10;
pub const IN_OPEN: u32 = 0x20;
pub const IN_MOVED_FROM: u32 = 0x40;
pub const IN_MOVED_TO: u32 = 0x80;
pub const IN_CREATE: u32 = 0x100;
pub const IN_DELETE: u32 = 0x200;
pub const IN_DELETE_SELF: u32 = 0x400;
pub const IN_MOVE_SELF: u32 = 0x800;
const IN_Q_OVERFLOW: u32 = 0x4000;
const IN_IGNORED: u32 = 0x8000;
pub const IN_ONLYDIR: u32 = 0x0100_0000;
pub const IN_DONT_FOLLOW: u32 = 0x0200_0000;
const IN_MASK_ADD: u32 = 0x2000_0000;
pub const IN_ISDIR: u32 = 0x4000_0000;
const IN_ONESHOT: u32 = 0x8000_0000;
/// The bits that select events (the rest are options).
const EVENTS: u32 = 0xfff;
/// Events that also apply to the watched object itself.
const OWN: u32 = IN_ACCESS | IN_MODIFY | IN_ATTRIB | IN_CLOSE_WRITE | IN_CLOSE_NOWRITE | IN_OPEN;

const QUEUE: usize = 65536;
const OWNERS: usize = 32;
const PATH: usize = 510;
const HEAD: usize = 16;

#[repr(C)]
struct Queue {
    written: u64,
    read: u64,
    /// Start and size of the last event not yet read (to coalesce repeats).
    last: u64,
    last_len: u64,
    next_wd: i32,
    overflowed: u32,
    /// (pid + 1, how many descriptors); pid 0 holds those in flight via `SCM_RIGHTS`.
    owners: [(u64, u32); OWNERS],
    data: [u8; QUEUE],
}

#[derive(Clone, Copy)]
#[repr(C)]
struct Watch {
    queue: u64,
    wd: i32,
    mask: u32,
    n: u16,
    path: [u8; PATH],
}

impl Watch {
    fn path(&self) -> &[u8] {
        &self.path[..self.n as usize]
    }
}

fn self_pid() -> u32 {
    std::process::id()
}

fn root() -> *mut u64 {
    common::watches_root()
}

/// Is there any instance in the tree? Read without the lock: it only decides whether it is worth looking.
pub fn active() -> bool {
    // SAFETY: header field, read in passing.
    unsafe { root().read_volatile() != 0 }
}

fn watches() -> &'static mut common::Vector {
    let p = root();
    // SAFETY: header field; zero means "not created yet". With the lock held.
    unsafe {
        if *p == 0 {
            *p = common::allocate(size_of::<common::Vector>()).expect("common memory");
        }
        &mut *(*p as *mut common::Vector)
    }
}

fn list() -> &'static mut [Watch] {
    // SAFETY: the vector is of `Watch`. With the lock held.
    unsafe { watches().slice::<Watch>() }
}

fn queue<'a>(f: u64) -> &'a mut Queue {
    // SAFETY: the queue lives as long as some descriptor holds it; with the lock held.
    unsafe { &mut *(f as *mut Queue) }
}

fn alive(key: u64) -> bool {
    let pid = (key - 1) as u32;
    pid == 0 || pid == self_pid() || tree::pids().contains(&pid)
}

fn count(f: &mut Queue, pid: u32, more: bool) {
    let key = u64::from(pid) + 1;
    let i = f
        .owners
        .iter()
        .position(|d| d.0 == key)
        .or_else(|| f.owners.iter().position(|d| d.0 == 0));
    let Some(i) = i else { return };
    let d = &mut f.owners[i];
    d.0 = key;
    d.1 = if more { d.1 + 1 } else { d.1.saturating_sub(1) };
    if d.1 == 0 {
        d.0 = 0;
    }
}

fn has_owners(f: &Queue) -> bool {
    f.owners.iter().any(|d| d.0 != 0 && d.1 > 0 && alive(d.0))
}

/// The instances this process has open, one per descriptor.
static LOCAL: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// In the parent, right after fork and still under the lock: the child inherits the descriptors.
pub fn to_child(child: u32) {
    if !active() {
        return;
    }
    let _t = common::lock();
    let local = LOCAL.lock().expect("local inotify").clone();
    for &f in &local {
        let q = queue(f);
        for d in q.owners.iter_mut().filter(|d| d.0 == u64::from(child) + 1) {
            d.0 = 0;
        }
    }
    for &f in &local {
        count(queue(f), child, true);
    }
}

/// An instance (`inotify_init`) as seen by this process.
pub struct Inotify {
    f: u64,
}

impl Inotify {
    pub fn new() -> Result<Inotify, i64> {
        let _t = common::lock();
        let f = common::allocate(size_of::<Queue>()).ok_or(-ENOMEM)?;
        let q = queue(f);
        q.next_wd = 1;
        count(q, self_pid(), true);
        watches();
        LOCAL.lock().expect("local inotify").push(f);
        Ok(Inotify { f })
    }

    /// For `SCM_RIGHTS`: the descriptor is in flight (pid 0) until someone receives it.
    pub fn in_flight(&self) -> u64 {
        let _t = common::lock();
        count(queue(self.f), 0, true);
        self.f
    }

    pub fn receive(f: u64) -> Inotify {
        let _t = common::lock();
        let q = queue(f);
        count(q, self_pid(), true);
        count(q, 0, false);
        LOCAL.lock().expect("local inotify").push(f);
        Inotify { f }
    }

    pub fn add(&self, path: &str, mask: u32) -> Result<i32, i64> {
        if mask & EVENTS == 0 {
            return Err(-EINVAL);
        }
        if path.len() > PATH {
            return Err(-ENAMETOOLONG);
        }
        let _t = common::lock();
        let q = queue(self.f);
        if let Some(v) = list()
            .iter_mut()
            .find(|v| v.queue == self.f && v.path() == path.as_bytes())
        {
            v.mask = if mask & IN_MASK_ADD != 0 {
                v.mask | mask & !IN_MASK_ADD
            } else {
                mask & !IN_MASK_ADD
            };
            return Ok(v.wd);
        }
        let mut v = Watch {
            queue: self.f,
            wd: q.next_wd,
            mask: mask & !IN_MASK_ADD,
            n: path.len() as u16,
            path: [0; PATH],
        };
        v.path[..path.len()].copy_from_slice(path.as_bytes());
        watches().push(v).ok_or(-ENOMEM)?;
        q.next_wd += 1;
        Ok(v.wd)
    }

    pub fn remove(&self, wd: i32) -> Result<(), i64> {
        let _t = common::lock();
        let i = list()
            .iter()
            .position(|v| v.queue == self.f && v.wd == wd)
            .ok_or(-EINVAL)?;
        watches().remove::<Watch>(i);
        put(queue(self.f), wd, IN_IGNORED, 0, b"");
        Ok(())
    }

    /// Delivers the whole events that fit in `buf`; 0 if there are none.
    pub fn try_le(&self, buf: &mut [u8]) -> Option<i64> {
        let q = queue(self.f);
        if q.written == q.read {
            return None;
        }
        let mut n = 0;
        while q.written > q.read {
            let mut hdr = [0u8; HEAD];
            copy_of(q, q.read, &mut hdr);
            let len = u32::from_le_bytes(hdr[12..16].try_into().expect("4 bytes")) as usize;
            if n + HEAD + len > buf.len() {
                break;
            }
            copy_of(q, q.read, &mut buf[n..n + HEAD + len]);
            q.read += (HEAD + len) as u64;
            n += HEAD + len;
        }
        if n == 0 {
            return Some(-EINVAL);
        }
        if q.written == q.read {
            q.overflowed = 0;
        }
        Some(n as i64)
    }

    pub fn ready(&self) -> bool {
        let _t = common::lock();
        let q = queue(self.f);
        q.written > q.read
    }

    pub fn used(&self) -> usize {
        let _t = common::lock();
        let q = queue(self.f);
        (q.written - q.read) as usize
    }
}

impl Drop for Inotify {
    fn drop(&mut self) {
        let _t = common::lock();
        {
            let mut l = LOCAL.lock().expect("local inotify");
            if let Some(i) = l.iter().position(|&f| f == self.f) {
                l.remove(i);
            }
        }
        let q = queue(self.f);
        count(q, self_pid(), false);
        if has_owners(q) {
            return;
        }
        let v = watches();
        let mut i = v.len();
        while i > 0 {
            i -= 1;
            // SAFETY: the vector is of `Watch`.
            if unsafe { v.slice::<Watch>() }[i].queue == self.f {
                v.remove::<Watch>(i);
            }
        }
        common::release(self.f, size_of::<Queue>());
    }
}

fn copy_of(q: &Queue, from: u64, dest: &mut [u8]) {
    let start = (from % QUEUE as u64) as usize;
    let a = dest.len().min(QUEUE - start);
    dest[..a].copy_from_slice(&q.data[start..start + a]);
    let rest = dest.len() - a;
    dest[a..].copy_from_slice(&q.data[..rest]);
}

fn copy_for(q: &mut Queue, to: u64, src: &[u8]) {
    let start = (to % QUEUE as u64) as usize;
    let a = src.len().min(QUEUE - start);
    q.data[start..start + a].copy_from_slice(&src[..a]);
    q.data[..src.len() - a].copy_from_slice(&src[a..]);
}

/// Puts an event on the queue: consecutive repeats are coalesced and a full queue becomes `IN_Q_OVERFLOW`.
fn put(q: &mut Queue, wd: i32, mask: u32, cookie: u32, name: &[u8]) {
    let len = if name.is_empty() {
        0
    } else {
        (name.len() + 1).next_multiple_of(16)
    };
    let mut bytes = vec![0u8; HEAD + len];
    bytes[0..4].copy_from_slice(&wd.to_le_bytes());
    bytes[4..8].copy_from_slice(&mask.to_le_bytes());
    bytes[8..12].copy_from_slice(&cookie.to_le_bytes());
    bytes[12..16].copy_from_slice(&(len as u32).to_le_bytes());
    bytes[HEAD..HEAD + name.len()].copy_from_slice(name);
    if q.written > q.read && q.last >= q.read && q.last_len == bytes.len() as u64 {
        let mut before = vec![0u8; bytes.len()];
        copy_of(q, q.last, &mut before);
        if before == bytes {
            return;
        }
    }
    let free_slot = QUEUE - (q.written - q.read) as usize;
    if free_slot < bytes.len() + HEAD {
        if q.overflowed == 0 && free_slot >= HEAD {
            q.overflowed = 1;
            let mut o = [0u8; HEAD];
            o[0..4].copy_from_slice(&(-1i32).to_le_bytes());
            o[4..8].copy_from_slice(&IN_Q_OVERFLOW.to_le_bytes());
            copy_for(q, q.written, &o);
            q.written += HEAD as u64;
        }
        return;
    }
    q.last = q.written;
    q.last_len = bytes.len() as u64;
    copy_for(q, q.written, &bytes);
    q.written += bytes.len() as u64;
}

fn parent_and_name(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(0) => ("/", &path[1..]),
        Some(i) => (&path[..i], &path[i + 1..]),
        None => ("", path),
    }
}

static COOKIE: AtomicU32 = AtomicU32::new(1);

/// Delivers `bits` of the object at `path` (`dir`: it is a directory) to the watches that see it: those of the
/// path itself, for the events that apply to it, and those of the directory that contains it.
pub fn event(bits: u32, path: &str, dir: bool) {
    if !active() {
        return;
    }
    let _t = common::lock();
    let (parent, name) = parent_and_name(path);
    let extra = if dir { IN_ISDIR } else { 0 };
    let mut i = 0;
    while i < list().len() {
        let v = list()[i];
        let mut spend = false;
        if v.mask & bits != 0 {
            if v.path() == path.as_bytes() && bits & OWN != 0 {
                put(queue(v.queue), v.wd, bits | extra, 0, b"");
                spend = true;
            } else if v.path() == parent.as_bytes() && !name.is_empty() {
                put(queue(v.queue), v.wd, bits | extra, 0, name.as_bytes());
                spend = true;
            }
        }
        if spend && v.mask & IN_ONESHOT != 0 {
            watches().remove::<Watch>(i);
            put(queue(v.queue), v.wd, IN_IGNORED, 0, b"");
            continue;
        }
        i += 1;
    }
}

/// The object at `path` was deleted: `IN_DELETE` for the directory, `IN_DELETE_SELF` and
/// `IN_IGNORED` for whoever was watching it (which stops watching).
pub fn deleted(path: &str, dir: bool) {
    if !active() {
        return;
    }
    event(IN_DELETE, path, dir);
    let _t = common::lock();
    let mut i = 0;
    while i < list().len() {
        let v = list()[i];
        if v.path() == path.as_bytes() {
            if v.mask & IN_DELETE_SELF != 0 {
                put(queue(v.queue), v.wd, IN_DELETE_SELF, 0, b"");
            }
            watches().remove::<Watch>(i);
            put(queue(v.queue), v.wd, IN_IGNORED, 0, b"");
        } else {
            i += 1;
        }
    }
}

/// `from` was renamed to `to`: `IN_MOVED_FROM` and `IN_MOVED_TO` with the same cookie, and the
/// watches of the object (and of what is inside it) follow it.
pub fn renamed(from: &str, to: &str, dir: bool) {
    if !active() {
        return;
    }
    let _t = common::lock();
    let cookie = (self_pid() << 16) ^ COOKIE.fetch_add(1, Ordering::Relaxed);
    let extra = if dir { IN_ISDIR } else { 0 };
    for (path, bit) in [(from, IN_MOVED_FROM), (to, IN_MOVED_TO)] {
        let (parent, name) = parent_and_name(path);
        for v in list().iter() {
            if v.mask & bit != 0 && v.path() == parent.as_bytes() {
                put(queue(v.queue), v.wd, bit | extra, cookie, name.as_bytes());
            }
        }
    }
    for v in list().iter_mut() {
        let current = v.path().to_vec();
        let rest = match current.strip_prefix(from.as_bytes()) {
            Some([]) => Some(Vec::new()),
            Some(r) if r.first() == Some(&b'/') => Some(r.to_vec()),
            _ => None,
        };
        let Some(rest) = rest else { continue };
        if rest.is_empty() && v.mask & IN_MOVE_SELF != 0 {
            put(queue(v.queue), v.wd, IN_MOVE_SELF | extra, 0, b"");
        }
        let new = [to.as_bytes(), &rest].concat();
        if new.len() <= PATH {
            v.path = [0; PATH];
            v.path[..new.len()].copy_from_slice(&new);
            v.n = new.len() as u16;
        }
    }
}
