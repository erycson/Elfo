//! poll, ppoll, select, pselect6 e epoll.

use super::errno::{EFAULT, EINTR, EINVAL};
use crate::files::wait::{self, POLLERR, POLLHUP, POLLIN, POLLNVAL, POLLOUT};
use crate::{mem, signals};
use std::time::{Duration, Instant};

const MAX_DESCRIPTORS: u64 = 4096;

/// Repete `check` até haver resultado, o prazo acabar (`None`) ou um sinal rodar um handler.
fn until<T>(
    deadline: Option<Duration>,
    mut check: impl FnMut() -> Option<T>,
) -> Result<Option<T>, i64> {
    let start = Instant::now();
    let mut turns = 0u32;
    loop {
        if let Some(r) = check() {
            return Ok(Some(r));
        }
        if signals::delivery() {
            return Err(-EINTR);
        }
        let passed = start.elapsed();
        if deadline.is_some_and(|p| passed >= p) {
            return Ok(None);
        }
        // Primeiro só cede a vez (resposta rápida em pipelines); depois dorme.
        turns += 1;
        if turns < 64 {
            std::thread::yield_now();
            continue;
        }
        let step = if passed < Duration::from_secs(1) {
            Duration::from_millis(1)
        } else {
            Duration::from_millis(10)
        };
        signals::sleep(deadline.map_or(step, |p| step.min(p - passed)));
    }
}

/// # Safety
/// `ts` é nulo ou aponta para 16 bytes do convidado.
unsafe fn read_pair(ts: u64, fraction_by_second: u64) -> Result<Option<Duration>, i64> {
    if ts == 0 {
        return Ok(None);
    }
    // SAFETY: garantido por quem chama.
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
    let passed = || {
        let mut ready = 0i64;
        for i in 0..n {
            let p = fds + 8 * i;
            // SAFETY: struct pollfd do convidado.
            let (fd, wants) = unsafe { (mem::read(p, 4) as i32, mem::read(p + 4, 2) as u32) };
            let came = if fd < 0 {
                0
            } else {
                wait::readiness(fd as u64) & (wants | POLLERR | POLLHUP | POLLNVAL)
            };
            // SAFETY: idem.
            unsafe { mem::write(p + 6, 2, u64::from(came)) };
            ready += i64::from(came != 0);
        }
        (ready > 0).then_some(ready)
    };
    match until(deadline, passed) {
        Ok(r) => r.unwrap_or(0),
        Err(e) => e,
    }
}

/// poll(fds, nfds, timeout_ms).
pub fn poll(fds: u64, n: u64, ms: u64) -> i64 {
    let ms = ms as i32;
    query(fds, n, (ms >= 0).then(|| Duration::from_millis(ms as u64)))
}

/// ppoll(fds, nfds, timespec, sigmask).
pub fn ppoll(fds: u64, n: u64, ts: u64, mask: u64) -> i64 {
    // SAFETY: timespec do convidado.
    let deadline = match unsafe { read_pair(ts, 1_000_000_000) } {
        Ok(p) => p,
        Err(e) => return e,
    };
    signals::with_mask(mask, || query(fds, n, deadline))
}

/// Conjuntos de select: leitura, escrita e exceção (este nunca fica pronto).
fn select_sets(n: u64, sets: [u64; 3], deadline: Option<Duration>) -> i64 {
    if n > MAX_DESCRIPTORS {
        return -EINVAL;
    }
    let words = n.div_ceil(64) as usize;
    let requests: [Vec<u64>; 3] = sets.map(|c| {
        (0..words)
            // SAFETY: fd_set do convidado com ao menos `n` bits.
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
    let passed = || {
        let mut total = 0i64;
        for fd in 0..n {
            let (w, b) = ((fd / 64) as usize, 1u64 << (fd % 64));
            if requests.iter().all(|p| p[w] & b == 0) {
                continue;
            }
            let ready = wait::readiness(fd);
            if ready & POLLNVAL != 0 {
                bad = true;
                return Some(0);
            }
            for k in 0..3 {
                if requests[k][w] & b != 0 && ready & marks[k] != 0 {
                    hits[k][w] |= b;
                    total += 1;
                }
            }
        }
        (total > 0).then_some(total)
    };
    let total = match until(deadline, passed) {
        Ok(r) => r.unwrap_or(0),
        Err(e) => return e,
    };
    if bad {
        return -super::errno::EBADF;
    }
    for (c, v) in sets.into_iter().zip(hits) {
        if c != 0 {
            for (i, x) in v.into_iter().enumerate() {
                // SAFETY: fd_set do convidado.
                unsafe { mem::write(c + 8 * i as u64, 8, x) };
            }
        }
    }
    total
}

/// O Linux devolve no próprio timeout o tempo que sobrou.
fn leftover(ts: u64, deadline: Option<Duration>, start: Instant, fraction: u64) {
    if let Some(p) = deadline {
        let rest = p.saturating_sub(start.elapsed());
        let f = u64::from(rest.subsec_nanos()) / (1_000_000_000 / fraction);
        // SAFETY: mesmo struct de onde o prazo foi lido.
        unsafe {
            mem::write(ts, 8, rest.as_secs());
            mem::write(ts + 8, 8, f);
        }
    }
}

/// select(nfds, readfds, writefds, exceptfds, timeval).
pub fn select(n: u64, r: u64, w: u64, e: u64, tv: u64) -> i64 {
    // SAFETY: timeval do convidado.
    let deadline = match unsafe { read_pair(tv, 1_000_000) } {
        Ok(p) => p,
        Err(e) => return e,
    };
    let start = Instant::now();
    let ret = select_sets(n, [r, w, e], deadline);
    leftover(tv, deadline, start, 1_000_000);
    ret
}

/// pselect6: o sexto argumento é {ponteiro da máscara, tamanho}.
pub fn pselect6(n: u64, r: u64, w: u64, e: u64, ts: u64, sig: u64) -> i64 {
    // SAFETY: timespec do convidado.
    let deadline = match unsafe { read_pair(ts, 1_000_000_000) } {
        Ok(p) => p,
        Err(e) => return e,
    };
    // SAFETY: struct de 16 bytes do convidado.
    let mask = if sig == 0 {
        0
    } else {
        unsafe { mem::read(sig, 8) }
    };
    let start = Instant::now();
    let ret = signals::with_mask(mask, || select_sets(n, [r, w, e], deadline));
    leftover(ts, deadline, start, 1_000_000_000);
    ret
}

/// epoll_ctl(epfd, op, fd, event). `struct epoll_event` tem 12 bytes no x86-64.
pub fn epoll_ctl(epfd: u64, op: u64, fd: u64, ev: u64) -> i64 {
    const CTL_DEL: u64 = 2;
    if op != CTL_DEL && ev == 0 {
        return -EFAULT;
    }
    let data = if op == CTL_DEL {
        (0, 0)
    } else {
        // SAFETY: struct epoll_event do convidado.
        unsafe { (mem::read(ev, 4) as u32, mem::read(ev + 4, 8)) }
    };
    wait::control(epfd, op, fd, data)
}

/// epoll_wait e epoll_pwait (`mask` 0 no primeiro).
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
        match until(deadline, passed) {
            Ok(Some(Ok(v))) => {
                for (i, (events, data)) in v.iter().enumerate() {
                    let p = output + 12 * i as u64;
                    // SAFETY: vetor de epoll_event do convidado com `max` posições.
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
