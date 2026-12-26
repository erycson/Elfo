//! FIFO (`mkfifo`): a named pipe. The byte ring and the reader and writer counts
//! live in the tree's common memory, so any process that opens the name reaches the same
//! pipe, whether or not it descends from the same fork. Windows only has 1:1 named pipes, which will not do.

use crate::bell;
use crate::ram::{RamNode, common};
use crate::shape::{shapes, shared};
use crate::sys::errno::*;
use crate::tree;
use crate::{signals, threads};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Linux pipe capacity (`F_GETPIPE_SZ`).
const CAP: usize = 65536;
/// Writes up to this size are atomic (`PIPE_BUF`).
const ATOMIC: usize = 4096;
const SLOTS: usize = 64;

#[repr(C)]
#[derive(Clone, Copy)]
struct Slot {
    /// pid + 1; 0 is free. Pid 0 holds the descriptors in flight via `SCM_RIGHTS`.
    key: u64,
    readers: u32,
    writers: u32,
}
shared!(Slot {
    key,
    readers,
    writers
});

#[repr(C)]
struct Ring {
    written: u64,
    read: u64,
    /// How many read and write opens there have been so far (the `open` rendezvous).
    openings_l: u64,
    openings_and: u64,
    slots: [Slot; SLOTS],
    data: [u8; CAP],
}
shared!(Ring {
    written,
    read,
    openings_l,
    openings_and,
    slots,
    data
});

/// What is kept in the common memory.
pub const KEPT: &[u64] = shapes!(Ring);

fn self_pid() -> u32 {
    std::process::id()
}

fn registry() -> &'static mut common::Vector {
    let p = fifos_root();
    // SAFETY: header field; zero means "not created yet". With the lock held.
    unsafe {
        if *p == 0 {
            *p = common::sure(|| common::allocate_of::<common::Vector>(common::bus_base()));
        }
        &mut *(*p as *mut common::Vector)
    }
}

/// The ring of FIFO `key`, created if it does not exist yet. With the lock held.
fn ring_of(key: u64) -> Result<u64, i64> {
    // SAFETY: the record is of (key, ring).
    if let Some(e) = unsafe { registry().slice::<(u64, u64)>() }
        .iter()
        .find(|e| e.0 == key)
    {
        return Ok(e.1);
    }
    // A FIFO whose last processes were killed stays: its memory is taken back here.
    registry().retain(|&(_, a): &(u64, u64)| {
        let kept = ring(a).slots.iter().any(|s| s.key != 0 && alive(s.key));
        if !kept {
            common::release_of::<Ring>(a);
        }
        kept
    });
    let a = common::allocate_of::<Ring>(common::bus_base()).ok_or(-ENOMEM)?;
    if registry().push((key, a)).is_none() {
        common::release_of::<Ring>(a);
        return Err(-ENOMEM);
    }
    Ok(a)
}

fn fifos_root() -> *mut u64 {
    // SAFETY: field of the bus.
    unsafe { &raw mut (*common::bus()).fifos }
}

fn ring<'a>(a: u64) -> &'a mut Ring {
    // SAFETY: the ring lives as long as some descriptor holds it; with the lock held.
    unsafe { &mut *(a as *mut Ring) }
}

/// The ends may be in other containers: any process of the host counts.
fn alive(key: u64) -> bool {
    let pid = (key - 1) as u32;
    pid == 0 || pid == self_pid() || !tree::gone(pid)
}

/// The rings live in the bus, where the containers that share a volume find the same one.
fn lock() -> (common::Lock, common::BusLock) {
    let tree = common::lock();
    (tree, common::bus_lock())
}

/// How many read (or write) ends exist in live processes.
fn ends(a: &Ring, write: bool) -> u32 {
    let n = |s: &Slot| if write { s.writers } else { s.readers };
    let my = a.slots.iter().find(|s| s.key == u64::from(self_pid()) + 1);
    if my.is_some_and(|s| n(s) > 0) {
        return 1;
    }
    a.slots
        .iter()
        .filter(|s| s.key != 0 && n(s) > 0 && alive(s.key))
        .map(n)
        .sum()
}

