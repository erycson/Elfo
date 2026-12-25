//! Block I/O weights between containers, as proportions.
//!
//! Every guest read and write of a disk file passes through the loader, so the containers of one
//! `ELFO_HOME` keep a table in common memory and share the disk by start-time fair queuing: each
//! one's virtual time advances by the bytes it moves divided by its weight, and a container that
//! runs ahead of the slowest one doing I/O waits for it. The table also has a clock, the furthest
//! the slowest one ever was, where whoever starts or comes back begins: what another did alone is
//! no debt. A container alone never waits, and while no weight differs from the default the table
//! is only kept up to date.

use crate::section::{self, Section};
use std::sync::OnceLock;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicU32, AtomicU64};
use std::time::Duration;
use windows_sys::Win32::System::Memory::PAGE_READWRITE;
use windows_sys::Win32::System::SystemInformation::GetTickCount64;

/// Weight of a container that has none, as in cgroup v2.
pub const DEFAULT_WEIGHT: u64 = 100;
const SLOTS: usize = 256;
/// A container that did no I/O for this long is not waited for.
const ACTIVE_MS: u64 = 30;
/// What an operation costs besides its bytes.
const PER_OP: u64 = 4096;
/// How far ahead of the slowest a container may run: 4 MiB at the default weight.
const WINDOW: u64 = (4 << 20) * 1000 / DEFAULT_WEIGHT;

#[repr(C)]
struct Slot {
    /// Container plus one, 0 while free.
    owner: AtomicU64,
    weight: AtomicU64,
    time: AtomicU64,
    /// Tick of the last operation.
    seen: AtomicU64,
}

/// This process's view of the table, and the owner it writes.
struct Table {
    slots: u64,
    owner: u64,
    mine: AtomicU32,
}

fn table() -> Option<&'static Table> {
    static TABLE: OnceLock<Option<Table>> = OnceLock::new();
    TABLE
        .get_or_init(|| {
            // Another `ELFO_HOME` is another host.
            let home = std::env::var("ELFO_HOME").map_or(0, |h| {
                h.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, c| {
                    (h ^ u64::from(c.to_ascii_lowercase())).wrapping_mul(0x0100_0000_01b3)
                })
            });
            let name: Vec<u16> = format!("Local\\elfo-blkio-{home:x}\0")
                .encode_utf16()
                .collect();
            // The clock follows the slots.
            let size = (SLOTS * size_of::<Slot>() + size_of::<AtomicU64>()) as u64;
            let s: Section = section::create_named(size, &name).ok()?;
            let slots = section::map(&s, 0, size, PAGE_READWRITE, None).ok()?.base;
            section::commit(slots, size).ok()?;
            // The name lasts while a handle is open.
            std::mem::forget(s);
            let owner = crate::status::current_id().unwrap_or(std::process::id());
            Some(Table {
                slots,
                owner: u64::from(owner) + 1,
                mine: AtomicU32::new(u32::MAX),
            })
        })
        .as_ref()
}

impl Table {
    fn slots(&self) -> &[Slot] {
        // SAFETY: the view is committed, never unmapped, and holds atomics of integers.
        unsafe { std::slice::from_raw_parts(self.slots as *const Slot, SLOTS) }
    }

    fn clock(&self) -> &AtomicU64 {
        // SAFETY: as in `slots`, after the last of them.
        unsafe { &*((self.slots as *const Slot).add(SLOTS).cast()) }
    }

    /// The slot of this container, taking a free or long abandoned one the first time.
    fn slot(&self, now: u64) -> Option<&Slot> {
        let slots = self.slots();
        let held = self.mine.load(Relaxed) as usize;
        if slots
            .get(held)
            .is_some_and(|s| s.owner.load(Relaxed) == self.owner)
        {
            return slots.get(held);
        }
        let claim = |i: usize, from: u64| {
            slots[i]
                .owner
                .compare_exchange(from, self.owner, Relaxed, Relaxed)
                .is_ok()
        };
        let found = slots
            .iter()
            .position(|s| s.owner.load(Relaxed) == self.owner)
            .or_else(|| (0..SLOTS).find(|&i| claim(i, 0)))
            .or_else(|| {
                (0..SLOTS).find(|&i| {
                    let old = slots[i].owner.load(Relaxed);
                    now.saturating_sub(slots[i].seen.load(Relaxed)) > 60_000 && claim(i, old)
                })
            })?;
        self.mine.store(found as u32, Relaxed);
        slots.get(found)
    }

