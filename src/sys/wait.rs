//! poll, ppoll, select, pselect6 and epoll.

use super::errno::{EFAULT, EINTR, EINVAL, ERESTARTNOHAND};
use crate::files::wait::{self, POLLERR, POLLHUP, POLLIN, POLLNVAL, POLLOUT};
use crate::{afd, bell, mem, signals, threads};
use std::cell::Cell;
use std::time::{Duration, Instant};

const MAX_DESCRIPTORS: u64 = 4096;

/// Yields before sleeping when nothing to sleep on would wake: pipes and the console say nothing.
const SPINS: u32 = 64;

thread_local! {
    /// Waits left before spinning is tried again, after it found nothing.
    static NO_SPIN: Cell<u32> = const { Cell::new(0) };
}

/// How long to sleep before looking again, after waiting for `passed`. When something wakes the sleeper
/// anyway, a look only finds what nobody announces (the other end belongs to a program that was
/// ended, or to one outside the container): it comes at most a quarter late, and a program that only
/// waits is not charged for a thousand looks per second.
fn next_look(passed: Duration, deaf: bool) -> Duration {
    const SHORTEST: Duration = Duration::from_millis(1);
    const LONGEST: Duration = Duration::from_millis(10);
    if deaf && passed < Duration::from_secs(1) {
        SHORTEST
    } else {
        (passed / 4).clamp(SHORTEST, LONGEST)
    }
}

/// Repeats `check` until there is a result, the deadline passes (`None`) or a signal runs a
/// handler. `watch` names what should wake it before the next timed look.
fn until<T>(
    deadline: Option<Duration>,
    watch: impl Fn() -> wait::Watched,
    mut check: impl FnMut() -> Option<T>,
) -> Result<Option<T>, i64> {
    let start = Instant::now();
    let mut turns = 0u32;
    // Wakes by a socket that brought no result: past a few, only the timer is trusted.
    let mut false_wakes = 0u32;
    let mut watches = None;
    let mut spins = 0;
    let mut listening: Option<bell::Listening> = None;
    loop {
        if let Some(l) = &listening {
            l.reset();
        }
        if let Some(r) = check() {
            if (2..=spins).contains(&turns.saturating_add(1)) {
                NO_SPIN.set(0);
            }
            return Ok(Some(r));
        }
        if signals::delivery() {
            return Err(-EINTR);
        }
        let passed = start.elapsed();
        if deadline.is_some_and(|p| passed >= p) {
            return Ok(None);
        }
        // With sockets the sleep ends on traffic, and signals end any sleep: there is no
        // reason to spend CPU quota spinning. Without sockets it first only yields, which
        // answers fastest; when everything watched wakes a sleeper anyway, only as long as
        // yielding has been finding something.
        turns += 1;
        let watched = &*watches.get_or_insert_with(&watch);
        if watched.sockets.is_empty() {
            if turns == 1 {
                spins = SPINS;
                if !watched.deaf {
                    let skip = NO_SPIN.get();
                    NO_SPIN.set(skip.saturating_sub(1));
                    if skip != 0 {
                        spins = 0;
                    }
                }
            }
            if turns < spins {
                if threads::yield_briefly() {
                    continue;
                }
                spins = 0;
            }
            if turns == spins && !watched.deaf {
                NO_SPIN.set(15);
            }
        }
        // Writers only ring for who is listening: after saying so, look once more, but only at
        // what they write to.
        if watched.bells != 0 && listening.is_none() {
            let l = listening.insert(bell::listen(watched.bells));
            l.reset();
            if wait::rang(watched) {
                continue;
            }
        }
        let step = next_look(passed, watched.deaf);
        let step = deadline.map_or(step, |p| step.min(p - passed));
        let bells: Vec<_> = listening.iter().flat_map(|l| l.handles()).collect();
        if false_wakes > 4 {
            signals::sleep_or(step, &bells);
        } else if afd::wait(&watched.sockets, &bells, step) {
            false_wakes += 1;
        }
    }
}

/// # Safety
/// `ts` is null or points to 16 bytes of the guest.
unsafe fn read_pair(ts: u64, fraction_by_second: u64) -> Result<Option<Duration>, i64> {
    if ts == 0 {
        return Ok(None);
    }
    // SAFETY: guaranteed by the caller.
    let (s, f) = unsafe { (mem::read(ts, 8) as i64, mem::read(ts + 8, 8) as i64) };
    if s < 0 || f < 0 || f as u64 >= fraction_by_second {
        return Err(-EINVAL);
    }
    let nano = f as u64 * (1_000_000_000 / fraction_by_second);
    Ok(Some(Duration::new(s as u64, nano as u32)))
}

