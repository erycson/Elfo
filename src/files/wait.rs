//! Descriptor readiness (poll, select, epoll). Windows offers no single wait over
//! pipe, console and file: the loader polls each one without blocking.

use super::{Fd, O_CLOEXEC, Table, install, pipe, with};
use crate::afd;
use crate::sys::errno::{EBADF, EEXIST, EINVAL, ENOENT, EPERM};
use std::collections::{BTreeMap, HashSet};
use std::os::windows::io::AsRawHandle;
use std::sync::{Arc, Mutex};

pub const POLLIN: u32 = 0x1;
pub const POLLOUT: u32 = 0x4;
pub const POLLERR: u32 = 0x8;
pub const POLLHUP: u32 = 0x10;
pub const POLLNVAL: u32 = 0x20;
const POLLRDNORM: u32 = 0x40;
const POLLWRNORM: u32 = 0x100;

const EPOLLONESHOT: u32 = 1 << 30;
const EPOLLET: u32 = 1 << 31;
const CTL_ADD: u64 = 1;
const CTL_DEL: u64 = 2;
const CTL_MOD: u64 = 3;

const READ: u32 = POLLIN | POLLRDNORM;
const WRITE: u32 = POLLOUT | POLLWRNORM;

/// Registration of a descriptor in an epoll.
#[derive(Clone, Copy)]
pub struct Interest {
    events: u32,
    data: u64,
    /// Readiness already reported (for EPOLLET).
    seen: u32,
    /// EPOLLONESHOT already fired: parked until the next MOD.
    stopped: bool,
}

/// The set of an epoll; shared by the duplicates of the descriptor.
pub type Set = Arc<Mutex<BTreeMap<u64, Interest>>>;

fn lock(c: &Set) -> std::sync::MutexGuard<'_, BTreeMap<u64, Interest>> {
    c.lock().expect("epoll mutex poisoned")
}

fn from(e: &Fd) -> u32 {
    match e {
        Fd::Pipe {
            f, write: false, ..
        } => pipe::ready_read(f.as_raw_handle()),
        Fd::Pipe { f, .. } => pipe::ready_write(f.as_raw_handle()),
        Fd::Stdin => pipe::ready_input(),
        Fd::Socket(s) => s.ready(),
        Fd::Pty(p) => p.ready(),
        Fd::Stdout | Fd::Stderr => WRITE,
        // An epoll inside another: the inner set is not walked here.
        Fd::Epoll(_) => 0,
        Fd::Signals(m, _) => {
            if crate::signals::pending_in(m.load(std::sync::atomic::Ordering::Relaxed)) {
                READ
            } else {
                0
            }
        }
        Fd::Object(o) => {
            let (read, write) = o.ready();
            (if read { READ } else { 0 }) | (if write { WRITE } else { 0 })
        }
        Fd::File { .. } | Fd::Ram { .. } | Fd::Dir { .. } | Fd::Mem { .. } | Fd::Dev { .. } => {
            READ | WRITE
        }
    }
}

fn from_fd(t: &Table, fd: u64) -> u32 {
    match t.fds.get(fd as usize) {
        Some(Some(e)) => from(e),
        _ => POLLNVAL,
    }
}

/// Ready events of `fd` (`POLLNVAL` if it is not open).
pub fn readiness(fd: u64) -> u32 {
    with(|t| from_fd(t, fd))
}

/// The sockets behind `(fd, wanted events)` pairs, to sleep on.
pub fn watch_fds(wanted: &[(u64, u32)]) -> Vec<afd::Watch> {
    with(|t| {
        let mut out = Vec::new();
        for &(fd, wants) in wanted {
            if let Some(Some(Fd::Socket(s))) = t.fds.get(fd as usize) {
                s.watch(wants, &mut out);
            }
        }
        out
    })
}

/// Of these descriptors, the sockets that have nothing to report: found with a single call, so
/// that only the others are looked at one by one.
fn quiet(t: &Table, wanted: &[(u64, u32)]) -> HashSet<u64> {
    let mut watches = Vec::new();
    let mut sockets = Vec::new();
    for &(fd, wants) in wanted {
        if let Some(Some(Fd::Socket(s))) = t.fds.get(fd as usize) {
            let first = watches.len();
            s.watch(wants, &mut watches);
            if watches.len() > first {
                sockets.push((fd, first, watches.len()));
            }
        }
    }
    // With a few sockets the plain look costs the same.
    if sockets.len() < 4 {
        return HashSet::new();
    }
    let Some(ready) = afd::ready(&watches) else {
        return HashSet::new();
    };
    let ready: HashSet<usize> = ready.into_iter().collect();
    sockets
        .into_iter()
        .filter(|&(_, a, b)| !watches[a..b].iter().any(|w| ready.contains(&w.socket)))
        .map(|(fd, ..)| fd)
        .collect()
}