    /// The virtual time of the slowest other container doing I/O, and whether weights differ.
    fn others(&self, now: u64, weight: u64) -> (Option<u64>, bool) {
        let mut slowest = None;
        let mut differ = false;
        for s in self.slots() {
            let owner = s.owner.load(Relaxed);
            if owner == 0
                || owner == self.owner
                || now.saturating_sub(s.seen.load(Relaxed)) > ACTIVE_MS
            {
                continue;
            }
            let time = s.time.load(Relaxed);
            slowest = Some(slowest.map_or(time, |t: u64| t.min(time)));
            differ |= s.weight.load(Relaxed) != weight;
        }
        (slowest, differ)
    }
}

impl Table {
    /// Accounts one operation at `now`: the virtual time the container of `slot` comes to, and
    /// whether another one that does I/O has another weight.
    fn account(&self, slot: &Slot, now: u64, bytes: u64, weight: u64) -> (u64, bool) {
        let idle = now.saturating_sub(slot.seen.load(Relaxed)) > ACTIVE_MS;
        slot.weight.store(weight, Relaxed);
        slot.seen.store(now, Relaxed);
        let (slowest, differ) = self.others(now, weight);
        match slowest {
            // Equal weights need no waiting, and leave no debt for when they stop being equal.
            Some(t) if !differ => slot.time.store(t, Relaxed),
            // A container coming back does not claim what it did not use meanwhile. The others
            // may be between two operations, and not seen.
            _ if idle => {
                slot.time.fetch_max(self.clock().load(Relaxed), Relaxed);
            }
            _ => {}
        }
        let cost = (bytes + PER_OP).saturating_mul(1000) / weight.max(1);
        let start = slot.time.fetch_add(cost, Relaxed);
        let clock = slowest.map_or(start, |t| t.min(start));
        self.clock().fetch_max(clock, Relaxed);
        (start + cost, differ)
    }
}

/// Accounts one operation of `bytes` of a container of this weight, waiting while it is ahead
/// of its share.
pub fn share(bytes: u64, weight: u64) {
    let Some(table) = table() else { return };
    // SAFETY: no arguments.
    let tick = || unsafe { GetTickCount64() };
    let mut now = tick();
    let Some(slot) = table.slot(now) else { return };
    let (time, differ) = table.account(slot, now, bytes, weight);
    if !differ {
        return;
    }
    let deadline = now + 1000;
    while now < deadline {
        match table.others(now, weight).0 {
            Some(t) if time > t.saturating_add(WINDOW) => {}
            _ => return,
        }
        std::thread::sleep(Duration::from_millis(1));
        now = tick();
        slot.seen.store(now, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One container reads for long, and another starts while the first is between two reads.
    #[test]
    fn what_was_read_alone_is_no_debt() {
        let memory = vec![0u64; SLOTS * size_of::<Slot>() / 8 + 1];
        let of = |owner| Table {
            slots: memory.as_ptr() as u64,
            owner,
            mine: AtomicU32::new(u32::MAX),
        };
        let (heavy, light) = (of(1), of(2));
        let mut now = 1000;
        let mut far = 0;
        for _ in 0..100 {
            now += 1;
            far = heavy
                .account(heavy.slot(now).unwrap(), now, 32 << 20, 800)
                .0;
        }
        now += ACTIVE_MS + 1;
        let slot = light.slot(now).unwrap();
        light.account(slot, now, 4096, 100);
        light.account(slot, now, 4096, 100);
        let slowest = slot.time.load(Relaxed);
        assert!(far <= slowest + WINDOW, "{far} waits for {slowest}");
    }
}
