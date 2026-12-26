//! inotify: whoever changes files in this loader reports here, and the notice goes to the queue of
//! each instance watching the path. The queues live in the bus. The watches on what only this
//! container sees are in its common memory; those on what other containers also mount (volumes,
//! binds) are in the bus, under a name they all agree on, so that their changes are seen too.
//! What nobody watches costs a look at a few counters ([`Lists::cares`]), without a lock: a
//! program that watches a folder does not slow down the files elsewhere, of its container or of
//! another.

use crate::ram::common;
use crate::shape::{shapes, shared};
use crate::sys::errno::*;
use crate::tree;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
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
const PATH: usize = 1022;
const HEAD: usize = 16;
/// Watch descriptors whose removal is remembered.
const REMOVED: usize = 65536;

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
    /// The process that tells this instance what Windows changes (0 = none yet).
    watcher: u32,
    /// Tells this instance from whatever takes its memory later; 0 once it is gone.
    born: u64,
    /// The watches that ended, by descriptor: a container that received the instance over
    /// `SCM_RIGHTS` does not see where the sender keeps its watches.
    removed: [u64; REMOVED / 64],
    data: [u8; QUEUE],
}
shared!(Queue {
    written,
    read,
    last,
    last_len,
    next_wd,
    overflowed,
    owners,
    watcher,
    born,
    removed,
    data,
});

#[derive(Clone, Copy)]
#[repr(C)]
struct Watch {
    queue: u64,
    /// The instance's `born`.
    born: u64,
    marks: Marks,
    wd: i32,
    n: u16,
    path: [u8; PATH],
}
shared!(Watch {
    queue,
    born,
    marks,
    wd,
    n,
    path
});

/// What a watch is counted by (see [`Counters`]).
#[derive(Clone, Copy)]
#[repr(C)]
struct Marks {
    /// [`hash`] of the path, and of the folder of its volume (0 = in none).
    place: u64,
    volume: u64,
    mask: u32,
}
shared!(Marks {
    place,
    volume,
    mask
});

impl Watch {
    fn path(&self) -> &[u8] {
        &self.path[..self.n as usize]
    }

    /// `place`: the hash of `path`.
    fn is_at(&self, place: u64, path: &str) -> bool {
        self.marks.place == place && self.path() == path.as_bytes()
    }

    fn set_path(&mut self, path: &[u8]) {
        self.path = [0; PATH];
        self.path[..path.len()].copy_from_slice(path);
        self.n = path.len() as u16;
        self.marks.place = hash(path);
    }
}

fn self_pid() -> u32 {
    std::process::id()
}

/// Both locks: the tree's and then the bus's, where the queues are.
fn lock() -> (common::Lock, common::BusLock) {
    let tree = common::lock();
    (tree, common::bus_lock())
}

/// Which watches: those on what only this container sees, or on what others see too.
#[derive(Clone, Copy, PartialEq)]
enum Scope {
    Own,
    Shared,
}

fn root(scope: Scope) -> *mut u64 {
    match scope {
        Scope::Own => common::watches_root(),
        // SAFETY: field of the bus.
        Scope::Shared => unsafe { &raw mut (*common::bus()).watches },
    }
}

/// How many watches there are on what is shared.
fn shared_watches() -> &'static AtomicU32 {
    // SAFETY: atomic of the bus, mapped for the life of the process.
    unsafe { &(*common::bus()).shared_watches }
}

/// Is there any watch of what this container sees? Read without the lock: it only decides whether
/// it is worth looking.
pub fn active() -> bool {
    seen(Scope::Own).is_some_and(Lists::any) || shared_watches().load(Ordering::Relaxed) != 0
}

/// The lists of a scope to look at without the lock, if there are any yet. Only their counters.
fn seen(scope: Scope) -> Option<&'static Lists> {
    // SAFETY: header field, read in passing; what it points to is never freed.
    unsafe {
        let at = root(scope).read_volatile();
        (at != 0).then(|| &*(at as *const Lists))
    }
}

/// The name of `path` in the watches, and which of them.
fn named(path: &str) -> (Scope, String) {
    match super::shared_name(path) {
        Some(n) => (Scope::Shared, n),
        None => (Scope::Own, path.to_string()),
    }
}

/// The watches of a scope and, in the shared one, the instances there are.
#[repr(C)]
struct Lists {
    watches: common::Vector,
    /// The address of a [`common::Vector`] (0 = none yet).
    queues: u64,
    counters: Counters,
}