fn query(fds: u64, n: u64, deadline: Option<Duration>) -> i64 {
    if n > MAX_DESCRIPTORS {
        return -EINVAL;
    }
    if n != 0 && fds == 0 {
        return -EFAULT;
    }
    // `(position, fd, wanted)` of the entries with a descriptor.
    let entries = || -> Vec<(u64, u64, u32)> {
        (0..n)
            .filter_map(|i| {
                let p = fds + 8 * i;
                // SAFETY: the guest's struct pollfd.
                let (fd, wants) = unsafe { (mem::read(p, 4) as i32, mem::read(p + 4, 2) as u32) };
                (fd >= 0).then_some((i, fd as u64, wants))
            })
            .collect()
    };
    let wanted = || -> Vec<(u64, u32)> { entries().iter().map(|e| (e.1, e.2)).collect() };
    let passed = || {
        for i in 0..n {
            // SAFETY: the guest's struct pollfd.
            unsafe { mem::write(fds + 8 * i + 6, 2, 0) };
        }
        let mut ready = 0i64;
        let came = wait::readiness_of(&wanted());
        for ((i, _, wants), came) in entries().into_iter().zip(came) {
            let came = came & (wants | POLLERR | POLLHUP | POLLNVAL);
            // SAFETY: same.
            unsafe { mem::write(fds + 8 * i + 6, 2, u64::from(came)) };
            ready += i64::from(came != 0);
        }
        (ready > 0).then_some(ready)
    };
    let watch = || wait::watch_fds(&wanted());
    match until(deadline, watch, passed) {
        Ok(r) => r.unwrap_or(0),
        Err(e) => e,
    }
}

/// poll(fds, nfds, timeout_ms).
pub fn poll(fds: u64, n: u64, ms: u64) -> i64 {
    let ms = ms as i32;
    let now = Instant::now();
    let deadline = (ms >= 0).then(|| match signals::resumes() {
        Some(end) => end.saturating_duration_since(now),
        None => Duration::from_millis(ms as u64),
    });
    match query(fds, n, deadline) {
        r if r == -EINTR => signals::cut_until(deadline.map(|d| now + d)),
        r => r,
    }
}

/// ppoll(fds, nfds, timespec, sigmask).
pub fn ppoll(fds: u64, n: u64, ts: u64, mask: u64) -> i64 {
    // SAFETY: the guest's timespec.
    let deadline = match unsafe { read_pair(ts, 1_000_000_000) } {
        Ok(p) => p,
        Err(e) => return e,
    };
    let start = Instant::now();
    let ret = signals::with_mask(mask, || no_handler(query(fds, n, deadline)));
    // It goes on with what is left, once its tracer lets it.
    if ret == -ERESTARTNOHAND {
        leftover(ts, deadline, start, 1_000_000_000);
    }
    ret
}

/// These begin again after a stop of a traced thread; `epoll_wait` does not, on Linux either.
fn no_handler(r: i64) -> i64 {
    if r == -EINTR { signals::cut() } else { r }
}

/// select sets: read, write and exception (the latter never becomes ready).
fn select_sets(n: u64, sets: [u64; 3], deadline: Option<Duration>) -> i64 {
    if n > MAX_DESCRIPTORS {
        return -EINVAL;
    }
    let words = n.div_ceil(64) as usize;
    let requests: [Vec<u64>; 3] = sets.map(|c| {
        (0..words)
            // SAFETY: the guest's fd_set with at least `n` bits.
            .map(|i| {
                if c == 0 {
                    0
                } else {
                    unsafe { mem::read(c + 8 * i as u64, 8) }
                }
            })
            .collect()
    });
    let marks = [POLLIN | POLLHUP | POLLERR, POLLOUT | POLLERR, 0];
    let mut hits: [Vec<u64>; 3] = std::array::from_fn(|_| vec![0; words]);
    let mut bad = false;
    let wanted: Vec<(u64, u32)> = (0..n)
        .filter_map(|fd| {
            let (w, b) = ((fd / 64) as usize, 1u64 << (fd % 64));
            if requests.iter().all(|p| p[w] & b == 0) {
                return None;
            }
            let mut wants = 0;
            for (k, mark) in [POLLIN, POLLOUT].into_iter().enumerate() {
                if requests[k][w] & b != 0 {
                    wants |= mark;
                }
            }
            Some((fd, wants))
        })
        .collect();
    let passed = || {
        let mut total = 0i64;
        for (&(fd, _), ready) in wanted.iter().zip(wait::readiness_of(&wanted)) {
            let (w, b) = ((fd / 64) as usize, 1u64 << (fd % 64));
            // An O_PATH descriptor is open, so no EBADF; and Linux counts the EPOLLNVAL its
            // poll gets in every set: ready to read, to write and with an exception.
            let invalid = ready & POLLNVAL != 0;
            if invalid && !crate::files::is_path(fd) {
                bad = true;
                return Some(0);
            }
            for k in 0..3 {
                if requests[k][w] & b != 0 && (invalid || ready & marks[k] != 0) {
                    hits[k][w] |= b;
                    total += 1;
                }
            }
        }
        (total > 0).then_some(total)
    };
    let watch = || wait::watch_fds(&wanted);
    let total = match until(deadline, watch, passed) {
        Ok(r) => r.unwrap_or(0),
        Err(e) => return e,
    };
    if bad {
        return -super::errno::EBADF;
    }
    for (c, v) in sets.into_iter().zip(hits) {
        if c != 0 {
            for (i, x) in v.into_iter().enumerate() {
                // SAFETY: the guest's fd_set.
                unsafe { mem::write(c + 8 * i as u64, 8, x) };
            }
        }
    }
    total
}