/// Adds `l` readers and `e` writers for process `pid` (which may be 0). With the lock held.
fn count(a: &mut Ring, pid: u32, l: i64, e: i64) -> Result<(), i64> {
    let key = u64::from(pid) + 1;
    let i = match a.slots.iter().position(|s| s.key == key) {
        Some(i) => i,
        None => {
            // A process that was killed did not give its slot back.
            let i = a
                .slots
                .iter()
                .position(|s| s.key == 0)
                .or_else(|| a.slots.iter().position(|s| !alive(s.key)))
                .ok_or(-ENFILE)?;
            a.slots[i] = Slot {
                key,
                readers: 0,
                writers: 0,
            };
            i
        }
    };
    let s = &mut a.slots[i];
    s.readers = (i64::from(s.readers) + l).max(0) as u32;
    s.writers = (i64::from(s.writers) + e).max(0) as u32;
    if s.readers == 0 && s.writers == 0 {
        s.key = 0;
    }
    Ok(())
}

/// The FIFOs this process has open: (key, ring), one per end.
static LOCAL: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

/// In the parent, right after fork and still under the lock: the child inherits the open ends.
pub fn to_child(child: u32) {
    let _t = lock();
    let mut done: Vec<u64> = Vec::new();
    for &(_, a) in LOCAL.lock().expect("local fifos").iter() {
        if done.contains(&a) {
            continue;
        }
        done.push(a);
        let a = ring(a);
        // A dead process may have had the same pid.
        if let Some(s) = a.slots.iter_mut().find(|s| s.key == u64::from(child) + 1) {
            s.key = 0;
        }
        let Some(&my) = a.slots.iter().find(|s| s.key == u64::from(self_pid()) + 1) else {
            continue;
        };
        let _ = count(a, child, i64::from(my.readers), i64::from(my.writers));
    }
}

/// An opening of the FIFO: what the descriptor holds.
pub struct Fifo {
    key: u64,
    ring: u64,
    pub read: bool,
    pub write: bool,
    name: String,
    /// The RAM file that gives the FIFO its name (the attributes come from it).
    pub no: Option<Arc<RamNode>>,
}