/// How many watches want each event, how many there are at the paths of each hash, and in the
/// volumes of each. They only change with the lock held, up before a watch comes and down after
/// it goes: a process killed in between leaves them too high, which costs a look at the list and
/// nothing else.
#[repr(C)]
struct Counters {
    wanted: [AtomicU32; EVENTS.count_ones() as usize],
    places: [AtomicU32; PLACES],
    volumes: [AtomicU32; PLACES],
}
shared!(Counters {
    wanted,
    places,
    volumes
});

const PLACES: usize = 1024;

impl Lists {
    fn any(&self) -> bool {
        // SAFETY: read in passing, as another process may be changing it.
        unsafe { (&raw const self.watches).read_volatile() }.len() != 0
    }
}

impl Counters {
    fn of(&self, w: Marks) -> impl Iterator<Item = &AtomicU32> {
        let wanted = self.wanted.iter().enumerate();
        wanted
            .filter(move |(bit, _)| w.mask & 1 << bit != 0)
            .map(|(_, n)| n)
            .chain([&self.places[w.place as usize % PLACES]])
            .chain((w.volume != 0).then(|| &self.volumes[w.volume as usize % PLACES]))
    }

    fn comes(&self, w: Marks) {
        for n in self.of(w) {
            n.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn goes(&self, w: Marks) {
        for n in self.of(w) {
            n.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// May some watch want one of the events `bits`?
    fn wants(&self, bits: u32) -> bool {
        let mut wanted = self.wanted.iter().enumerate();
        wanted.any(|(bit, n)| bits & 1 << bit != 0 && n.load(Ordering::SeqCst) != 0)
    }

    /// May some watch be at `path`, or at the directory it is in?
    fn cares(&self, path: &str) -> bool {
        [
            hash(path.as_bytes()),
            hash(parent_and_name(path).0.as_bytes()),
        ]
        .iter()
        .any(|h| self.places[*h as usize % PLACES].load(Ordering::SeqCst) != 0)
    }

    /// May some watch be in a volume that `name` is in?
    fn follows(&self, name: &str) -> bool {
        let mut h = HASH;
        name.bytes().chain(*b"/").any(|c| {
            let whole = c == b'/' && self.volumes[h as usize % PLACES].load(Ordering::SeqCst) != 0;
            h = hashed(h, c);
            whole
        })
    }
}
shared!(Lists {
    watches,
    queues,
    counters
});

fn watches(scope: Scope) -> &'static mut common::Vector {
    &mut lists(scope).watches
}

/// The instances of every container. With the lock held.
fn queues() -> &'static mut common::Vector {
    let at = &mut lists(Scope::Shared).queues;
    if *at == 0 {
        *at = common::sure(|| common::allocate_of::<common::Vector>(common::bus_base()));
    }
    // SAFETY: the block just made, or found, which is never freed.
    unsafe { &mut *(*at as *mut common::Vector) }
}

/// Frees the instance `f`, which nobody has any more, and its watches here.
fn free(f: u64) {
    unwatch(Scope::Own, |v| v.queue == f);
    unwatch(Scope::Shared, |v| v.queue == f);
    common::delist(queues(), f);
    queue(f).born = 0;
    common::release_of::<Queue>(f);
}

fn lists(scope: Scope) -> &'static mut Lists {
    let p = root(scope);
    // SAFETY: header field; zero means "not created yet". With the lock held.
    unsafe {
        if *p == 0 {
            let near = match scope {
                Scope::Own => 0,
                Scope::Shared => common::bus_base(),
            };
            *p = common::sure(|| common::allocate_of::<Lists>(near));
        }
        &mut *(*p as *mut Lists)
    }
}

fn list(scope: Scope) -> &'static mut [Watch] {
    // SAFETY: the vector is of `Watch`. With the lock held.
    unsafe { watches(scope).slice::<Watch>() }
}

impl Watch {
    /// Whether neither its instance nor itself has ended.
    fn holds(&self) -> bool {
        let q = queue(self.queue);
        let wd = self.wd as usize;
        q.born == self.born && (wd >= REMOVED || q.removed[wd / 64] & 1 << (wd % 64) == 0)
    }
}

fn ended(q: &mut Queue, wd: i32) {
    let wd = wd as usize;
    if wd < REMOVED {
        q.removed[wd / 64] |= 1 << (wd % 64);
    }
}

