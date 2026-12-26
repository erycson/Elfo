//! futex: wait queues in the loader's memory; each thread sleeps on its own event.
//!
//! Across `fork` processes (futex without `FUTEX_PRIVATE_FLAG`) each process has its own queue: a
//! waiter also listens to the bell of the word, which every waker rings, and looks at the word
//! again. It wakes up from time to time as well, which Linux allows (spurious wakeup).

use crate::sys::clock;
use crate::sys::errno::{
    EAGAIN, EFAULT, EINTR, EINVAL, ENOSYS, EPERM, ERESTART, ERESTART_RESTARTBLOCK, ETIMEDOUT,
};
use crate::{bell, mem, process, signals, threads};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const WAIT: u64 = 0;
const WAKE: u64 = 1;
const REQUEUE: u64 = 3;
const CMP_REQUEUE: u64 = 4;
const WAKE_OP: u64 = 5;
const LOCK_PI: u64 = 6;
const UNLOCK_PI: u64 = 7;
const TRYLOCK_PI: u64 = 8;
const WAIT_BITSET: u64 = 9;
const WAKE_BITSET: u64 = 10;
const PRIVATE: u64 = 128;
const CLOCK_REAL: u64 = 256;
const ALL: u32 = u32::MAX;

const WITH_WAIT: u32 = 0x8000_0000;
const OWNER_DIED: u32 = 0x4000_0000;
const MASK_TID: u32 = 0x3fff_ffff;

struct Wait {
    thread: usize,
    mask: u32,
    awake: AtomicBool,
}

static QUEUE: Mutex<Vec<(u64, Arc<Wait>)>> = Mutex::new(Vec::new());

fn queue() -> MutexGuard<'static, Vec<(u64, Arc<Wait>)>> {
    QUEUE.lock().expect("futex mutex poisoned")
}

/// In the fork child nobody is waiting.
pub fn in_child() {
    queue().clear();
}

/// # Safety
/// `addr` points to an aligned guest u32.
unsafe fn word<'a>(addr: u64) -> &'a AtomicU32 {
    // SAFETY: guaranteed by the caller.
    unsafe { AtomicU32::from_ptr(addr as *mut u32) }
}

fn validate(addr: u64) -> Result<(), i64> {
    match addr {
        0 => Err(-EFAULT),
        a if !a.is_multiple_of(4) => Err(-EINVAL),
        _ => Ok(()),
    }
}

/// The bell of the word at `addr`. The processes may have it mapped at different addresses, of
/// which only the place in the page is the same.
fn bell_of(addr: u64) -> u32 {
    bell::of(addr & 0xfff | 1 << 63)
}

fn remove(e: &Arc<Wait>) -> bool {
    let mut f = queue();
    let before = f.len();
    f.retain(|(_, x)| !Arc::ptr_eq(x, e));
    f.len() != before
}

/// Sleeps on the queue of `addr` while the value is `val`.
fn wait(
    addr: u64,
    val: u32,
    mask: u32,
    deadline: Option<Duration>,
    between_processes: bool,
) -> i64 {
    let start = Instant::now();
    let deadline = match signals::resumes() {
        Some(end) => Some(end.saturating_duration_since(start)),
        None => deadline,
    };
    let e = Arc::new(Wait {
        thread: threads::index(),
        mask,
        awake: AtomicBool::new(false),
    });
    {
        let mut f = queue();
        // SAFETY: validated by the caller.
        if unsafe { word(addr) }.load(Ordering::SeqCst) != val {
            return -EAGAIN;
        }
        f.push((addr, Arc::clone(&e)));
    }
    let listening = between_processes.then(|| bell::listen(bell_of(addr)));
    loop {
        // Before looking at the word: a wake that comes after the look rings again.
        if let Some(l) = &listening {
            l.reset();
        }
        if e.awake.load(Ordering::SeqCst) {
            return 0;
        }
        if threads::dying() || signals::delivery() {
            return match (remove(&e), deadline) {
                (false, _) => 0,
                (true, None) => -ERESTART,
                (true, Some(d)) => signals::cut_until(start.checked_add(d)),
            };
        }
        let passed = start.elapsed();
        if deadline.is_some_and(|p| passed >= p) {
            return if remove(&e) { -ETIMEDOUT } else { 0 };
        }
        let mut step = deadline.map_or(Duration::from_secs(60), |p| p - passed);
        if between_processes {
            // SAFETY: validated by the caller.
            let changed = unsafe { word(addr) }.load(Ordering::SeqCst) != val;
            if changed || passed >= Duration::from_millis(10) {
                remove(&e);
                return 0;
            }
            step = step.min(Duration::from_millis(1));
        }
        let bells: Vec<_> = listening.iter().flat_map(|l| l.handles()).collect();
        signals::sleep_or(step, &bells);
    }
}

