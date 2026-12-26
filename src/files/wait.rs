//! Descriptor readiness (poll, select, epoll). Windows offers no single wait over
//! pipe, console and file: the loader polls each one without blocking.

use super::{Fd, O_CLOEXEC, Table, install, pipe, with};
use crate::sys::errno::{EBADF, EEXIST, EINVAL, ENOENT, EPERM};
use crate::{afd, bell};
use std::collections::{BTreeMap, HashMap};
use std::os::windows::io::AsRawHandle;
use std::sync::{Arc, Mutex};

mod shared;

pub use shared::KEPT;
pub use shared::to_child;
pub(super) use shared::{Shared, share};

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
    pub(super) events: u32,
    pub(super) data: u64,
    /// Readiness already reported (for EPOLLET).
    pub(super) seen: u32,
    /// EPOLLONESHOT already fired: parked until the next MOD.
    pub(super) stopped: bool,
}

impl Interest {
    /// The events still waited for: an edge already reported is not waited for again.
    fn awaited(&self) -> u32 {
        let seen = if self.events & EPOLLET != 0 {
            self.seen
        } else {
            0
        };
        self.events & !seen
    }

    /// What to report now that the descriptor is `ready`.
    fn report(&mut self, ready: u32) -> Option<(u32, u64)> {
        let now = ready & (self.events | POLLERR | POLLHUP);
        let new = if self.events & EPOLLET != 0 {
            now & !self.seen
        } else {
            now
        };
        self.seen = now;
        if new == 0 {
            return None;
        }
        self.stopped = self.events & EPOLLONESHOT != 0;
        Some((now, self.data))
    }
}

/// A registration that came over `SCM_RIGHTS`: the sender's numbers mean nothing here, so it
/// brings the watched file along.
pub struct Carried {
    /// The sender's descriptor number.
    pub(super) fd: u64,
    pub(super) file: Arc<Fd>,
    pub(super) interest: Interest,
}

/// The registrations of an epoll: of descriptors of this process's table, and carried ones.
#[derive(Default)]
pub struct Interests {
    pub(super) own: BTreeMap<u64, Interest>,
    pub(super) carried: Vec<Carried>,
    /// While more than one process has the set, its registrations are here and not above.
    pub(super) shared: Option<Shared>,
}

/// Epolls inside epolls, as deep as Linux lets them nest.
pub(super) const DEPTH: u32 = 5;

/// The set of an epoll; shared by the duplicates of the descriptor.
pub type Set = Arc<Mutex<Interests>>;

pub(super) fn lock(c: &Set) -> std::sync::MutexGuard<'_, Interests> {
    c.lock().expect("epoll mutex poisoned")
}

/// Whether the descriptor `entry` is of the file that `carried` brought.
fn same_file(carried: &Fd, entry: &Fd) -> bool {
    match (carried, entry) {
        (Fd::Pipe { ino: a, .. }, Fd::Pipe { ino: b, .. }) => a == b,
        _ => std::mem::discriminant(carried) == std::mem::discriminant(entry),
    }
}

fn from(table: &[Option<Fd>], e: &Fd, depth: u32) -> u32 {
    // As for a descriptor that is not open.
    if super::path_fd(e) {
        return POLLNVAL;
    }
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
        Fd::Epoll(set) => peek(table, set, depth),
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
        Fd::Path { .. } => POLLNVAL,
    }
}

/// Whether a wait on `set` would report something: what an epoll that watches it sees. Looks
/// without taking the edges.
fn peek(table: &[Option<Fd>], set: &Set, depth: u32) -> u32 {
    if depth == DEPTH {
        return 0;
    }
    // Busy in another thread, or itself: the next look tells.
    let Ok(mut set) = set.try_lock() else {
        return 0;
    };
    shared::settle(&mut set);
    let ready = registrations(table, &set)
        .into_iter()
        .any(|(_, file, mut i)| !i.stopped && i.report(from(table, file, depth + 1)).is_some());
    if ready { READ } else { 0 }
}

/// The registrations of a set: `(number, watched file, interest)`.
pub(super) fn registrations<'a>(
    table: &'a [Option<Fd>],
    set: &'a Interests,
) -> Vec<(u64, &'a Fd, Interest)> {
    if let Some(s) = &set.shared {
        return s
            .registrations(table)
            .into_iter()
            .map(|(_, fd, file, i)| (fd, file, i))
            .collect();
    }
    let own = set.own.iter().filter_map(|(&fd, &i)| {
        let file = table.get(fd as usize)?.as_ref()?;
        Some((fd, file, i))
    });
    own.chain(set.carried.iter().map(|c| (c.fd, &*c.file, c.interest)))
        .collect()
}