/// Drops the watches that an instance held by another container ended, or outlived.
fn prune() {
    unwatch(Scope::Own, |v| !v.holds());
}

/// Removes the watches `gone` picks. With the lock held.
fn unwatch(scope: Scope, mut gone: impl FnMut(&Watch) -> bool) {
    let Lists {
        watches: v,
        counters,
        ..
    } = lists(scope);
    let mut went = Vec::new();
    v.retain(|w: &Watch| {
        let goes = gone(w);
        if goes {
            went.push(w.marks);
        }
        !goes
    });
    for w in went {
        counters.goes(w);
    }
    if scope == Scope::Shared {
        shared_watches().store(v.len() as u32, Ordering::Relaxed);
    }
}

fn queue<'a>(f: u64) -> &'a mut Queue {
    // SAFETY: the queue lives as long as some descriptor holds it; with the lock held.
    unsafe { &mut *(f as *mut Queue) }
}

/// The owners may be in another container: any process of the host counts.
fn alive(key: u64) -> bool {
    let pid = (key - 1) as u32;
    pid == 0 || pid == self_pid() || !tree::gone(pid)
}

fn count(f: &mut Queue, pid: u32, more: bool) {
    let key = u64::from(pid) + 1;
    let i = f
        .owners
        .iter()
        .position(|d| d.0 == key)
        .or_else(|| f.owners.iter().position(|d| d.0 == 0))
        // A process that was killed did not give its place back.
        .or_else(|| f.owners.iter().position(|d| !alive(d.0)));
    let Some(i) = i else { return };
    let d = &mut f.owners[i];
    if d.0 != key {
        d.1 = 0;
    }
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
    let local = LOCAL.lock().expect("local inotify").clone();
    if local.is_empty() {
        return;
    }
    let _t = lock();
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
        let _t = lock();
        // Watches whose instance died with its container go, and so does the instance.
        unwatch(Scope::Shared, |v| !has_owners(queue(v.queue)));
        // SAFETY: the vector is of u64.
        for f in unsafe { queues().slice::<u64>() }.to_vec() {
            if !has_owners(queue(f)) {
                free(f);
            }
        }
        let f = common::allocate_of::<Queue>(common::bus_base()).ok_or(-ENOMEM)?;
        let q = queue(f);
        q.next_wd = 1;
        static SERIAL: AtomicU32 = AtomicU32::new(1);
        q.born = u64::from(self_pid()) << 32 | u64::from(SERIAL.fetch_add(1, Ordering::Relaxed));
        count(q, self_pid(), true);
        watches(Scope::Own);
        q.watcher = 0;
        queues().push(f).ok_or(-ENOMEM)?;
        LOCAL.lock().expect("local inotify").push(f);
        Ok(Inotify { f })
    }

    /// For `SCM_RIGHTS`: the descriptor is in flight (pid 0) until someone receives it.
    pub fn in_flight(&self) -> u64 {
        let _t = lock();
        count(queue(self.f), 0, true);
        self.f
    }

    /// The caller, once it has let go of the locks, calls [`follow_host`].
    pub fn receive(f: u64) -> Inotify {
        let _t = lock();
        let q = queue(f);
        count(q, self_pid(), true);
        count(q, 0, false);
        watches(Scope::Own);
        LOCAL.lock().expect("local inotify").push(f);
        Inotify { f }
    }

    pub fn add(&self, path: &str, mask: u32) -> Result<i32, i64> {
        if mask & EVENTS == 0 {
            return Err(-EINVAL);
        }
        let (scope, path) = named(path);
        if path.len() > PATH {
            return Err(-ENAMETOOLONG);
        }
        let volume = match scope {
            Scope::Shared => volume_of(&path),
            Scope::Own => 0,
        };
        let _t = lock();
        prune();
        let q = queue(self.f);
        let place = hash(path.as_bytes());
        let Lists {
            watches, counters, ..
        } = lists(scope);
        // SAFETY: the vector is of `Watch`. With the lock held.
        if let Some(v) = unsafe { watches.slice::<Watch>() }
            .iter_mut()
            .find(|v| v.queue == self.f && v.is_at(place, &path))
        {
            let old = v.marks;
            let mut new = old;
            new.mask = if mask & IN_MASK_ADD != 0 {
                old.mask | mask & !IN_MASK_ADD
            } else {
                mask & !IN_MASK_ADD
            };
            counters.comes(new);
            v.marks = new;
            counters.goes(old);
            return Ok(v.wd);
        }
        let mut v = Watch {
            queue: self.f,
            born: q.born,
            marks: Marks {
                place,
                volume,
                mask: mask & !IN_MASK_ADD,
            },
            wd: q.next_wd,
            n: 0,
            path: [0; PATH],
        };
        v.set_path(path.as_bytes());
        counters.comes(v.marks);
        if watches.push(v).is_none() {
            counters.goes(v.marks);
            return Err(-ENOMEM);
        }
        if scope == Scope::Shared {
            shared_watches().fetch_add(1, Ordering::Relaxed);
        }
        q.next_wd += 1;
        drop(_t);
        // Read before the call returns: what changes from now on is told.
        follow_host();
        Ok(v.wd)
    }

    pub fn remove(&self, wd: i32) -> Result<(), i64> {
        let _t = lock();
        prune();
        let q = queue(self.f);
        let mine = |v: &Watch| v.queue == self.f && v.wd == wd;
        match [Scope::Own, Scope::Shared]
            .into_iter()
            .find(|&s| list(s).iter().any(mine))
        {
            Some(scope) => unwatch(scope, mine),
            // One the container that sent the instance here keeps: it drops it when it sees.
            None if wd > 0
                && wd < q.next_wd
                && (wd as usize) < REMOVED
                && q.removed[wd as usize / 64] & 1 << (wd % 64) == 0 => {}
            None => return Err(-EINVAL),
        }
        ended(q, wd);
        put(q, wd, IN_IGNORED, 0, b"");
        Ok(())
    }

    /// Delivers the whole events that fit in `buf`; 0 if there are none.
    pub fn try_le(&self, buf: &mut [u8]) -> Option<i64> {
        let _b = common::bus_lock();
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
        self.used() != 0
    }

    /// Without the lock, which every wait for this descriptor would take from all the containers.
    pub fn used(&self) -> usize {
        let q = self.f as *const Queue;
        // SAFETY: the queue lives while this descriptor holds it. What was read only grows, and
        // is never past what was written, which is looked at after it.
        unsafe {
            let read = (&raw const (*q).read).read_volatile();
            ((&raw const (*q).written).read_volatile() - read) as usize
        }
    }
}