fn wake_with(f: &mut Vec<(u64, Arc<Wait>)>, addr: u64, how_many: u32, mask: u32) -> i64 {
    let mut n = 0;
    f.retain(|(a, e)| {
        if n >= how_many || *a != addr || e.mask & mask == 0 {
            return true;
        }
        e.awake.store(true, Ordering::SeqCst);
        threads::wake(e.thread);
        n += 1;
        false
    });
    i64::from(n)
}

pub fn wake(addr: u64, how_many: u32) -> i64 {
    wake_with(&mut queue(), addr, how_many, ALL)
}

/// FUTEX_WAKE_OP: modifies `addr2`, wakes `addr` and, depending on the old value, also `addr2`.
fn wake_op(addr: u64, n: u32, n2: u32, addr2: u64, op: u32) -> i64 {
    let (kind, cmp) = (op >> 28, (op >> 24) & 0xf);
    // The arguments are 12-bit signed values.
    let extend = |v: u32| ((v << 20) as i32) >> 20;
    let mut arg = extend((op >> 12) & 0xfff);
    let compared = extend(op & 0xfff);
    if kind & 8 != 0 {
        arg = 1i32.wrapping_shl(arg as u32);
    }
    let mut f = queue();
    // SAFETY: validated by the caller.
    let p = unsafe { word(addr2) };
    let arg = arg as u32;
    let old = match kind & 7 {
        0 => p.swap(arg, Ordering::SeqCst),
        1 => p.fetch_add(arg, Ordering::SeqCst),
        2 => p.fetch_or(arg, Ordering::SeqCst),
        3 => p.fetch_and(!arg, Ordering::SeqCst),
        4 => p.fetch_xor(arg, Ordering::SeqCst),
        _ => return -ENOSYS,
    } as i32;
    let holds = match cmp {
        0 => old == compared,
        1 => old != compared,
        2 => old < compared,
        3 => old <= compared,
        4 => old > compared,
        5 => old >= compared,
        _ => return -ENOSYS,
    };
    let mut total = wake_with(&mut f, addr, n, ALL);
    if holds {
        total += wake_with(&mut f, addr2, n2, ALL);
    }
    total
}

