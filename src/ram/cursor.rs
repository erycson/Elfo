//! The position of an open file description in RAM: in the common memory, so the fork's parent
//! and child move together, as on Linux.

use super::common::{self, Vector};
use crate::shape::{shapes, shared};
use crate::sys::errno::ENOMEM;
use std::convert::Infallible;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

#[repr(C)]
struct Position {
    pos: u64,
    /// pids that have the description open.
    owners: Vector,
    /// Where it moved to in the bus, with its file; 0 = it is here.
    moved: AtomicU64,
}
shared!(Position { pos, owners, moved });

/// What is kept in the common memory.
pub const KEPT: &[u64] = shapes!(Position);

/// The address of the position, or of what it left behind.
pub struct Cursor(AtomicU64);

/// A position this process has open. It is one owner of it, however many descriptors have it and
/// however many times it arrived from another process.
struct Open {
    /// Where it was when it was opened.
    at: u64,
    cursor: Weak<Cursor>,
    /// The cursors there are, with those another thread is letting go of.
    uses: usize,
}

static OPEN: Mutex<Vec<Open>> = Mutex::new(Vec::new());

/// The entry of the position that is now at `p`. With the lock held.
fn opened(all: &mut [Open], p: u64) -> Option<usize> {
    all.iter().rposition(|o| follow(o.at) == p)
}

fn position<'a>(p: u64) -> &'a mut Position {
    // SAFETY: block from `Cursor::new`, alive while there is an owner; access with the lock held.
    unsafe { &mut *(p as *mut Position) }
}

/// The positions there are in the heap of `near`. With the lock held.
fn list(near: u64) -> &'static mut Vector {
    let at = &mut super::lists(near).positions;
    if *at == 0 {
        *at = common::sure(|| common::allocate_of::<Vector>(near));
    }
    // SAFETY: the block just made, or found, which is never freed.
    unsafe { &mut *(*at as *mut Vector) }
}

fn enlist(p: u64) -> Option<()> {
    common::enlist(list, p, |p| common::abandoned(&position(p).owners), free)
}

/// Nobody has the position any more.
fn free(p: u64) {
    common::delist(list(p), p);
    position(p).owners.release::<u32>();
    common::release_of::<Position>(p);
}

/// Where the position at `p` is now.
fn follow(p: u64) -> u64 {
    // SAFETY: a position or what one left behind, which is never freed.
    let moved = unsafe { &(*(p as *const Position)).moved }.load(Ordering::Acquire);
    if moved == 0 {
        return p;
    }
    // Maps the bus if this process has not.
    common::in_bus(moved);
    moved
}

/// The position, with the tree lock.
pub struct Keep {
    p: u64,
    _t: (common::Lock, Option<common::BusLock>),
}

impl Deref for Keep {
    type Target = u64;
    fn deref(&self) -> &u64 {
        &position(self.p).pos
    }
}

impl DerefMut for Keep {
    fn deref_mut(&mut self) -> &mut u64 {
        &mut position(self.p).pos
    }
}

fn enter(owners: &mut Vector, pid: u32) {
    // SAFETY: the owners vector is of u32.
    if !unsafe { owners.slice::<u32>() }.contains(&pid) {
        // A process that was killed did not let go of it.
        common::sure(|| owners.push_of(pid, |&p| p));
    }
}

/// The first cursor of this process over the position at `p`.
fn open_at(all: &mut Vec<Open>, p: u64) -> Arc<Cursor> {
    let c = Arc::new(Cursor(AtomicU64::new(p)));
    all.push(Open {
        at: p,
        cursor: Arc::downgrade(&c),
        uses: 1,
    });
    c
}

impl Cursor {
    pub fn new() -> Result<Arc<Cursor>, i64> {
        Cursor::near(0)
    }

    /// A position in the same memory as `near` (0: the container's).
    pub fn near(near: u64) -> Result<Arc<Cursor>, i64> {
        let _t = common::lock_at(near);
        let p = common::allocate_of::<Position>(near).ok_or(-ENOMEM)?;
        enter(&mut position(p).owners, std::process::id());
        if enlist(p).is_none() {
            free(p);
            return Err(-ENOMEM);
        }
        let mut all = OPEN.lock().expect("cursors mutex poisoned");
        Ok(open_at(&mut all, p))
    }