impl Drop for Inotify {
    fn drop(&mut self) {
        let _t = lock();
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
        free(self.f);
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
    let change = if bits & IN_CREATE != 0 {
        Some(CREATED)
    } else if bits & (IN_MODIFY | IN_CLOSE_WRITE | IN_ATTRIB) != 0 {
        Some(MODIFIED)
    } else {
        None
    };
    let shared = seen(Scope::Shared).filter(|l| l.any());
    let own = seen(Scope::Own).filter(|l| l.any());
    let wanted = own
        .into_iter()
        .chain(shared)
        .any(|l| l.counters.wants(bits));
    if !wanted && (change.is_none() || shared.is_none()) {
        return;
    }
    let (scope, path) = named(path);
    if let Some(kind) = change {
        note(&path, kind);
    }
    if watched(scope, &path) {
        let _t = lock();
        deliver(scope, bits, &path, dir, None);
    }
}

/// May some watch of `scope` be at `path`, or at the directory it is in? Without the lock.
fn watched(scope: Scope, path: &str) -> bool {
    seen(scope).is_some_and(|l| l.any() && l.counters.cares(path))
}

/// The same for an object that moves: the watches inside a directory go with it.
fn moves(scope: Scope, path: &str, dir: bool) -> bool {
    watched(scope, path) || dir && seen(scope).is_some_and(Lists::any)
}

/// Whether the instance of `v` is to be told: everyone's (`None`), or one `by` tells.
fn told(v: &Watch, by: Option<u32>) -> bool {
    by.is_none_or(|pid| queue(v.queue).watcher == pid)
}

fn deliver(scope: Scope, bits: u32, path: &str, dir: bool, by: Option<u32>) {
    let (parent, name) = parent_and_name(path);
    let extra = if dir { IN_ISDIR } else { 0 };
    let (here, above) = (hash(path.as_bytes()), hash(parent.as_bytes()));
    let mut i = 0;
    while i < list(scope).len() {
        let v = &list(scope)[i];
        let itself = bits & OWN != 0 && v.is_at(here, path);
        let inside = !name.is_empty() && v.is_at(above, parent);
        if v.marks.mask & bits == 0 || !(itself || inside) || !v.holds() || !told(v, by) {
            i += 1;
            continue;
        }
        let v = *v;
        let name = if itself { "" } else { name };
        put(queue(v.queue), v.wd, bits | extra, 0, name.as_bytes());
        if v.marks.mask & IN_ONESHOT != 0 {
            drop_watch(scope, i);
            put(queue(v.queue), v.wd, IN_IGNORED, 0, b"");
            continue;
        }
        i += 1;
    }
}

fn drop_watch(scope: Scope, i: usize) {
    let v = &list(scope)[i];
    let marks = v.marks;
    ended(queue(v.queue), v.wd);
    let Lists {
        watches, counters, ..
    } = lists(scope);
    watches.remove::<Watch>(i);
    counters.goes(marks);
    if scope == Scope::Shared {
        shared_watches().fetch_sub(1, Ordering::Relaxed);
    }
}

/// The object at `path` was deleted: `IN_DELETE` for the directory, `IN_DELETE_SELF` and
/// `IN_IGNORED` for whoever was watching it (which stops watching).
pub fn deleted(path: &str, dir: bool) {
    if !active() {
        return;
    }
    let (scope, path) = named(path);
    note(&path, GONE);
    if watched(scope, &path) {
        let _t = lock();
        remove_path(scope, &path, dir, None);
    }
}

fn remove_path(scope: Scope, path: &str, dir: bool, by: Option<u32>) {
    deliver(scope, IN_DELETE, path, dir, by);
    end_at(scope, path, by);
}

/// The watches at `path` end with what was there.
fn end_at(scope: Scope, path: &str, by: Option<u32>) {
    let place = hash(path.as_bytes());
    let mut i = 0;
    while i < list(scope).len() {
        let v = &list(scope)[i];
        if !v.is_at(place, path) || !v.holds() || !told(v, by) {
            i += 1;
            continue;
        }
        let v = *v;
        if v.marks.mask & IN_DELETE_SELF != 0 {
            put(queue(v.queue), v.wd, IN_DELETE_SELF, 0, b"");
        }
        drop_watch(scope, i);
        put(queue(v.queue), v.wd, IN_IGNORED, 0, b"");
    }
}

/// `from` was renamed to `to`: `IN_MOVED_FROM` and `IN_MOVED_TO` with the same cookie, and the
/// watches of the object (and of what is inside it) follow it.
pub fn renamed(from: &str, to: &str, dir: bool) {
    if !active() {
        return;
    }
    let ((scope, from), (other, to)) = (named(from), named(to));
    note(&from, GONE);
    note(&to, CREATED);
    if !moves(scope, &from, dir) && !watched(other, &to) {
        return;
    }
    let _t = lock();
    prune();
    move_path((scope, &from), (other, &to), dir, None);
}

/// `a` and `b` traded names (`RENAME_EXCHANGE`): a move each way, and the watches go along.
pub fn exchanged(a: &str, b: &str, a_dir: bool, b_dir: bool) {
    if !active() {
        return;
    }
    let ((scope, a), (other, b)) = (named(a), named(b));
    for name in [&a, &b] {
        note(name, GONE);
        note(name, CREATED);
    }
    if !moves(scope, &a, a_dir) && !moves(other, &b, b_dir) {
        return;
    }
    let _t = lock();
    prune();
    tell_move((scope, &a), (other, &b), a_dir, None);
    tell_move((other, &b), (scope, &a), b_dir, None);
    // No path has a NUL: a place for one while the other moves.
    move_watches(scope, &a, "\0", a_dir, None);
    move_watches(other, &b, &a, b_dir, None);
    move_watches(scope, "\0", &b, a_dir, None);
}

fn move_path(from: (Scope, &str), to: (Scope, &str), dir: bool, by: Option<u32>) {
    tell_move(from, to, dir, by);
    move_watches(from.0, from.1, to.1, dir, by);
}

fn tell_move(from: (Scope, &str), to: (Scope, &str), dir: bool, by: Option<u32>) {
    let cookie = (self_pid() << 16) ^ COOKIE.fetch_add(1, Ordering::Relaxed);
    let extra = if dir { IN_ISDIR } else { 0 };
    for ((scope, path), bit) in [(from, IN_MOVED_FROM), (to, IN_MOVED_TO)] {
        let (parent, name) = parent_and_name(path);
        for v in list(scope).iter() {
            if v.marks.mask & bit != 0 && v.path() == parent.as_bytes() && told(v, by) {
                put(queue(v.queue), v.wd, bit | extra, cookie, name.as_bytes());
            }
        }
    }
}

fn move_watches(scope: Scope, from: &str, to: &str, dir: bool, by: Option<u32>) {
    let extra = if dir { IN_ISDIR } else { 0 };
    let Lists {
        watches, counters, ..
    } = lists(scope);
    // SAFETY: the vector is of `Watch`. With the lock held.
    for v in unsafe { watches.slice::<Watch>() } {
        let rest = match v.path().strip_prefix(from.as_bytes()) {
            Some(r) if r.is_empty() || r[0] == b'/' => r.to_vec(),
            _ => continue,
        };
        if !told(v, by) {
            continue;
        }
        if rest.is_empty() && from != "\0" && v.marks.mask & IN_MOVE_SELF != 0 {
            put(queue(v.queue), v.wd, IN_MOVE_SELF | extra, 0, b"");
        }
        let new = [to.as_bytes(), &rest].concat();
        if new.len() <= PATH {
            let old = v.marks;
            let place = hash(&new);
            counters.comes(Marks { place, ..old });
            v.set_path(&new);
            counters.goes(old);
        }
    }
}

// What Windows changes in a bind mount (see `hostwatch`).

/// A change on disk, under the names the watches use.
pub enum HostEvent {
    /// The name and whether it is a directory.
    Added(String, bool),
    Removed(String, bool),
    /// A file took the name of another.
    Replaced(String),
    /// The name and whether only its attributes or times changed.
    Modified(String, bool),
    Moved(String, String, bool),
}

/// The kinds of what a guest did to a name.
pub const CREATED: u32 = 1;
pub const MODIFIED: u32 = 2;
pub const GONE: u32 = 3;
/// With one of them: the guest is at it, and `size` is its process. Windows may tell of the change
/// before the guest gets to say that it is done.
const UNDER_WAY: u32 = 1 << 31;
/// Changes remembered.
const RECENT: usize = 4096;
/// Milliseconds within which a notice of Windows may be the echo of what a guest did.
const ECHO: u64 = 2000;

#[derive(Clone, Copy)]
#[repr(C)]
struct Change {
    name: u64,
    kind: u32,
    /// Size and last write of the file afterwards.
    size: u64,
    written: u64,
    at: u64,
}
shared!(Change {
    name,
    kind,
    size,
    written,
    at
});

#[repr(C)]
struct Recent {
    next: u64,
    ring: [Change; RECENT],
}
shared!(Recent { next, ring });

/// What is kept in the common memory.
pub const KEPT: &[u64] = shapes!(Queue, Watch, Lists, Recent);

fn recent() -> Option<&'static mut Recent> {
    // SAFETY: header field of the bus; zero means "not created yet". With the lock held.
    unsafe {
        let p = &raw mut (*common::bus()).recent;
        if *p == 0 {
            // Fresh blocks are zeroed, which is an empty ring.
            *p = common::allocate_of::<Recent>(common::bus_base())?;
        }
        Some(&mut *(*p as *mut Recent))
    }
}

