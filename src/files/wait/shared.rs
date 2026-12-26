//! An epoll set that more than one process has, after `fork` or `SCM_RIGHTS`. As on Linux it is
//! one set: what a process changes in it, and what it reports (`EPOLLET`, `EPOLLONESHOT`), is for
//! all of them. The registrations move to the memory of all containers while the set is shared,
//! and back to the process once it is alone again, so that a server that forked to run a program
//! waits as before.
//!
//! Each process watches the files through its own descriptors or copies of them. One registered
//! after the set was shared goes to the others in a packet, as over `SCM_RIGHTS`.

use super::{Carried, Interest, Interests};
use crate::files::{Fd, scm_rights};
use crate::ram::common::{self, Vector};
use crate::shape::{shapes, shared};
use crate::sys::errno::ENOMEM;
use crate::{bell, tree};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, Weak};

#[repr(C)]
struct Head {
    /// The pids that have the set; 0 = on its way to one.
    users: Vector,
    entries: Vector,
    next: u64,
}
shared!(Head {
    users,
    entries,
    next
});

#[repr(C)]
#[derive(Clone, Copy)]
struct Entry {
    id: u64,
    /// The number it was registered by.
    fd: u64,
    data: u64,
    events: u32,
    seen: u32,
    stopped: u32,
    /// For each process that has yet to open the file: its pid and a packet of its own.
    packets: Vector,
    /// The pids that have the file open; 0 = on its way. Without any, the registration ends, as
    /// the copies others watch it through are not descriptors of theirs.
    holders: Vector,
}
shared!(Entry {
    id,
    fd,
    data,
    events,
    seen,
    stopped,
    packets,
    holders
});

/// What is kept in the common memory.
pub const KEPT: &[u64] = shapes!(Head, Entry);

impl Entry {
    fn interest(&self) -> Interest {
        Interest {
            events: self.events,
            data: self.data,
            seen: self.seen,
            stopped: self.stopped != 0,
        }
    }

    fn keep(&mut self, i: Interest) {
        self.events = i.events;
        self.data = i.data;
        self.seen = i.seen;
        self.stopped = i.stopped.into();
    }
}

/// How a process reaches the file of a registration.
pub(super) enum Held {
    Own(u64),
    Carried(Arc<Fd>),
}

impl Held {
    fn file<'a>(&'a self, table: &'a [Option<Fd>]) -> Option<&'a Fd> {
        match self {
            Held::Own(fd) => table.get(*fd as usize)?.as_ref(),
            Held::Carried(f) => Some(f),
        }
    }
}

/// This process's side of a shared set.
pub struct Shared {
    block: u64,
    pub(super) files: BTreeMap<u64, Held>,
    /// For each process of a fork, the descriptors it got: one registered later is open there.
    kin: BTreeMap<u32, BTreeSet<u64>>,
}

fn lock() -> (common::Lock, common::BusLock) {
    (common::lock(), common::bus_lock())
}

fn head<'a>(block: u64) -> &'a mut Head {
    // SAFETY: a live block, which its users free only when the last one leaves; with the lock.
    unsafe { &mut *(block as *mut Head) }
}

fn entries<'a>(block: u64) -> &'a mut [Entry] {
    // SAFETY: the vector is of `Entry`.
    unsafe { head(block).entries.slice::<Entry>() }
}

fn pids(v: &Vector) -> &[u32] {
    // SAFETY: the vector is of u32.
    unsafe { v.slice::<u32>() }
}

fn put(v: &mut Vector, pid: u32) {
    if pid == 0 || !pids(v).contains(&pid) {
        common::sure(|| v.push(pid));
    }
}

fn take(v: &mut Vector, pid: u32) {
    if let Some(i) = pids(v).iter().position(|&p| p == pid) {
        v.remove::<u32>(i);
    }
}

fn self_pid() -> u32 {
    std::process::id()
}

fn alive(pid: u32) -> bool {
    pid == 0 || pid == self_pid() || tree::exist(pid) || !tree::gone(pid)
}

fn packets<'a>(v: &Vector) -> &'a mut [(u64, u64)] {
    // SAFETY: the vector is of (pid, packet).
    unsafe { v.slice::<(u64, u64)>() }
}

/// The packet waiting for `pid`, taken out.
fn packet_of(v: &mut Vector, pid: u32) -> Option<u64> {
    let i = packets(v).iter().position(|p| p.0 == u64::from(pid))?;
    let block = packets(v)[i].1;
    v.remove::<(u64, u64)>(i);
    Some(block)
}

