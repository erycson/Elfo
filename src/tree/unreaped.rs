//! The children their parents have not waited for. Once one has ended, its entry is a zombie: still
//! a task, still in /proc and still somebody's to wait for, even when the parent was killed and the
//! handles of the child went with it.

use super::{
    SLOTS, Slot, Table, USED, find, find_slot, open_or_mine, self_pid, shown, slot, table,
};
use crate::shape::shared;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};

/// The start of a published record: the name and the ids (see `procfs::publish`).
const RECORD: usize = 14;
/// An entry being filled.
const FILLING: u64 = u64::MAX;
pub(super) const CODE: u64 = 1 << 32;

#[repr(C)]
pub(super) struct Entry {
    /// Parent << 32 | child, both real pids; 0 is free.
    pub(super) key: AtomicU64,
    /// The pid of the child in its own table.
    pub(super) vpid: AtomicU32,
    /// Its real user: what `RLIMIT_NPROC` counts tasks by.
    pub(super) uid: AtomicU32,
    /// The exit code it left, with [`CODE`].
    pub(super) code: AtomicU64,
    /// A child from another container (see `across`): the first process there, and whether its
    /// parent knows of it.
    pub(super) from: AtomicU32,
    pub(super) known: AtomicU32,
    /// In the table of that other container: it is in the table of its parent too.
    pub(super) given: AtomicU32,
    /// User and kernel times, of one from another container that ended.
    pub(super) times: [AtomicU64; 2],
    /// Its slot plus 1, for as long as nobody else has it; then what /proc shows is here.
    at: AtomicU32,
    pgid: AtomicU32,
    sid: AtomicU32,
    used: [AtomicU64; USED],
    record: [AtomicU64; RECORD],
}
shared!(Entry {
    key,
    vpid,
    uid,
    code,
    from,
    known,
    given,
    times,
    at,
    pgid,
    sid,
    used,
    record
});

impl Entry {
    fn parent(&self) -> u32 {
        (self.key.load(SeqCst) >> 32) as u32
    }

    pub(super) fn child(&self) -> u32 {
        self.key.load(SeqCst) as u32
    }

    pub(super) fn used(&self) -> bool {
        !matches!(self.key.load(SeqCst), 0 | FILLING)
    }

    /// It ended: no process has its slot.
    fn ended(&self, t: &Table) -> bool {
        if self.from.load(SeqCst) != 0 {
            return self.used() && self.code.load(SeqCst) != 0;
        }
        let own = |v: &Slot| v.vpid.load(SeqCst) == self.vpid.load(SeqCst);
        // Its slot does not have its pid before `was_born`.
        let unborn = || {
            (self.at.load(SeqCst) as usize)
                .checked_sub(1)
                .and_then(|i| t.slots.get(i))
                .is_some_and(|v| v.pid.load(SeqCst) == u32::MAX && own(v))
        };
        self.used() && !unborn() && !find_slot(t, self.child()).is_some_and(own)
    }

    fn keep(&self, v: &Slot) {
        self.pgid.store(v.pgid.load(SeqCst), SeqCst);
        self.sid.store(v.sid.load(SeqCst), SeqCst);
        for (to, from) in self.used.iter().zip(&v.used) {
            to.store(from.load(SeqCst), SeqCst);
        }
        // The first word of a record is its length.
        for (to, from) in self.record.iter().zip(&v.record[1..]) {
            to.store(from.load(SeqCst), SeqCst);
        }
    }

    /// What /proc shows of it is that of `other`, of table `t`.
    pub(super) fn show_as(&self, t: &Table, other: &Entry) {
        with_data(t, other, |data| {
            self.pgid.store(data.pgid.load(SeqCst), SeqCst);
            self.sid.store(data.sid.load(SeqCst), SeqCst);
            for (to, from) in self.used.iter().zip(&data.used) {
                to.store(from.load(SeqCst), SeqCst);
            }
            for (to, from) in self.record.iter().zip(&data.record) {
                to.store(from.load(SeqCst), SeqCst);
            }
        });
    }
}

pub(super) fn key(parent: u32, child: u32) -> u64 {
    u64::from(parent) << 32 | u64::from(child)
}

pub(super) fn entries(t: &Table) -> &[Entry] {
    &t.unreaped[..t.unreaped_top.load(SeqCst).min(SLOTS)]
}