/// What [`hash`] starts from.
const HASH: u64 = 0xcbf2_9ce4_8422_2325;

fn hashed(h: u64, c: u8) -> u64 {
    (h ^ u64::from(c.to_ascii_lowercase())).wrapping_mul(0x0100_0000_01b3)
}

fn hash(name: &[u8]) -> u64 {
    name.iter().fold(HASH, |h, &c| hashed(h, c))
}

/// The hash of the folder of the volume that `name`, on disk, is in: of the outermost, where one
/// is inside another. 0 for a name that is not on disk.
fn volume_of(name: &str) -> u64 {
    let volumes = super::VOLUMES.get().map_or(&[][..], Vec::as_slice);
    let folders = volumes.iter().map(|v| super::disk_name(&v.host));
    folders
        .filter(|f| {
            let rest = name.strip_prefix(f.as_str());
            rest.is_some_and(|r| r.is_empty() || r.starts_with('/'))
        })
        .min_by_key(String::len)
        .map_or(0, |f| hash(f.as_bytes()))
}

/// `(size, last write)` of the file a name on disk stands for.
fn on_disk(name: &str) -> Option<(u64, u64)> {
    super::disk::size_and_time(name.get(1..)?.as_ref())
}

fn now() -> u64 {
    // SAFETY: no arguments.
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}