/// Ends registration `i`.
fn remove(block: u64, i: usize) {
    let e = entries(block)[i];
    let mut holders = e.holders;
    holders.release::<u32>();
    head(block).entries.remove::<Entry>(i);
    let mut waiting = e.packets;
    for &(_, packet) in packets(&waiting).iter() {
        scm_rights::discard(packet);
    }
    waiting.release::<(u64, u64)>();
}

fn free(block: u64) {
    while !entries(block).is_empty() {
        remove(block, 0);
    }
    head(block).entries.release::<Entry>();
    head(block).users.release::<u32>();
    common::release_of::<Head>(block);
}

fn add(block: u64, fd: u64, interest: Interest, waiting: Vector, holder: u32) -> u64 {
    let h = head(block);
    h.next += 1;
    let id = h.next;
    let mut e = Entry {
        id,
        fd,
        data: 0,
        events: 0,
        seen: 0,
        stopped: 0,
        packets: waiting,
        holders: Vector::EMPTY,
    };
    e.keep(interest);
    common::sure(|| h.entries.push(e));
    let last = entries(block).len() - 1;
    put(&mut entries(block)[last].holders, holder);
    id
}

/// This process's shared sets by block: one that arrives again is the same object here too.
static SETS: Mutex<BTreeMap<u64, Weak<Mutex<Interests>>>> = Mutex::new(BTreeMap::new());

fn sets<'a>() -> std::sync::MutexGuard<'a, BTreeMap<u64, Weak<Mutex<Interests>>>> {
    SETS.lock().expect("epoll list mutex poisoned")
}

/// Makes `set`, which `handle` points to, a shared one, if it is not.
pub(in crate::files) fn share(set: &mut Interests, handle: &super::Set) {
    if set.shared.is_some() {
        return;
    }
    let _t = lock();
    let block = common::sure(|| common::allocate_of::<Head>(common::bus_base()));
    put(&mut head(block).users, self_pid());
    let mut files = BTreeMap::new();
    for (fd, i) in std::mem::take(&mut set.own) {
        files.insert(add(block, fd, i, Vector::EMPTY, self_pid()), Held::Own(fd));
    }
    for c in std::mem::take(&mut set.carried) {
        files.insert(
            add(block, c.fd, c.interest, Vector::EMPTY, self_pid()),
            Held::Carried(c.file),
        );
    }
    sets().insert(block, Arc::downgrade(handle));
    set.shared = Some(Shared {
        block,
        files,
        kin: BTreeMap::new(),
    });
}

/// Takes out what the processes that were killed left in the set: they closed nothing.
fn reap(block: u64) {
    let users = &mut head(block).users;
    for pid in pids(users).to_vec() {
        if !alive(pid) {
            take(users, pid);
            let mut i = entries(block).len();
            while i > 0 {
                i -= 1;
                if let Some(packet) = packet_of(&mut entries(block)[i].packets, pid) {
                    scm_rights::discard(packet);
                }
                let holders = &mut entries(block)[i].holders;
                take(holders, pid);
                if holders.len() == 0 {
                    remove(block, i);
                }
            }
        }
    }
}

/// Brings this process up to date with a shared set, or takes the set back if no other process
/// has it any more. Every use of a set starts here.
pub(super) fn settle(set: &mut Interests) {
    let Some(shared) = &mut set.shared else {
        return;
    };
    let locked = lock();
    let block = shared.block;
    reap(block);
    let arrived = shared.sync();
    if pids(&head(block).users) == [self_pid()] {
        take_back(set);
    }
    drop(locked);
    if arrived {
        crate::files::inotify::follow_host();
    }
}

/// The set is of this process alone from now on. With the lock held.
fn take_back(set: &mut Interests) {
    let Some(shared) = &mut set.shared else {
        return;
    };
    let block = shared.block;
    let mut files = std::mem::take(&mut shared.files);
    for e in entries(block) {
        match files.remove(&e.id) {
            Some(Held::Own(fd)) => {
                set.own.insert(fd, e.interest());
            }
            Some(Held::Carried(file)) => set.carried.push(Carried {
                fd: e.fd,
                file,
                interest: e.interest(),
            }),
            None => {}
        }
    }
    sets().remove(&block);
    free(block);
    // Freed above: dropping the handle must not leave it again.
    std::mem::forget(set.shared.take());
}

impl Shared {
    /// Opens the files registered by others since the last look. Whether there were any.
    fn sync(&mut self) -> bool {
        let mut arrived = false;
        for e in entries(self.block) {
            if let Some(packet) = packet_of(&mut e.packets, self_pid())
                && let Some(file) = scm_rights::open(packet).pop()
            {
                arrived = true;
                // Open here since the fork: the copy is not needed.
                let held = if pids(&e.holders).contains(&self_pid()) {
                    Held::Own(e.fd)
                } else {
                    Held::Carried(Arc::new(file))
                };
                self.files.insert(e.id, held);
            }
        }
        let all = entries(self.block);
        self.files.retain(|id, _| all.iter().any(|e| e.id == *id));
        arrived
    }

