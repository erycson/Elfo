//! `mlock`, `mlockall` and the rest of `mm/mlock.c`. Nothing leaves memory because of them: what
//! is kept is which mappings are locked, which `/proc` tells, and what Linux refuses.

use super::{
    PAGE, PROT_READ, PROT_WRITE, State, Vma, align_up, divide_vma, join_vmas, state, touch, vmas_em,
};
use crate::sys::errno::{EAGAIN, EINVAL, ENOMEM, EPERM};
use crate::{caps, limits, smaps};

const RLIMIT_MEMLOCK: usize = 8;
const CAP_IPC_LOCK: usize = 14;

const MCL_CURRENT: u64 = 1;
const MCL_FUTURE: u64 = 2;
const MCL_ONFAULT: u64 = 4;
const MLOCK_ONFAULT: u64 = 1;
const MAP_LOCKED: u64 = 0x2000;
/// What Linux maps of a stack to begin with; below it the mapping grows as it is used.
const STACK_BEGINS: u64 = 132 << 10;

/// The bytes that may be locked, or None with `CAP_IPC_LOCK`.
fn limit() -> Option<u64> {
    (!caps::has(CAP_IPC_LOCK)).then(|| limits::rlimit(RLIMIT_MEMLOCK as u64).0)
}

/// `can_do_mlock`.
fn allowed(limit: Option<u64>) -> bool {
    limit != Some(0)
}

/// How much of `[a, b)`, in the mapping at `start`, counts as mapped memory: the stack is reserved
/// whole here, and on Linux is as long as it was ever used.
fn counted(start: u64, v: &Vma, a: u64, b: u64) -> u64 {
    let from = if v.name == "[stack]" {
        let used = smaps::lowest_mapped(start, v.end).unwrap_or(v.end);
        used.min(v.end.saturating_sub(STACK_BEGINS)).max(a)
    } else {
        a
    };
    b.saturating_sub(from)
}

fn total(st: &State) -> u64 {
    st.vmas.iter().map(|(&a, v)| counted(a, v, a, v.end)).sum()
}

fn locked_in(st: &State, a: u64, b: u64) -> u64 {
    vmas_em(st, a, b)
        .into_iter()
        .filter(|k| st.vmas[k].locked)
        .map(|k| {
            let v = &st.vmas[&k];
            counted(k, v, k.max(a), v.end.min(b))
        })
        .sum()
}

/// `VmLck`.
pub(super) fn bytes(st: &State) -> u64 {
    locked_in(st, 0, u64::MAX)
}

/// `VmLck` of the process.
pub fn locked_bytes() -> u64 {
    state(|st| bytes(st))
}

/// Whether `[addr, addr + len)` has a locked page, which `madvise(MADV_DONTNEED)` refuses.
pub(super) fn any(st: &State, a: u64, b: u64) -> bool {
    locked_in(st, a, b) != 0
}

/// Whether `more` bytes to lock are past the limit.
pub(super) fn over(st: &State, more: u64, limit: Option<u64>) -> bool {
    limit.is_some_and(|l| bytes(st).saturating_add(more) > l)
}

/// The limit, for who grows memory that is born locked (`brk`).
pub(super) fn future_limit() -> Option<u64> {
    limit()
}

/// Marks the mappings in `[a, b)`; false if part of the range is not mapped, after marking the
/// part before the hole (`apply_vma_lock_flags`).
pub(super) fn mark(st: &mut State, a: u64, b: u64, locked: bool) -> bool {
    divide_vma(st, a);
    divide_vma(st, b);
    let mut at = a;
    for k in vmas_em(st, a, b) {
        if k > at {
            break;
        }
        let v = st.vmas.get_mut(&k).expect("region registered");
        v.locked = locked;
        at = v.end;
    }
    join_vmas(st, a, b);
    at >= b
}

/// Brings in the pages just locked (`__mm_populate`); one with no access is `ENOMEM`.
pub(super) fn populate(a: u64, b: u64) -> i64 {
    let spans: Vec<(u64, u64, u64)> = state(|st| {
        vmas_em(st, a, b)
            .into_iter()
            .map(|k| {
                let v = &st.vmas[&k];
                (k.max(a), v.end.min(b), v.prot)
            })
            .collect()
    });
    let mut result = 0;
    for (from, to, prot) in spans {
        if prot & (PROT_READ | PROT_WRITE) == 0 {
            result = -ENOMEM;
            continue;
        }
        touch(from, (to - from) as usize);
        for page in (from..to).step_by(PAGE as usize) {
            // SAFETY: a page of a readable mapping of the guest, committed just above.
            unsafe { std::ptr::read_volatile(page as *const u8) };
        }
    }
    result
}