thread_local! {
    /// What this thread is about to do to files on disk: the place in the ring, the name's hash
    /// and the kind.
    static PLANNED: RefCell<Vec<(u64, u64, u32)>> = const { RefCell::new(Vec::new()) };
}

/// Changes a guest is about to make. What is not told as done until this is dropped did not
/// happen.
pub struct Plan(Vec<u64>);

/// Remembers, before the fact, the changes (`(path, kind)`) that [`event`], [`deleted`],
/// [`renamed`] or [`exchanged`] will tell from this thread.
pub fn plan(changes: &[(&str, u32)]) -> Plan {
    let mut places = Vec::new();
    if shared_watches().load(Ordering::Relaxed) == 0 {
        return Plan(places);
    }
    let names: Vec<(String, u32)> = (changes.iter())
        .map(|&(path, kind)| (named(path).1, kind))
        .filter(|(name, _)| followed(name))
        .collect();
    if names.is_empty() {
        return Plan(places);
    }
    let _b = common::bus_lock();
    for (name, kind) in names {
        let name = hash(name.as_bytes());
        let change = Change {
            name,
            kind: kind | UNDER_WAY,
            size: u64::from(self_pid()),
            written: 0,
            at: now(),
        };
        if let Some(i) = record(change) {
            PLANNED.with_borrow_mut(|p| p.push((i, name, kind)));
            places.push(i);
        }
    }
    Plan(places)
}