    /// The locks that guard the position where it is now, and its address.
    fn locked(&self) -> (common::Lock, Option<common::BusLock>, u64) {
        let own = common::lock();
        let p = follow(self.0.load(Ordering::Relaxed));
        (own, common::in_bus(p).then(common::bus_lock), p)
    }

    /// Moves the position to the bus if the container of root `root` does not reach it, as its
    /// file did.
    pub fn migrate_for(&self, root: u32) {
        let _t = common::lock();
        let _b = common::bus_lock();
        let old = follow(self.0.load(Ordering::Relaxed));
        if common::in_bus(old) || common::volume_of(old, root) {
            return;
        }
        let new = common::sure(|| common::allocate_of::<Position>(common::bus_base()));
        let (from, to) = (position(old), position(new));
        to.pos = from.pos;
        // SAFETY: u32 vector.
        for &pid in unsafe { from.owners.slice::<u32>() }.iter() {
            common::sure(|| position(new).owners.push(pid));
        }
        from.owners.release::<u32>();
        common::delist(list(old), old);
        common::sure(|| enlist(new));
        from.moved.store(new, Ordering::Release);
    }

    /// A description on its way to another process (`SCM_RIGHTS`): counts as an owner.
    pub fn in_flight(&self) -> u64 {
        let (_t, _b, p) = self.locked();
        common::sure(|| position(p).owners.push_of(0u32, |&p| p));
        p
    }

    pub fn receive(p: u64) -> Arc<Cursor> {
        let _t = common::lock_at(p);
        let p = follow(p);
        let _b = common::in_bus(p).then(common::bus_lock);
        let d = &mut position(p).owners;
        // SAFETY: u32 vector.
        if let Some(i) = unsafe { d.slice::<u32>() }.iter().position(|&x| x == 0) {
            d.remove::<u32>(i);
        }
        enter(d, std::process::id());
        let mut all = OPEN.lock().expect("cursors mutex poisoned");
        let Some(i) = opened(&mut all, p) else {
            return open_at(&mut all, p);
        };
        // A description this process already has: the same one.
        if let Some(c) = all[i].cursor.upgrade() {
            return c;
        }
        let c = Arc::new(Cursor(AtomicU64::new(p)));
        all[i].cursor = Arc::downgrade(&c);
        all[i].uses += 1;
        c
    }

    pub fn lock(&self) -> Result<Keep, Infallible> {
        let (own, bus, p) = self.locked();
        Ok(Keep { _t: (own, bus), p })
    }
}

impl Drop for Cursor {
    fn drop(&mut self) {
        let (_t, _b, p) = self.locked();
        let mut all = OPEN.lock().expect("cursors mutex poisoned");
        if let Some(i) = opened(&mut all, p) {
            all[i].uses -= 1;
            if all[i].uses > 0 {
                return;
            }
            all.swap_remove(i);
        }
        let d = &mut position(p).owners;
        let self_pid = std::process::id();
        // SAFETY: u32 vector.
        if let Some(i) = unsafe { d.slice::<u32>() }
            .iter()
            .position(|&x| x == self_pid)
        {
            d.remove::<u32>(i);
        }
        // What a killed process left is found when the list of positions fills up.
        if d.len() == 0 {
            free(p);
        }
    }
}

fn open() -> Vec<Arc<Cursor>> {
    let all = OPEN.lock().expect("cursors mutex poisoned");
    all.iter().filter_map(|o| o.cursor.upgrade()).collect()
}

/// Before a fork: makes room for the child in what [`to_child`] writes. With the lock held.
pub fn before_fork() -> Option<()> {
    for c in &open() {
        let (_t, _b, p) = c.locked();
        position(p).owners.room_of(|&p: &u32| p)?;
    }
    Some(())
}

/// The fork's child starts holding the positions open here. With the lock held.
pub fn to_child(child: u32) {
    for c in &open() {
        let (_t, _b, p) = c.locked();
        enter(&mut position(p).owners, child);
    }
}