    /// The registration that descriptor `fd` of this process answers to.
    fn find(&self, table: &[Option<Fd>], fd: u64) -> Option<usize> {
        let file = table.get(fd as usize)?.as_ref()?;
        entries(self.block)
            .iter()
            .position(|e| match self.files.get(&e.id) {
                Some(Held::Own(own)) => *own == fd,
                Some(Held::Carried(f)) => e.fd == fd && super::same_file(f, file),
                None => false,
            })
    }

    /// `epoll_ctl`: registers, changes (`known` ones) or, without `interest`, removes.
    pub(super) fn control(
        &mut self,
        table: &[Option<Fd>],
        fd: u64,
        interest: Option<Interest>,
        adding: bool,
    ) -> Result<(), i64> {
        let _t = lock();
        match (self.find(table, fd), interest) {
            (Some(_), Some(_)) if adding => return Err(-crate::sys::errno::EEXIST),
            (Some(i), Some(new)) => entries(self.block)[i].keep(new),
            (Some(i), None) if !adding => {
                self.files.remove(&entries(self.block)[i].id);
                remove(self.block, i);
            }
            (None, Some(new)) if adding => {
                head(self.block).entries.room::<Entry>(1).ok_or(-ENOMEM)?;
                let file = table[fd as usize].as_ref().expect("open descriptor");
                // One packet for each of the others, which may be in other containers.
                let mut waiting = Vector::EMPTY;
                for &pid in pids(&head(self.block).users) {
                    if pid == self_pid() {
                        continue;
                    }
                    let to = scm_rights::root_of(pid).unwrap_or_else(tree::root);
                    let packet = scm_rights::pack(table, &[file], to)?;
                    common::sure(|| waiting.push((u64::from(pid), packet)));
                }
                let id = add(self.block, fd, new, waiting, self_pid());
                self.files.insert(id, Held::Own(fd));
                let users = &head(self.block).users;
                let added = entries(self.block).last_mut().expect("just added");
                for (&pid, open) in &self.kin {
                    if open.contains(&fd) && pids(users).contains(&pid) {
                        put(&mut added.holders, pid);
                    }
                }
            }
            _ => return Err(-crate::sys::errno::ENOENT),
        }
        bell::ring_shared(self.block);
        Ok(())
    }

    /// The descriptor was closed or reused in this process.
    pub(super) fn forget(&mut self, fd: u64) {
        let _t = lock();
        self.kin.values_mut().for_each(|open| {
            open.remove(&fd);
        });
        let ids: Vec<u64> = self
            .files
            .iter()
            .filter(|(_, h)| matches!(h, Held::Own(x) if *x == fd))
            .map(|(&id, _)| id)
            .collect();
        for id in ids {
            self.files.remove(&id);
            let Some(i) = entries(self.block).iter().position(|e| e.id == id) else {
                continue;
            };
            let e = &mut entries(self.block)[i];
            take(&mut e.holders, self_pid());
            for pid in pids(&e.holders).to_vec() {
                if !alive(pid) {
                    take(&mut e.holders, pid);
                }
            }
            if e.holders.len() == 0 {
                remove(self.block, i);
            }
        }
    }

