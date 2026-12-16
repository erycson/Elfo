//! The position of an open file description in RAM: in the common memory, so the fork's parent
//! and child move together, as on Linux.

use super::common::{self, Vector};
use std::convert::Infallible;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex, Weak};

#[repr(C)]
struct Position {
    pos: u64,
    /// pids that have the description open.
    owners: Vector,
}

pub struct Cursor(u64);

static OPEN: Mutex<Vec<Weak<Cursor>>> = Mutex::new(Vec::new());

fn position<'a>(p: u64) -> &'a mut Position {
    // SAFETY: block from `Cursor::new`, alive while there is an owner; access with the lock held.
    unsafe { &mut *(p as *mut Position) }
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
        owners.push(pid).expect("common memory");
    }
}

impl Cursor {
    pub fn new() -> Arc<Cursor> {
        Cursor::near(0)
    }

    /// A position in the same memory as `near` (0: the container's).
    pub fn near(near: u64) -> Arc<Cursor> {
        let _t = common::lock_at(near);
        let p = common::allocate_by(near, size_of::<Position>()).expect("common memory");
        enter(&mut position(p).owners, std::process::id());
        let c = Arc::new(Cursor(p));
        let mut a = OPEN.lock().expect("cursors mutex poisoned");
        a.retain(|w| w.strong_count() > 0);
        a.push(Arc::downgrade(&c));
        c
    }

    /// A description on its way to another process (`SCM_RIGHTS`): counts as an owner.
    pub fn in_flight(&self) -> u64 {
        let _t = common::lock_at(self.0);
        position(self.0).owners.push(0u32).expect("common memory");
        self.0
    }

    pub fn receive(p: u64) -> Arc<Cursor> {
        let _t = common::lock_at(p);
        let d = &mut position(p).owners;
        // SAFETY: u32 vector.
        if let Some(i) = unsafe { d.slice::<u32>() }.iter().position(|&x| x == 0) {
            d.remove::<u32>(i);
        }
        enter(d, std::process::id());
        let c = Arc::new(Cursor(p));
        OPEN.lock()
            .expect("cursors mutex poisoned")
            .push(Arc::downgrade(&c));
        c
    }

    pub fn lock(&self) -> Result<Keep, Infallible> {
        Ok(Keep {
            _t: common::lock_at(self.0),
            p: self.0,
        })
    }
}

impl Drop for Cursor {
    fn drop(&mut self) {
        let _t = common::lock_at(self.0);
        let d = &mut position(self.0).owners;
        let self_pid = std::process::id();
        // SAFETY: u32 vector.
        if let Some(i) = unsafe { d.slice::<u32>() }
            .iter()
            .position(|&x| x == self_pid)
        {
            d.remove::<u32>(i);
        }
        // Leftovers from dead processes only cost these bytes until the tree ends.
        if d.len() == 0 {
            d.release::<u32>();
            common::release(self.0, size_of::<Position>());
        }
    }
}

/// The fork's child starts holding the positions open here. With the lock held.
pub fn to_child(child: u32) {
    let open: Vec<Arc<Cursor>> = OPEN
        .lock()
        .expect("cursors mutex poisoned")
        .iter()
        .filter_map(Weak::upgrade)
        .collect();
    for c in &open {
        enter(&mut position(c.0).owners, child);
    }
}