/// Ready events of several `(fd, wanted)` pairs at once, in the same order.
pub fn readiness_of(wanted: &[(u64, u32)]) -> Vec<u32> {
    with(|t| {
        let quiet = quiet(t, wanted);
        wanted
            .iter()
            .map(|&(fd, _)| {
                if quiet.contains(&fd) {
                    0
                } else {
                    from_fd(t, fd)
                }
            })
            .collect()
    })
}

/// The sockets of an epoll. An edge already reported is not waited for again.
pub fn watch_set(epfd: u64) -> Vec<afd::Watch> {
    let wanted: Vec<(u64, u32)> = with(|t| {
        let Ok(c) = set(t, epfd) else {
            return Vec::new();
        };
        lock(&c)
            .iter()
            .filter(|(_, i)| !i.stopped)
            .map(|(&fd, i)| {
                let seen = if i.events & EPOLLET != 0 { i.seen } else { 0 };
                (fd, i.events & !seen)
            })
            .collect()
    });
    watch_fds(&wanted)
}

/// The descriptor was closed or reused: remove it from every set.
pub(super) fn forget(t: &Table, fd: u64) {
    super::sigio::forget(fd);
    for e in t.fds.iter().flatten() {
        if let Fd::Epoll(c) = e {
            lock(c).remove(&fd);
        }
    }
}

/// epoll_create1.
pub fn create(flags: u64) -> i64 {
    if flags & !O_CLOEXEC != 0 {
        return -EINVAL;
    }
    with(|t| {
        let fd = install(&mut t.fds, Fd::Epoll(Set::default()));
        if fd >= 0 {
            if flags & O_CLOEXEC != 0 {
                t.cloexec.insert(fd as usize);
            } else {
                t.cloexec.remove(&(fd as usize));
            }
        }
        fd
    })
}

fn set(t: &Table, epfd: u64) -> Result<Set, i64> {
    match t.fds.get(epfd as usize) {
        Some(Some(Fd::Epoll(c))) => Ok(Arc::clone(c)),
        Some(Some(_)) => Err(-EINVAL),
        _ => Err(-EBADF),
    }
}

/// epoll_ctl; `event` is (events, data) for ADD and MOD.
pub fn control(epfd: u64, op: u64, fd: u64, event: (u32, u64)) -> i64 {
    with(|t| {
        let c = match set(t, epfd) {
            Ok(c) => c,
            Err(e) => return e,
        };
        match t.fds.get(fd as usize) {
            // Regular files and directories do not go into epoll.
            Some(Some(Fd::File { .. } | Fd::Ram { .. } | Fd::Dir { .. })) => return -EPERM,
            Some(Some(_)) => {}
            _ => return -EBADF,
        }
        if fd == epfd {
            return -EINVAL;
        }
        let mut m = lock(&c);
        let new = Interest {
            events: event.0,
            data: event.1,
            seen: 0,
            stopped: false,
        };
        match op {
            CTL_ADD if m.contains_key(&fd) => -EEXIST,
            CTL_MOD | CTL_DEL if !m.contains_key(&fd) => -ENOENT,
            CTL_ADD | CTL_MOD => {
                m.insert(fd, new);
                0
            }
            CTL_DEL => {
                m.remove(&fd);
                0
            }
            _ => -EINVAL,
        }
    })
}

/// Up to `max` ready events, as (events, data).
pub fn collect(epfd: u64, max: usize) -> Result<Vec<(u32, u64)>, i64> {
    with(|t| {
        let c = set(t, epfd)?;
        let mut output = Vec::new();
        let mut set = lock(&c);
        let wanted: Vec<(u64, u32)> = set
            .iter()
            .filter(|(_, i)| !i.stopped)
            .map(|(&fd, i)| (fd, i.events))
            .collect();
        let quiet = quiet(t, &wanted);
        for (&fd, i) in set.iter_mut() {
            if output.len() == max {
                break;
            }
            if i.stopped {
                continue;
            }
            let now = if quiet.contains(&fd) {
                0
            } else {
                from_fd(t, fd) & (i.events | POLLERR | POLLHUP)
            };
            let new = if i.events & EPOLLET != 0 {
                now & !i.seen
            } else {
                now
            };
            i.seen = now;
            if new != 0 {
                output.push((now, i.data));
                i.stopped = i.events & EPOLLONESHOT != 0;
            }
        }
        Ok(output)
    })
}
