//! Descriptor readiness (poll, select, epoll). Windows offers no single wait over
//! pipe, console and file: the loader polls each one without blocking.

use super::{Fd, O_CLOEXEC, Table, install, pipe, with};
use crate::sys::errno::{EBADF, EEXIST, EINVAL, ENOENT, EPERM};
use crate::{afd, bell};
use std::collections::{BTreeMap, HashMap};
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
            f,
            write: false,
            ino,
            ..
        } => {
            let ready = pipe::ready_read(f.as_raw_handle());
            // An unplugged controller reports an error along with the hang-up.
            if ready & POLLHUP != 0 && crate::input::Node::of_ino(*ino).is_some() {
                ready | POLLERR
            } else {
                ready
            }
        }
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

/// What a wait on a set of descriptors can sleep on.
#[derive(Default)]
pub struct Watched {
    pub sockets: Vec<afd::Watch>,
    /// `(fd, wanted)` of the descriptors announced by a bell, and the bells.
    pub belled: Vec<(u64, u32)>,
    pub bells: u32,
    /// Some descriptor wakes nobody: only looking at it again tells.
    pub deaf: bool,
}

/// Sorts `(fd, wanted events)` pairs by what wakes a wait for them.
pub fn watch_fds(wanted: &[(u64, u32)]) -> Watched {
    with(|t| {
        let mut out = Watched::default();
        for &(fd, wants) in wanted {
            let bell = match t.fds.get(fd as usize) {
                Some(Some(Fd::Socket(s))) => {
                    let before = out.sockets.len();
                    s.watch(wants, &mut out.sockets);
                    out.deaf |= out.sockets.len() == before;
                    None
                }
                Some(Some(Fd::Pipe { ino, .. })) => Some(bell::of(*ino)),
                Some(Some(Fd::Object(o))) => {
                    let mask = o.bell();
                    out.deaf |= mask == 0;
                    Some(mask).filter(|&m| m != 0)
                }
                // A signal ends any sleep.
                Some(Some(Fd::Signals(..))) => None,
                _ => {
                    out.deaf = true;
                    None
                }
            };
            if let Some(mask) = bell {
                out.belled.push((fd, wants));
                out.bells |= mask;
            }
        }
        out
    })
}

/// Whether one of the descriptors announced by a bell already has what it is waited for.
pub fn rang(belled: &[(u64, u32)]) -> bool {
    with(|t| {
        belled
            .iter()
            .any(|&(fd, wants)| from_fd(t, fd) & (wants | POLLERR | POLLHUP | POLLNVAL) != 0)
    })
}

/// The readiness of the sockets among these descriptors, asked from the host with a single
/// request however many they are. The descriptors left out are looked at one by one.
fn sockets_of(t: &Table, wanted: &[(u64, u32)]) -> HashMap<u64, u32> {
    let mut watches = Vec::new();
    let mut sockets = Vec::new();
    for &(fd, _) in wanted {
        if let Some(Some(Fd::Socket(s))) = t.fds.get(fd as usize) {
            let first = watches.len();
            if s.ask(&mut watches) {
                sockets.push((fd, s, first, watches.len()));
            }
        }
    }
    let Some(ready) = afd::ready(&watches) else {
        return HashMap::new();
    };
    let mut seen: HashMap<usize, u32> = HashMap::new();
    for (socket, events) in ready {
        *seen.entry(socket).or_default() |= events;
    }
    sockets
        .into_iter()
        .map(|(fd, s, a, b)| {
            let events = watches[a..b].iter().fold(0, |e, w| {
                e | seen.get(&w.socket).map_or(0, |x| x & w.events)
            });
            (fd, s.ready_from(events))
        })
        .collect()
}

/// Ready events of several `(fd, wanted)` pairs at once, in the same order.
pub fn readiness_of(wanted: &[(u64, u32)]) -> Vec<u32> {
    with(|t| {
        let sockets = sockets_of(t, wanted);
        wanted
            .iter()
            .map(|&(fd, _)| sockets.get(&fd).copied().unwrap_or_else(|| from_fd(t, fd)))
            .collect()
    })
}

/// What an epoll can sleep on. An edge already reported is not waited for again.
pub fn watch_set(epfd: u64) -> Watched {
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
        let sockets = sockets_of(t, &wanted);
        for (&fd, i) in set.iter_mut() {
            if output.len() == max {
                break;
            }
            if i.stopped {
                continue;
            }
            let ready = sockets.get(&fd).copied().unwrap_or_else(|| from_fd(t, fd));
            let now = ready & (i.events | POLLERR | POLLHUP);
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