/// An entry of `t` for a new child, to be put to use by storing its key.
pub(super) fn vacant(t: &Table) -> Option<&Entry> {
    let take = |e: &Entry, old: u64| e.key.compare_exchange(old, FILLING, SeqCst, SeqCst).is_ok();
    // What a killed parent left is somebody's yet, and taken only when there is no other.
    let abandoned = |e: &Entry| {
        let old = e.key.load(SeqCst);
        old != FILLING && find_slot(t, (old >> 32) as u32).is_none() && take(e, old)
    };
    let i = (t.unreaped.iter().position(|e| take(e, 0)))
        .or_else(|| t.unreaped.iter().position(abandoned))?;
    let e = &t.unreaped[i];
    for v in [&e.from, &e.known, &e.given, &e.at] {
        v.store(0, SeqCst);
    }
    e.code.store(0, SeqCst);
    e.used.iter().for_each(|n| n.store(0, SeqCst));
    t.unreaped_top.fetch_max(i + 1, SeqCst);
    Some(e)
}

/// An entry for the child that is about to be made in slot `at`. It is had before the child is:
/// this process may be killed as soon as the child runs, and whoever takes what it leaves would
/// not hear of a child that ended by then.
pub fn expect_child(at: usize) -> Option<usize> {
    let t = table()?;
    let e = vacant(t)?;
    e.vpid.store(t.slots[at].vpid.load(SeqCst), SeqCst);
    e.uid.store(crate::cred::ids()[0], SeqCst);
    e.at.store(at as u32 + 1, SeqCst);
    t.unreaped.iter().position(|other| std::ptr::eq(other, e))
}

/// The child expected in entry `i` exists. Both it and its parent say so, before anyone can take it
/// for an orphan (see `was_born`): the first of the two does it.
pub fn has_child(i: usize, parent: u32, child: u32) {
    let Some(t) = table() else { return };
    let _ = (t.unreaped[i].key).compare_exchange(FILLING, key(parent, child), SeqCst, SeqCst);
}

/// The child expected in entry `i` was not made.
pub fn no_child(i: usize) {
    if let Some(t) = table() {
        let _ = (t.unreaped[i].key).compare_exchange(FILLING, 0, SeqCst, SeqCst);
    }
}

/// This process reaped its child, which may be of another container.
pub fn reaped(child: u32) {
    for e in open_or_mine().into_iter().flat_map(entries) {
        let _ = (e.key).compare_exchange(key(self_pid(), child), 0, SeqCst, SeqCst);
    }
}

/// The child to reap of `from` is one of `to` from now on: false if it no longer was.
pub fn pass(child: u32, from: u32, to: u32) -> bool {
    table().is_some_and(|t| {
        entries(t).iter().any(|e| {
            (e.key)
                .compare_exchange(key(from, child), key(to, child), SeqCst, SeqCst)
                .is_ok()
        })
    })
}

/// The children of `parent` have nobody to wait for them here: docker-init does.
pub fn forget(parent: u32) {
    let Some(t) = table() else { return };
    for e in entries(t) {
        let old = e.key.load(SeqCst);
        if old != FILLING && (old >> 32) as u32 == parent {
            let _ = e.key.compare_exchange(old, 0, SeqCst, SeqCst);
        }
    }
}

/// The zombies `parent`, which was killed, had not waited for: (real pid, guest pid).
pub fn zombies_of(parent: u32) -> Vec<(u32, u32)> {
    let Some(t) = table() else {
        return Vec::new();
    };
    (entries(t).iter())
        .filter(|e| e.parent() == parent && e.ended(t))
        .map(|e| (e.child(), e.vpid.load(SeqCst)))
        .collect()
}

/// This process ends with `code`.
pub(super) fn ends_with(t: &Table, code: u32) {
    let me = self_pid();
    for e in entries(t).iter().filter(|e| e.used() && e.child() == me) {
        e.code.store(CODE | u64::from(code), SeqCst);
    }
}

/// The code the child left, if it had the time to.
pub fn code_left(child: u32, virt: u32) -> Option<u32> {
    find_entry(table()?, child, virt)
        .map(|e| e.code.load(SeqCst))
        .filter(|&code| code != 0)
        .map(|code| code as u32)
}

pub(super) fn find_entry(t: &Table, child: u32, virt: u32) -> Option<&Entry> {
    (entries(t).iter()).find(|e| e.used() && e.child() == child && e.vpid.load(SeqCst) == virt)
}