impl Drop for Plan {
    fn drop(&mut self) {
        let left = PLANNED.with_borrow_mut(|p| {
            let all = p.len();
            p.retain(|(i, ..)| !self.0.contains(i));
            all != p.len()
        });
        if !left {
            return;
        }
        let _b = common::bus_lock();
        let Some(r) = recent() else { return };
        for &i in &self.0 {
            let c = &mut r.ring[i as usize % RECENT];
            if i + RECENT as u64 >= r.next && c.kind & UNDER_WAY != 0 {
                c.kind = 0;
            }
        }
    }
}

/// Puts `change` in the ring and says where. With the lock held.
fn record(change: Change) -> Option<u64> {
    let r = recent()?;
    let i = r.next;
    r.ring[i as usize % RECENT] = change;
    r.next += 1;
    Some(i)
}

/// Whether Windows is asked about what happens to `name`, on disk in a volume.
fn followed(name: &str) -> bool {
    name.starts_with('d')
        && seen(Scope::Shared).is_some_and(|l| l.any() && l.counters.follows(name))
}

/// Remembers what was done to `name`, if it is a file on disk in a volume that Windows is asked
/// about. The disk is looked at before the lock, which is of all the containers.
fn note(name: &str, kind: u32) {
    if !followed(name) {
        return;
    }
    let (size, written) = if kind == CREATED || kind == MODIFIED {
        on_disk(name).unwrap_or_default()
    } else {
        (0, 0)
    };
    let change = Change {
        name: hash(name.as_bytes()),
        kind,
        size,
        written,
        at: now(),
    };
    let _b = common::bus_lock();
    // In the place of its plan, whose notice may have come already.
    let planned = PLANNED.with_borrow_mut(|p| {
        let at = p.iter().position(|p| (p.1, p.2) == (change.name, kind))?;
        Some(p.remove(at).0)
    });
    match (planned, recent()) {
        (Some(i), Some(r)) if i + RECENT as u64 >= r.next => {
            r.ring[i as usize % RECENT] = change;
        }
        _ => {
            record(change);
        }
    }
}

/// The changes of `name` guests made just now, the oldest first: its place in the ring and it.
fn by_guest(name: &str) -> impl Iterator<Item = (u64, Change)> {
    let name = hash(name.as_bytes());
    let now = now();
    recent().into_iter().flat_map(move |r| {
        let r: &Recent = r;
        (r.next.saturating_sub(RECENT as u64)..r.next)
            .map(|i| (i, r.ring[i as usize % RECENT]))
            .filter(move |(_, c)| c.name == name && c.kind != 0)
            .filter(move |(_, c)| match c.kind & UNDER_WAY {
                0 => now.saturating_sub(c.at) < ECHO,
                _ => !tree::gone(c.size as u32),
            })
    })
}

/// Changes of guests whose notice from Windows this process has already had.
static ECHOED: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());