fn from_fd(t: &Table, fd: u64) -> u32 {
    match t.fds.get(fd as usize) {
        Some(Some(e)) => from(&t.fds, e, 0),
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
    /// The same, for the files an epoll carries.
    pub belled_files: Vec<(Arc<Fd>, u32)>,
    pub bells: u32,
    /// Some descriptor wakes nobody: only looking at it again tells.
    pub deaf: bool,
}

impl Watched {
    /// Adds what wakes a wait for `wants` of `file`; true if a bell announces it.
    fn add(&mut self, file: Option<&Fd>, wants: u32) -> bool {
        let bell = match file {
            Some(Fd::Socket(s)) => {
                let before = self.sockets.len();
                s.watch(wants, &mut self.sockets);
                self.deaf |= self.sockets.len() == before;
                return false;
            }
            Some(Fd::Pipe { ino, .. }) => bell::of(*ino),
            Some(Fd::Pty(p)) => p.bell(),
            Some(Fd::Object(o)) => {
                let mask = o.bell();
                self.deaf |= mask == 0;
                mask
            }
            // A signal ends any sleep.
            Some(Fd::Signals(..)) => return false,
            _ => {
                self.deaf = true;
                return false;
            }
        };
        self.bells |= bell;
        bell != 0
    }
}

/// Sorts `(fd, wanted events)` pairs by what wakes a wait for them.
pub fn watch_fds(wanted: &[(u64, u32)]) -> Watched {
    with(|t| {
        let mut out = Watched::default();
        for &(fd, wants) in wanted {
            if out.add(entry(t, fd), wants) {
                out.belled.push((fd, wants));
            }
        }
        out
    })
}

/// The files the epolls of `table` carry, each once, nested ones included.
pub(super) fn carried(table: &[Option<Fd>]) -> Vec<Arc<Fd>> {
    let mut all: Vec<Arc<Fd>> = Vec::new();
    let add = |all: &mut Vec<Arc<Fd>>, e: &Fd| {
        let Fd::Epoll(set) = e else { return };
        let set = lock(set);
        let shared = set.shared.iter().flat_map(Shared::carried);
        for file in set.carried.iter().map(|c| &c.file).chain(shared) {
            if !all.iter().any(|f| Arc::ptr_eq(f, file)) {
                all.push(Arc::clone(file));
            }
        }
    };
    for e in table.iter().flatten() {
        add(&mut all, e);
    }
    let mut n = 0;
    while n < all.len() {
        let file = Arc::clone(&all[n]);
        add(&mut all, &file);
        n += 1;
    }
    all
}

fn entry(t: &Table, fd: u64) -> Option<&Fd> {
    t.fds.get(fd as usize).and_then(Option::as_ref)
}

/// Whether one of the descriptors announced by a bell already has what it is waited for.
pub fn rang(watched: &Watched) -> bool {
    let any = |ready: u32, wants: u32| ready & (wants | POLLERR | POLLHUP | POLLNVAL) != 0;
    with(|t| {
        watched
            .belled
            .iter()
            .any(|&(fd, wants)| any(from_fd(t, fd), wants))
            || watched
                .belled_files
                .iter()
                .any(|(file, wants)| any(from(&t.fds, file, 0), *wants))
    })
}

/// The readiness of the sockets among these files, asked from the host with a single request
/// however many they are, by position. The files left out are looked at one by one.
fn sockets_of(files: &[Option<&Fd>]) -> HashMap<usize, u32> {
    let mut watches = Vec::new();
    let mut sockets = Vec::new();
    for (n, file) in files.iter().enumerate() {
        if let Some(Fd::Socket(s)) = file {
            let first = watches.len();
            if s.ask(&mut watches) {
                sockets.push((n, s, first, watches.len()));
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
        .map(|(n, s, a, b)| {
            let events = watches[a..b].iter().fold(0, |e, w| {
                e | seen.get(&w.socket).map_or(0, |x| x & w.events)
            });
            (n, s.ready_from(events))
        })
        .collect()
}

/// Ready events of several `(fd, wanted)` pairs at once, in the same order.
pub fn readiness_of(wanted: &[(u64, u32)]) -> Vec<u32> {
    with(|t| {
        let files: Vec<_> = wanted.iter().map(|&(fd, _)| entry(t, fd)).collect();
        let sockets = sockets_of(&files);
        files
            .iter()
            .enumerate()
            .map(|(n, file)| {
                sockets
                    .get(&n)
                    .copied()
                    .unwrap_or_else(|| file.map_or(POLLNVAL, |f| from(&t.fds, f, 0)))
            })
            .collect()
    })
}

/// What an epoll can sleep on.
pub fn watch_set(epfd: u64) -> Watched {
    with(|t| {
        let mut out = Watched::default();
        let Ok(c) = set(t, epfd) else {
            return out;
        };
        let mut set = lock(&c);
        shared::settle(&mut set);
        if let Some(s) = &set.shared {
            // A change to the set by another process ends the sleep too.
            out.bells |= s.bell();
            for (_, _, file, i) in s.registrations(&t.fds) {
                if !i.stopped && out.add(Some(file), i.awaited()) {
                    // The files of a shared set are in no list here to ask the bell's about.
                    out.deaf = true;
                }
            }
            return out;
        }
        for (&fd, i) in set.own.iter().filter(|(_, i)| !i.stopped) {
            if out.add(entry(t, fd), i.awaited()) {
                out.belled.push((fd, i.awaited()));
            }
        }
        for c in set.carried.iter().filter(|c| !c.interest.stopped) {
            if out.add(Some(&c.file), c.interest.awaited()) {
                out.belled_files
                    .push((Arc::clone(&c.file), c.interest.awaited()));
            }
        }
        out
    })
}

/// Before a fork: the child will have the sets of the table too.
pub fn before_fork() {
    with(|t| shared::before_fork(&t.fds));
}

/// The descriptor was closed or reused: remove it from every set.
pub(super) fn forget(t: &Table, fd: u64) {
    super::sigio::forget(fd);
    for e in t.fds.iter().flatten() {
        if let Fd::Epoll(c) = e {
            let mut set = lock(c);
            set.own.remove(&fd);
            if let Some(s) = &mut set.shared {
                s.forget(fd);
            }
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
            Some(Some(e)) if super::path_fd(e) => return -EBADF,
            // Regular files and directories do not go into epoll.
            Some(Some(Fd::File { .. } | Fd::Ram { .. } | Fd::Dir { .. })) => return -EPERM,
            Some(Some(_)) => {}
            _ => return -EBADF,
        }
        if fd == epfd {
            return -EINVAL;
        }
        let mut m = lock(&c);
        shared::settle(&mut m);
        if let Some(s) = &mut m.shared {
            let interest = (op != CTL_DEL).then_some(Interest {
                events: event.0,
                data: event.1,
                seen: 0,
                stopped: false,
            });
            return match op {
                CTL_ADD | CTL_MOD | CTL_DEL => s
                    .control(&t.fds, fd, interest, op == CTL_ADD)
                    .err()
                    .unwrap_or(0),
                _ => -EINVAL,
            };
        }
        let file = entry(t, fd).expect("checked above");
        // A carried registration answers to the number it had, once that number holds its file.
        let carried = m
            .carried
            .iter()
            .position(|c| c.fd == fd && same_file(&c.file, file));
        let known = m.own.contains_key(&fd) || carried.is_some();
        let new = Interest {
            events: event.0,
            data: event.1,
            seen: 0,
            stopped: false,
        };
        match op {
            CTL_ADD if known => -EEXIST,
            CTL_MOD | CTL_DEL if !known => -ENOENT,
            CTL_ADD | CTL_MOD | CTL_DEL => {
                if let Some(n) = carried {
                    m.carried.remove(n);
                }
                if op == CTL_DEL {
                    m.own.remove(&fd);
                } else {
                    m.own.insert(fd, new);
                }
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
        let mut set = lock(&c);
        shared::settle(&mut set);
        if let Some(s) = &set.shared {
            let mut output = Vec::new();
            s.report(&t.fds, max, |f| from(&t.fds, f, 0), &mut output);
            return Ok(output);
        }
        let Interests { own, carried, .. } = &mut *set;
        let mut files = Vec::new();
        let mut interests = Vec::new();
        for (&fd, i) in own.iter_mut().filter(|(_, i)| !i.stopped) {
            files.push(entry(t, fd));
            interests.push(i);
        }
        for c in carried.iter_mut().filter(|c| !c.interest.stopped) {
            files.push(Some(&*c.file));
            interests.push(&mut c.interest);
        }
        let sockets = sockets_of(&files);
        let mut output = Vec::new();
        for (n, (i, file)) in interests.into_iter().zip(files).enumerate() {
            if output.len() == max {
                break;
            }
            let ready = sockets
                .get(&n)
                .copied()
                .unwrap_or_else(|| file.map_or(POLLNVAL, |f| from(&t.fds, f, 0)));
            output.extend(i.report(ready));
        }
        Ok(output)
    })
}