/// Linux returns the remaining time in the timeout itself.
fn leftover(ts: u64, deadline: Option<Duration>, start: Instant, fraction: u64) {
    if let Some(p) = deadline
        && !super::proc::sticky_timeouts()
    {
        let rest = p.saturating_sub(start.elapsed());
        let f = u64::from(rest.subsec_nanos()) / (1_000_000_000 / fraction);
        // SAFETY: same struct the deadline was read from.
        unsafe {
            mem::write(ts, 8, rest.as_secs());
            mem::write(ts + 8, 8, f);
        }
    }
}

/// select(nfds, readfds, writefds, exceptfds, timeval).
pub fn select(n: u64, r: u64, w: u64, e: u64, tv: u64) -> i64 {
    // SAFETY: the guest's timeval.
    let deadline = match unsafe { read_pair(tv, 1_000_000) } {
        Ok(p) => p,
        Err(e) => return e,
    };
    let start = Instant::now();
    let ret = no_handler(select_sets(n, [r, w, e], deadline));
    leftover(tv, deadline, start, 1_000_000);
    ret
}

/// pselect6: the sixth argument is {mask pointer, size}.
pub fn pselect6(n: u64, r: u64, w: u64, e: u64, ts: u64, sig: u64) -> i64 {
    // SAFETY: the guest's timespec.
    let deadline = match unsafe { read_pair(ts, 1_000_000_000) } {
        Ok(p) => p,
        Err(e) => return e,
    };
    // SAFETY: the guest's 16-byte struct.
    let mask = if sig == 0 {
        0
    } else {
        unsafe { mem::read(sig, 8) }
    };
    let start = Instant::now();
    let ret = signals::with_mask(mask, || no_handler(select_sets(n, [r, w, e], deadline)));
    leftover(ts, deadline, start, 1_000_000_000);
    ret
}

/// epoll_ctl(epfd, op, fd, event). `struct epoll_event` is 12 bytes on x86-64.
pub fn epoll_ctl(epfd: u64, op: u64, fd: u64, ev: u64) -> i64 {
    const CTL_DEL: u64 = 2;
    if op != CTL_DEL && ev == 0 {
        return -EFAULT;
    }
    let data = if op == CTL_DEL {
        (0, 0)
    } else {
        // SAFETY: the guest's struct epoll_event.
        unsafe { (mem::read(ev, 4) as u32, mem::read(ev + 4, 8)) }
    };
    wait::control(epfd, op, fd, data)
}

/// epoll_wait and epoll_pwait (`mask` 0 in the first).
pub fn epoll_wait(epfd: u64, output: u64, max: u64, ms: u64, mask: u64) -> i64 {
    if max as i32 <= 0 {
        return -EINVAL;
    }
    let ms = ms as i32;
    let deadline = (ms >= 0).then(|| Duration::from_millis(ms as u64));
    let max = (max as usize).min(MAX_DESCRIPTORS as usize);
    signals::with_mask(mask, || {
        let passed = || match wait::collect(epfd, max) {
            Ok(v) if v.is_empty() => None,
            r => Some(r),
        };
        match until(deadline, || wait::watch_set(epfd), passed) {
            Ok(Some(Ok(v))) => {
                for (i, (events, data)) in v.iter().enumerate() {
                    let p = output + 12 * i as u64;
                    // SAFETY: the guest's epoll_event vector with `max` slots.
                    unsafe {
                        mem::write(p, 4, u64::from(*events));
                        mem::write(p + 4, 8, *data);
                    }
                }
                v.len() as i64
            }
            Ok(Some(Err(e))) | Err(e) => e,
            Ok(None) => 0,
        }
    })
}