/// Whether a notice of this kind is the echo of what a guest did: each change has one.
fn echo(name: &str, kind: u32) -> bool {
    let mut echoed = ECHOED.lock().expect("echoed");
    let found = by_guest(name).find(|(i, c)| c.kind & !UNDER_WAY == kind && !echoed.contains(i));
    let Some((i, _)) = found else {
        return false;
    };
    echoed.insert(i);
    while echoed.len() > RECENT {
        echoed.pop_first();
    }
    true
}

/// The disk names watched by the instances this process is to tell, taking over those whose
/// process is gone.
pub fn targets() -> Vec<String> {
    let local = LOCAL.lock().expect("local inotify").clone();
    if local.is_empty() {
        return Vec::new();
    }
    let _t = lock();
    let me = self_pid();
    let mut names = Vec::new();
    for v in list(Scope::Shared).iter() {
        if !local.contains(&v.queue) || v.path().first() != Some(&b'd') {
            continue;
        }
        let q = queue(v.queue);
        if q.watcher == 0 || (q.watcher != me && tree::gone(q.watcher)) {
            q.watcher = me;
        }
        if q.watcher == me {
            names.push(String::from_utf8_lossy(v.path()).into_owned());
        }
    }
    names
}

/// Starts reading the volumes this process has watches in. Not with the lock held: the thread that
/// reads them takes it while it has what this waits for.
pub fn follow_host() {
    debug_assert!(!common::held(), "the lock is held");
    if shared_watches().load(Ordering::Relaxed) == 0
        || LOCAL.lock().expect("local inotify").is_empty()
    {
        return;
    }
    // With nothing to read yet the thread still starts: it takes over from a process that ends.
    super::hostwatch::sync();
}

/// Tells a change Windows made. Returns the file that is now being written, so that its
/// `IN_CLOSE_WRITE` follows once it is quiet; `writing` holds those.
pub fn from_host<T>(event: &HostEvent, writing: &HashMap<String, T>) -> Option<String> {
    // Before the lock, which is of all the containers.
    let there = match event {
        HostEvent::Added(name, false) | HostEvent::Modified(name, _) => on_disk(name),
        _ => None,
    };
    let _t = lock();
    let me = Some(self_pid());
    let written = |name: &str| {
        if !writing.contains_key(name) {
            deliver(Scope::Shared, IN_OPEN, name, false, me);
        }
        deliver(Scope::Shared, IN_MODIFY, name, false, me);
        Some(name.to_string())
    };
    match event {
        HostEvent::Added(name, dir) => {
            if echo(name, CREATED) {
                return None;
            }
            deliver(Scope::Shared, IN_CREATE, name, *dir, me);
            there?;
            written(name)
        }
        HostEvent::Removed(name, dir) => {
            if !echo(name, GONE) {
                remove_path(Scope::Shared, name, *dir, me);
            }
            None
        }
        // Another file took the name: whoever watched the old one is done with it.
        HostEvent::Replaced(name) => {
            if by_guest(name).all(|(_, c)| c.kind & !UNDER_WAY != CREATED) {
                end_at(Scope::Shared, name, me);
            }
            None
        }
        HostEvent::Modified(name, attributes) => {
            let (size, last) = there?;
            // Being written by a guest, just written, or looking as it left it.
            if by_guest(name)
                .filter(|(_, c)| c.kind & !UNDER_WAY != GONE)
                .any(|(_, c)| {
                    c.kind & UNDER_WAY != 0
                        || now().saturating_sub(c.at) < 30
                        || (c.size == size && c.written >= last)
                })
            {
                return None;
            }
            if *attributes {
                deliver(Scope::Shared, IN_ATTRIB, name, false, me);
                return None;
            }
            written(name)
        }
        HostEvent::Moved(from, to, dir) => {
            // Both: each takes its own record.
            let (left, arrived) = (echo(from, GONE), echo(to, CREATED));
            if !(left && arrived) {
                move_path((Scope::Shared, from), (Scope::Shared, to), *dir, me);
            }
            None
        }
    }
}

/// A file Windows wrote is quiet.
pub fn host_closed(name: &str) {
    let _t = lock();
    deliver(Scope::Shared, IN_CLOSE_WRITE, name, false, Some(self_pid()));
}

/// Windows had more changes than fit: the instances this process tells hear that some are lost.
pub fn host_overflow() {
    let _t = lock();
    let me = self_pid();
    for v in list(Scope::Shared).iter() {
        let q = queue(v.queue);
        if q.watcher == me && v.path().first() == Some(&b'd') {
            put(q, -1, IN_Q_OVERFLOW, 0, b"");
        }
    }
}