/// User and kernel times of a child from another container.
pub fn times_left(child: u32, virt: u32) -> Option<(u64, u64)> {
    let e = find_entry(table()?, child, virt).filter(|e| e.from.load(SeqCst) != 0)?;
    Some((e.times[0].load(SeqCst), e.times[1].load(SeqCst)))
}

/// What a child that ended used, with the children it had waited for.
pub fn used_in_life(child: u32, virt: u32) -> [u64; USED] {
    let found = table().and_then(|t| Some((t, find_entry(t, child, virt)?)));
    found.map_or([0; USED], |(t, e)| {
        with_data(t, e, |data| {
            std::array::from_fn(|i| data.used[i].load(SeqCst))
        })
    })
}

/// Before another process takes slot `i`: what /proc shows of the zombie that had it is kept.
pub(super) fn leave_slot(t: &Table, i: usize) {
    for e in entries(t) {
        if e.at.load(SeqCst) == i as u32 + 1 && e.used() {
            e.keep(&t.slots[i]);
            e.at.store(0, SeqCst);
        }
    }
}

/// The real user of this process changed.
pub(super) fn set_uid(t: &Table, uid: u32) {
    let me = self_pid();
    for e in entries(t).iter().filter(|e| e.used() && e.child() == me) {
        e.uid.store(uid, SeqCst);
    }
}

fn waiting(t: &Table) -> impl Iterator<Item = &Entry> {
    // One whose parent is gone too is on its way to another, or reaped by init at once.
    (entries(t).iter()).filter(|e| e.ended(t) && slot(e.parent()).is_some())
}

/// The users of the processes of this container that ended and wait to be reaped.
pub(super) fn users(t: &Table) -> impl Iterator<Item = u32> {
    (waiting(t).filter(|e| e.from.load(SeqCst) == 0)).map(|e| e.uid.load(SeqCst))
}

/// A process that ended and was not waited for, as /proc shows it.
pub struct Zombie {
    pub pid: u32,
    pub real: u32,
    pub ppid: u32,
    pub pgid: u32,
    pub sid: u32,
    /// The start of its record: the name and the ids.
    pub record: Vec<u8>,
}

fn show(t: &Table, e: &Entry) -> Zombie {
    with_data(t, e, |data| shape(t, e, data))
}

/// `f` of the entry that holds what /proc shows of `e`.
fn with_data<R>(t: &Table, e: &Entry, f: impl Fn(&Entry) -> R) -> R {
    // Kept here before the slot is another's, so that a second look settles it.
    if let Some(v) = (e.at.load(SeqCst) as usize)
        .checked_sub(1)
        .and_then(|i| t.slots.get(i))
    {
        let copy = Entry {
            key: AtomicU64::new(0),
            vpid: AtomicU32::new(0),
            uid: AtomicU32::new(0),
            code: AtomicU64::new(0),
            from: AtomicU32::new(0),
            known: AtomicU32::new(0),
            given: AtomicU32::new(0),
            times: [const { AtomicU64::new(0) }; 2],
            at: AtomicU32::new(0),
            pgid: AtomicU32::new(0),
            sid: AtomicU32::new(0),
            used: [const { AtomicU64::new(0) }; USED],
            record: [const { AtomicU64::new(0) }; RECORD],
        };
        copy.keep(v);
        if e.at.load(SeqCst) != 0 {
            return f(&copy);
        }
    }
    f(e)
}

fn shape(t: &Table, e: &Entry, data: &Entry) -> Zombie {
    Zombie {
        pid: shown(t, e.vpid.load(SeqCst)),
        real: e.child(),
        ppid: super::virt(e.parent()),
        pgid: shown(t, data.pgid.load(SeqCst)),
        sid: shown(t, data.sid.load(SeqCst)),
        record: (data.record.iter())
            .flat_map(|w| w.load(SeqCst).to_le_bytes())
            .collect(),
    }
}

/// The zombies this container sees.
pub fn zombies() -> Vec<Zombie> {
    // One whose parent is in another container is in both tables.
    let mut seen = BTreeSet::new();
    open_or_mine()
        .into_iter()
        .flat_map(|t| waiting(t).map(move |e| show(t, e)))
        .filter(|z| seen.insert(z.real))
        .collect()
}

/// The zombie whose Windows process was `real`.
pub fn zombie(real: u32) -> Option<Zombie> {
    if find(real).is_some() {
        return None;
    }
    zombies().into_iter().find(|z| z.real == real)
}