impl Fifo {
    /// Opens. `acc` is `O_ACCMODE`. Without `without_wait`, only `wait_rendezvous` waits for the other end.
    pub fn open(
        key: u64,
        no: Option<Arc<RamNode>>,
        name: String,
        acc: u64,
        without_wait: bool,
    ) -> Result<(Fifo, [u64; 2]), i64> {
        let (read, write) = match acc {
            0 => (true, false),
            1 => (false, true),
            _ => (true, true),
        };
        let _t = lock();
        let a = ring_of(key)?;
        let r = ring(a);
        if write && !read && without_wait && ends(r, false) == 0 {
            maybe_release(key, a);
            return Err(-ENXIO);
        }
        let gens = [r.openings_l, r.openings_and];
        if let Err(e) = count(r, self_pid(), i64::from(read), i64::from(write)) {
            maybe_release(key, a);
            return Err(e);
        }
        r.openings_l += u64::from(read);
        r.openings_and += u64::from(write);
        LOCAL.lock().expect("local fifos").push((key, a));
        Ok((
            Fifo {
                key,
                ring: a,
                read,
                write,
                name,
                no,
            },
            gens,
        ))
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn key(&self) -> u64 {
        self.key
    }

    /// A blocking `open` of a single end waits for the other to show up.
    pub fn rendezvous(&self, gens: [u64; 2]) -> Option<i64> {
        let _t = lock();
        let a = ring(self.ring);
        if self.read && self.write {
            return Some(0);
        }
        let (openings, before, other) = if self.read {
            (a.openings_and, gens[1], true)
        } else {
            (a.openings_l, gens[0], false)
        };
        (openings != before || ends(a, other) > 0).then_some(0)
    }

    /// (read, write) for poll.
    pub fn ready(&self) -> (bool, bool) {
        let _t = lock();
        let a = ring(self.ring);
        let read = self.read && (a.written > a.read || ends(a, true) == 0);
        let write =
            self.write && (CAP - (a.written - a.read) as usize >= ATOMIC || ends(a, false) == 0);
        (read, write)
    }

    /// One read attempt; `None` if it needs to wait.
    pub fn try_le(&self, buf: &mut [u8]) -> Option<i64> {
        if !self.read {
            return Some(-EBADF);
        }
        let _b = common::bus_lock();
        let a = ring(self.ring);
        let used = (a.written - a.read) as usize;
        if used == 0 {
            return (ends(a, true) == 0).then_some(0);
        }
        let n = used.min(buf.len());
        let begin = (a.read % CAP as u64) as usize;
        let until_end = n.min(CAP - begin);
        buf[..until_end].copy_from_slice(&a.data[begin..begin + until_end]);
        buf[until_end..n].copy_from_slice(&a.data[..n - until_end]);
        a.read += n as u64;
        Some(n as i64)
    }

    /// One attempt to write what remains in `data`; `None` if it needs to wait.
    pub fn try_write(&self, data: &[u8]) -> Option<i64> {
        if !self.write {
            return Some(-EBADF);
        }
        let _b = common::bus_lock();
        let a = ring(self.ring);
        if ends(a, false) == 0 {
            return Some(-EPIPE);
        }
        let free_slot = CAP - (a.written - a.read) as usize;
        // Up to `PIPE_BUF` is all or nothing; the rest goes in pieces.
        let need = if data.len() <= ATOMIC { data.len() } else { 1 };
        if free_slot < need {
            return None;
        }
        let n = free_slot.min(data.len());
        let begin = (a.written % CAP as u64) as usize;
        let until_end = n.min(CAP - begin);
        a.data[begin..begin + until_end].copy_from_slice(&data[..until_end]);
        a.data[..n - until_end].copy_from_slice(&data[until_end..n]);
        a.written += n as u64;
        Some(n as i64)
    }

    /// Bytes waiting to be read (`FIONREAD`).
    pub fn used(&self) -> usize {
        let _t = lock();
        let a = ring(self.ring);
        (a.written - a.read) as usize
    }
}

/// Deletes the ring if no live process has it open: the pipe loses what it held. With the lock held.
fn maybe_release(key: u64, a: u64) {
    let r = ring(a);
    if ends(r, false) + ends(r, true) > 0 {
        return;
    }
    let reg = registry();
    // SAFETY: the record is of (key, ring).
    if let Some(i) = unsafe { reg.slice::<(u64, u64)>() }
        .iter()
        .position(|e| e.0 == key)
    {
        reg.remove::<(u64, u64)>(i);
    }
    common::release_of::<Ring>(a);
}

impl Drop for Fifo {
    fn drop(&mut self) {
        // Whoever sleeps on it sees the end of file or the broken pipe.
        let key = self.key;
        let _t = lock();
        {
            let mut l = LOCAL.lock().expect("local fifos");
            if let Some(i) = l.iter().position(|&(_, a)| a == self.ring) {
                l.remove(i);
            }
        }
        let a = ring(self.ring);
        let _ = count(a, self_pid(), -i64::from(self.read), -i64::from(self.write));
        maybe_release(self.key, self.ring);
        drop(_t);
        bell::ring_shared(key);
    }
}

/// For `SCM_RIGHTS`: the end is marked as in flight (pid 0) until someone receives it.
pub fn in_flight(f: &Fifo) {
    let _t = lock();
    let _ = count(ring(f.ring), 0, i64::from(f.read), i64::from(f.write));
}

/// The descriptor arrived: the end is no longer in flight.
pub fn receive(key: u64, read: bool, write: bool, name: String) -> Result<Fifo, i64> {
    let _t = lock();
    let a = ring_of(key)?;
    let r = ring(a);
    count(r, self_pid(), i64::from(read), i64::from(write))?;
    let _ = count(r, 0, -i64::from(read), -i64::from(write));
    LOCAL.lock().expect("local fifos").push((key, a));
    Ok(Fifo {
        key,
        ring: a,
        read,
        write,
        name,
        no: None,
    })
}

/// Waits until `attempt` yields a result, is interrupted, or the descriptor does not wait.
/// With `key`, sleeps on its bell, and rings it once `attempt` succeeds.
pub fn wait(without_wait: bool, key: Option<u64>, attempt: impl FnMut() -> Option<i64>) -> i64 {
    wait_on(without_wait, key.map_or(0, bell::of), attempt)
}

/// The same, on the bell of `mask` (see `bell`; 0 is none).
pub fn wait_on(without_wait: bool, mask: u32, mut attempt: impl FnMut() -> Option<i64>) -> i64 {
    let mut listening: Option<bell::Listening> = None;
    loop {
        if let Some(l) = &listening {
            l.reset();
        }
        let result = {
            let _t = lock();
            attempt()
        };
        if let Some(r) = result {
            drop(listening);
            if r >= 0 {
                bell::sound(mask);
            }
            return r;
        }
        if without_wait {
            return -EAGAIN;
        }
        if signals::delivery() || threads::dying() {
            return -ERESTART;
        }
        if listening.is_none() {
            listening = Some(bell::listen(mask));
            continue;
        }
        let bells: Vec<_> = listening.iter().flat_map(|l| l.handles()).collect();
        signals::sleep_or(Duration::from_millis(1), &bells);
    }
}