    /// The registrations this process can look at, as `(number, file, interest)`.
    pub(super) fn registrations<'a>(
        &'a self,
        table: &'a [Option<Fd>],
    ) -> Vec<(u64, u64, &'a Fd, Interest)> {
        let _t = lock();
        entries(self.block)
            .iter()
            .filter_map(|e| {
                let file = self.files.get(&e.id)?.file(table)?;
                Some((e.id, e.fd, file, e.interest()))
            })
            .collect()
    }

    /// Looks at each registration that waits, under one lock so that only one process reports an
    /// edge or a one-shot.
    pub(super) fn report(
        &self,
        table: &[Option<Fd>],
        max: usize,
        mut ready: impl FnMut(&Fd) -> u32,
        output: &mut Vec<(u32, u64)>,
    ) {
        let _t = lock();
        for e in entries(self.block) {
            if output.len() == max {
                break;
            }
            let mut i = e.interest();
            if i.stopped {
                continue;
            }
            let Some(file) = self.files.get(&e.id).and_then(|h| h.file(table)) else {
                continue;
            };
            output.extend(i.report(ready(file)));
            e.keep(i);
        }
    }

    /// The files held as copies.
    pub(super) fn carried(&self) -> impl Iterator<Item = &Arc<Fd>> {
        self.files.values().filter_map(|h| match h {
            Held::Carried(f) => Some(f),
            Held::Own(_) => None,
        })
    }

    /// The bell a change to the set rings.
    pub(super) fn bell(&self) -> u32 {
        bell::shared(self.block)
    }

    /// In the parent, after a fork: the child has the set and what the parent holds of it.
    fn to_child(block: u64, ids: &[u64], child: u32) {
        let _t = lock();
        // Whoever only forks never looks at the set.
        if head(block).users.full() {
            reap(block);
        }
        put(&mut head(block).users, child);
        for e in entries(block) {
            if ids.contains(&e.id) {
                put(&mut e.holders, child);
            }
        }
    }

    /// Puts the set in a packet: whoever opens it becomes one more user. `write` serializes
    /// each file.
    pub(crate) fn send(
        &self,
        table: &[Option<Fd>],
        mut number: impl FnMut(u64),
        mut write: impl FnMut(u64, &Fd) -> Result<(), i64>,
    ) -> Result<(), i64> {
        let _t = lock();
        put(&mut head(self.block).users, 0);
        number(self.block);
        let all: Vec<(u64, &Fd)> = entries(self.block)
            .iter_mut()
            .filter_map(|e| {
                let file = self.files.get(&e.id)?.file(table)?;
                put(&mut e.holders, 0);
                Some((e.id, file))
            })
            .collect();
        number(all.len() as u64);
        for (id, file) in all {
            write(id, file)?;
        }
        Ok(())
    }

    /// The other side of [`Shared::send`].
    pub(crate) fn receive(block: u64, files: impl IntoIterator<Item = (u64, Fd)>) -> super::Set {
        let _t = lock();
        let users = &mut head(block).users;
        take(users, 0);
        put(users, self_pid());
        // What was registered while the set was on its way.
        for e in entries(block) {
            for packet in packets(&e.packets) {
                if packet.0 == 0 {
                    packet.0 = self_pid().into();
                }
            }
        }
        // A set this process has already, which sees to its own files: these copies are dropped.
        let known = sets().get(&block).and_then(Weak::upgrade);
        let mut held = BTreeMap::new();
        for (id, file) in files {
            if let Some(e) = entries(block).iter_mut().find(|e| e.id == id) {
                take(&mut e.holders, 0);
                put(&mut e.holders, self_pid());
                held.insert(id, Held::Carried(Arc::new(file)));
            }
        }
        if let Some(set) = known {
            return set;
        }
        let set = Arc::new(Mutex::new(Interests {
            shared: Some(Shared {
                block,
                files: held,
                kin: BTreeMap::new(),
            }),
            ..Interests::default()
        }));
        sets().insert(block, Arc::downgrade(&set));
        set
    }
}

/// The process closed its last descriptor of the set.
impl Drop for Shared {
    fn drop(&mut self) {
        let _t = lock();
        let block = self.block;
        sets().remove(&block);
        take(&mut head(block).users, self_pid());
        let mut i = entries(block).len();
        while i > 0 {
            i -= 1;
            take(&mut entries(block)[i].holders, self_pid());
            if entries(block)[i].holders.len() == 0 {
                remove(block, i);
            }
        }
        if head(block).users.len() == 0 {
            free(block);
        }
    }
}

/// The sets shared before the clone under way, with what the child gets of each.
static FORKING: Mutex<Vec<Forking>> = Mutex::new(Vec::new());

struct Forking {
    set: Weak<Mutex<Interests>>,
    ids: Vec<u64>,
    open: BTreeSet<u64>,
}

/// Before a fork, with the descriptor table: the child will have these sets too.
pub(super) fn before_fork(table: &[Option<Fd>]) {
    let mut forking = FORKING.lock().expect("epoll fork mutex poisoned");
    forking.clear();
    let open: BTreeSet<u64> = (0..table.len() as u64)
        .filter(|&fd| table[fd as usize].is_some())
        .collect();
    for entry in table.iter().flatten() {
        let Fd::Epoll(set) = entry else {
            continue;
        };
        let mut held = super::lock(set);
        settle(&mut held);
        share(&mut held, set);
        let shared = held.shared.as_mut().expect("shared above");
        // For the child, which gets a copy of this: the parent has these too.
        shared.kin.insert(self_pid(), open.clone());
        forking.push(Forking {
            set: Arc::downgrade(set),
            ids: shared.files.keys().copied().collect(),
            open: open.clone(),
        });
    }
}

/// In the parent, right after the clone.
pub fn to_child(child: u32) {
    for f in FORKING.lock().expect("epoll fork mutex poisoned").drain(..) {
        let Some(set) = f.set.upgrade() else {
            continue;
        };
        if let Some(shared) = &mut super::lock(&set).shared {
            Shared::to_child(shared.block, &f.ids, child);
            shared.kin.insert(child, f.open);
        }
    }
}
