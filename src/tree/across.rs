//! The orphans of a container that shares the PID namespace of another (`pid: container:x`): their
//! parent is the first process of that other one, which hears of their end and waits for them. The
//! handles of a process do not leave its container, so the first process of the orphan's own
//! container watches it, and writes in the table of the parent that it is there, and then how it
//! ended.

use super::unreaped::{CODE, Entry, entries, find_entry, key, vacant};
use super::{
    OPENED, Reaper, Table, find_slot, first_reaper, peers, ring_for_memory, root, self_pid, slot,
    table,
};
use std::sync::atomic::Ordering::SeqCst;

/// The table of the container whose first process takes the orphans of this one.
fn theirs() -> Option<&'static Table> {
    let mine = table()?;
    if first_reaper().is_some() || mine.host_view.load(SeqCst) == 1 {
        return None;
    }
    // With `--init` it is docker-init, which reaps by itself.
    peers().into_iter().find(|t| {
        let first = t.root.load(SeqCst);
        find_slot(t, first).is_some_and(|v| v.vpid.load(SeqCst) == 1) && slot(first).is_some()
    })
}

/// The first process of the namespace, when it is of another container.
pub(super) fn reaper() -> Option<Reaper> {
    let parent = theirs()?.root.load(SeqCst);
    Some(Reaper { parent, by: root() })
}

/// `e`, the entry of `child` in table `mine`, or only the child, is one of the first process of
/// `to`: its entry there. None if it already was.
fn enter<'a>(to: &'a Table, mine: &Table, child: u32, virt: u32) -> Option<&'a Entry> {
    let e = find_entry(mine, child, virt);
    if e.is_some_and(|e| e.given.swap(1, SeqCst) != 0) {
        return None;
    }
    let new = vacant(to)?;
    let uid = e.map(|e| e.uid.load(SeqCst));
    let uid = uid.or_else(|| find_slot(mine, child).map(|v| v.uid.load(SeqCst)));
    new.vpid.store(virt, SeqCst);
    new.uid.store(uid.unwrap_or(0), SeqCst);
    new.from.store(mine.root.load(SeqCst), SeqCst);
    for t in &new.times {
        t.store(0, SeqCst);
    }
    new.key.store(key(to.root.load(SeqCst), child), SeqCst);
    Some(new)
}

/// `e`, in the table of its parent, ended with `code`.
fn end(e: &Entry, mine: &Table, code: u32, times: (u64, u64)) {
    if e.code.load(SeqCst) != 0 {
        return;
    }
    if let Some(own) = find_entry(mine, e.child(), e.vpid.load(SeqCst)) {
        e.show_as(mine, own);
    }
    e.times[0].store(times.0, SeqCst);
    e.times[1].store(times.1, SeqCst);
    let _ = (e.code).compare_exchange(0, CODE | u64::from(code), SeqCst, SeqCst);
}

/// The orphan `child` of this container is one of the first process of the namespace.
pub fn hand_over(child: u32, virt: u32) {
    let (Some(mine), Some(to)) = (table(), theirs()) else {
        return;
    };
    if enter(to, mine, child, virt).is_some() {
        ring_for_memory(to.root.load(SeqCst));
    }
}

/// An orphan that was handed over ended.
pub fn tell_end(child: u32, virt: u32, code: u32, times: (u64, u64)) {
    let (Some(mine), Some(to)) = (table(), theirs()) else {
        return;
    };
    if let Some(e) = find_entry(to, child, virt) {
        // From here it exists only as what its parent waits for.
        for v in (mine.taken().iter()).filter(|v| v.pid.load(SeqCst) == child) {
            let _ = v.pid.compare_exchange(child, 0, SeqCst, SeqCst);
        }
        end(e, mine, code, times);
        ring_for_memory(to.root.load(SeqCst));
    }
}

/// Everything in `mine` has ended, or was killed if it did not say how: what nobody there waited
/// for is of the first process of `to`.
fn all_to(to: &Table, mine: &Table, killed: u32) {
    let first = mine.root.load(SeqCst);
    for v in (mine.taken().iter()).filter(|v| v.pid.load(SeqCst) != first) {
        v.pid.store(0, SeqCst);
    }
    for own in entries(mine).iter().filter(|e| e.used()) {
        if own.from.load(SeqCst) != 0 {
            continue;
        }
        let (child, virt) = (own.child(), own.vpid.load(SeqCst));
        let Some(e) = enter(to, mine, child, virt).or_else(|| find_entry(to, child, virt)) else {
            continue;
        };
        let parent = to.root.load(SeqCst);
        own.key.store(key(parent, child), SeqCst);
        let code = own.code.load(SeqCst);
        let code = if code == 0 { killed } else { code as u32 };
        end(e, mine, code, (0, 0));
    }
    // Those that had no entry of their own.
    for e in entries(to) {
        if e.used() && e.from.load(SeqCst) == first {
            end(e, mine, killed, (0, 0));
        }
    }
}

/// The first process of this container is ending, after all the others.
pub fn bequeath(killed: u32) {
    let (Some(mine), Some(to)) = (table(), theirs()) else {
        return;
    };
    if mine.root.load(SeqCst) == self_pid() {
        all_to(to, mine, killed);
        ring_for_memory(to.root.load(SeqCst));
    }
}

/// The container of first process `from` is gone. Killed, it told nothing of what it left.
pub fn abandon(from: u32, killed: u32) {
    let Some(to) = table() else { return };
    if first_reaper() != Some(self_pid()) {
        return;
    }
    let opened = OPENED.lock().expect("peer tables").get(&from).copied();
    // SAFETY: mapped by `open_table`, never unmapped.
    if let Some(mine) = opened.and_then(|p| unsafe { (p as *const Table).as_ref() }) {
        all_to(to, mine, killed);
    }
}

/// A child of this process that another container handed over and it does not know of yet: (real
/// pid, guest pid).
pub fn take_foreign() -> Option<(u32, u32)> {
    let me = self_pid();
    let new = |e: &&Entry| {
        e.used()
            && e.from.load(SeqCst) != 0
            && e.key.load(SeqCst) >> 32 == u64::from(me)
            && e.known.swap(1, SeqCst) == 0
    };
    let e = entries(table()?).iter().find(new)?;
    Some((e.child(), e.vpid.load(SeqCst)))
}