/// `mlock` and `mlock2`.
pub fn mlock(start: u64, len: u64, flags: u64) -> i64 {
    if flags & !MLOCK_ONFAULT != 0 {
        return -EINVAL;
    }
    let limit = limit();
    if !allowed(limit) {
        return -EPERM;
    }
    let len = align_up(len.wrapping_add(start % PAGE), PAGE);
    let start = start & !(PAGE - 1);
    let Some(end) = start.checked_add(len) else {
        return -EINVAL;
    };
    if len == 0 {
        return 0;
    }
    let done = state(|st| {
        // What is locked already counts once.
        if over(st, len - locked_in(st, start, end), limit) {
            return -ENOMEM;
        }
        if mark(st, start, end, true) {
            0
        } else {
            -ENOMEM
        }
    });
    if done != 0 || flags & MLOCK_ONFAULT != 0 {
        return done;
    }
    populate(start, end)
}

pub fn munlock(start: u64, len: u64) -> i64 {
    let len = align_up(len.wrapping_add(start % PAGE), PAGE);
    let start = start & !(PAGE - 1);
    let Some(end) = start.checked_add(len) else {
        return -EINVAL;
    };
    if len == 0 || state(|st| mark(st, start, end, false)) {
        0
    } else {
        -ENOMEM
    }
}

pub fn mlockall(flags: u64) -> i64 {
    if flags == 0 || flags & !(MCL_CURRENT | MCL_FUTURE | MCL_ONFAULT) != 0 || flags == MCL_ONFAULT
    {
        return -EINVAL;
    }
    let limit = limit();
    if !allowed(limit) {
        return -EPERM;
    }
    let spans = state(|st| {
        if flags & MCL_CURRENT != 0 && limit.is_some_and(|l| total(st) > l) {
            return Err(-ENOMEM);
        }
        st.lock_future = flags & MCL_FUTURE != 0;
        st.populate_future = st.lock_future && flags & MCL_ONFAULT == 0;
        let current = flags & MCL_CURRENT != 0;
        // Without MCL_CURRENT what is mapped is unlocked (`apply_mlockall_flags`).
        for v in st.vmas.values_mut() {
            v.locked = current;
        }
        join_vmas(st, 0, u64::MAX - 1);
        Ok(st
            .vmas
            .iter()
            .filter(|(_, v)| current && flags & MCL_ONFAULT == 0 && v.prot != 0)
            .map(|(&a, v)| (v.end - counted(a, v, a, v.end), v.end))
            .collect::<Vec<_>>())
    });
    match spans {
        Ok(spans) => {
            for (a, b) in spans {
                populate(a, b);
            }
            0
        }
        Err(e) => e,
    }
}

pub fn munlockall() -> i64 {
    state(|st| {
        st.lock_future = false;
        st.populate_future = false;
        for v in st.vmas.values_mut() {
            v.locked = false;
        }
        join_vmas(st, 0, u64::MAX - 1);
    });
    0
}

/// `mmap` with what locking adds to it.
pub(super) fn mapping(len: u64, flags: u64, map: impl FnOnce() -> i64) -> i64 {
    let now = flags & MAP_LOCKED != 0;
    let (future, populate_future) = state(|st| (st.lock_future, st.populate_future));
    if now || future {
        let limit = limit();
        if now && !allowed(limit) {
            return -EPERM;
        }
        if state(|st| over(st, align_up(len, PAGE), limit)) {
            return -EAGAIN;
        }
    }
    let at = map();
    if at > 0 && len != 0 && (now || future) {
        let (a, b) = (at as u64, at as u64 + align_up(len, PAGE));
        state(|st| mark(st, a, b, true));
        if now || populate_future {
            // A mapping with no access stays locked and empty.
            populate(a, b);
        }
    }
    at
}

/// Whether `mremap` may grow the mapping at `old` by `extra` bytes, if it is locked.
pub(super) fn may_grow(old: u64, extra: u64) -> bool {
    let limit = limit();
    !state(|st| any(st, old, old + PAGE) && over(st, extra, limit))
}

/// A forked child has nothing locked (`dup_mmap`).
pub(super) fn in_child() {
    munlockall();
}