/// Priority-inheritance mutex: only the locking part here (Windows does not allow priority inheritance).
fn lock_pi(addr: u64, attempt: bool, deadline: Option<Duration>, between: bool) -> i64 {
    // SAFETY: validated by the caller.
    let p = unsafe { word(addr) };
    let self_pid = threads::gettid();
    let start = Instant::now();
    loop {
        let v = p.load(Ordering::SeqCst);
        if v & MASK_TID == 0 {
            let new = self_pid | (v & (WITH_WAIT | OWNER_DIED));
            if p.compare_exchange(v, new, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return 0;
            }
            continue;
        }
        if attempt {
            return -EAGAIN;
        }
        let marked = v | WITH_WAIT;
        if v != marked
            && p.compare_exchange(v, marked, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
        {
            continue;
        }
        let remain = deadline.map(|t| t.saturating_sub(start.elapsed()));
        match wait(addr, marked, ALL, remain, between) {
            r if matches!(-r, ETIMEDOUT | ERESTART | EINTR | ERESTART_RESTARTBLOCK) => return r,
            _ => {}
        }
    }
}

fn release_pi(addr: u64, between: bool) -> i64 {
    // SAFETY: validated by the caller.
    let p = unsafe { word(addr) };
    if p.load(Ordering::SeqCst) & MASK_TID != threads::gettid() {
        return -EPERM;
    }
    p.store(0, Ordering::SeqCst);
    if wake(addr, 1) == 0 && between {
        bell::sound(bell_of(addr));
    }
    0
}

/// # Safety
/// `ts` is null or points to a guest struct timespec.
unsafe fn read_deadline(ts: u64) -> Result<Option<Duration>, i64> {
    if ts == 0 {
        return Ok(None);
    }
    // SAFETY: guaranteed by the caller.
    let (s, n) = unsafe { (mem::read(ts, 8) as i64, mem::read(ts + 8, 8)) };
    if s < 0 || n >= 1_000_000_000 {
        return Err(-EINVAL);
    }
    Ok(Some(Duration::new(s as u64, n as u32)))
}

/// futex(uaddr, op, val, timeout | val2, uaddr2, val3).
pub fn futex(addr: u64, op: u64, val: u64, deadline: u64, addr2: u64, val3: u64) -> i64 {
    if let Err(e) = validate(addr) {
        return e;
    }
    let cmd = op & 0x7f;
    let between = op & PRIVATE == 0 && process::has_relatives();
    let val = val as u32;
    // An absolute deadline becomes the time remaining from now.
    let absolute = |clock_id: u64| {
        // SAFETY: guest timespec.
        unsafe { read_deadline(deadline) }
            .map(|p| p.map(|end| end.saturating_sub(clock(clock_id).unwrap_or_default())))
    };
    let clock_id = if op & CLOCK_REAL != 0 { 0 } else { 1 };
    let two = || validate(addr2);
    let r = match cmd {
        // SAFETY: guest timespec, relative.
        WAIT => unsafe { read_deadline(deadline) }.map(|p| wait(addr, val, ALL, p, between)),
        WAIT_BITSET if val3 as u32 == 0 => Err(-EINVAL),
        WAIT_BITSET => absolute(clock_id).map(|p| wait(addr, val, val3 as u32, p, between)),
        WAKE => Ok(wake(addr, val)),
        WAKE_BITSET if val3 as u32 == 0 => Err(-EINVAL),
        WAKE_BITSET => Ok(wake_with(&mut queue(), addr, val, val3 as u32)),
        REQUEUE | CMP_REQUEUE => two().and_then(|()| {
            let mut f = queue();
            // SAFETY: validated above.
            if cmd == CMP_REQUEUE && unsafe { word(addr) }.load(Ordering::SeqCst) != val3 as u32 {
                return Err(-EAGAIN);
            }
            let mut n = wake_with(&mut f, addr, val, ALL);
            let mut change = deadline as u32;
            for (a, _) in f.iter_mut() {
                if *a == addr && change > 0 {
                    *a = addr2;
                    change -= 1;
                    n += 1;
                }
            }
            Ok(n)
        }),
        WAKE_OP => two().map(|()| wake_op(addr, val, deadline as u32, addr2, val3 as u32)),
        // The LOCK_PI deadline is absolute, in CLOCK_REALTIME.
        LOCK_PI => absolute(0).map(|p| lock_pi(addr, false, p, between)),
        TRYLOCK_PI => Ok(lock_pi(addr, true, None, between)),
        UNLOCK_PI => Ok(release_pi(addr, between)),
        _ => Err(-ENOSYS),
    };
    // Whoever waits in another process is in its own queue. What was woken here may be all that
    // was asked for.
    let wakes = matches!(cmd, WAKE | WAKE_BITSET | REQUEUE | CMP_REQUEUE | WAKE_OP);
    if between && wakes && r.is_ok_and(|n| cmd == WAKE_OP || n < i64::from(val)) {
        bell::sound(bell_of(addr));
        if cmd == WAKE_OP {
            bell::sound(bell_of(addr2));
        }
    }
    r.unwrap_or_else(|e| e)
}

/// Thread dying while holding robust locks: marks the owner dead and wakes the waiters.
pub fn died(head: u64, tid: u32) {
    if head == 0 {
        return;
    }
    // SAFETY: struct robust_list_head registered by the guest.
    let (mut no, offset, pending) = unsafe {
        (
            mem::read(head, 8),
            mem::read(head + 8, 8),
            mem::read(head + 16, 8),
        )
    };
    let release = |no: u64| {
        let addr = no.wrapping_add(offset);
        if validate(addr).is_err() {
            return;
        }
        // SAFETY: robust mutex word, inside the guest's structure.
        let p = unsafe { word(addr) };
        let v = p.load(Ordering::SeqCst);
        if v & MASK_TID == tid {
            p.store((v & WITH_WAIT) | OWNER_DIED, Ordering::SeqCst);
            if v & WITH_WAIT != 0 && wake(addr, 1) == 0 && process::has_relatives() {
                bell::sound(bell_of(addr));
            }
        }
    };
    // The kernel also limits the list size, to guard against cycles.
    for _ in 0..2048 {
        if no == 0 || no == head {
            break;
        }
        // SAFETY: node of the guest's list.
        let next = unsafe { mem::read(no, 8) };
        if no != pending {
            release(no);
        }
        no = next;
    }
    if pending != 0 {
        release(pending);
    }
}
