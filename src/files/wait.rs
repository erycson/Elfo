//! Prontidão dos descritores (poll, select, epoll). O Windows não oferece espera única sobre
//! pipe, console e arquivo: o loader consulta cada um sem bloquear.

use super::{Fd, O_CLOEXEC, Table, install, pipe, with};
use crate::sys::errno::{EBADF, EEXIST, EINVAL, ENOENT, EPERM};
use std::collections::BTreeMap;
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

/// Registro de um descritor num epoll.
#[derive(Clone, Copy)]
pub struct Interest {
    events: u32,
    data: u64,
    /// Prontidão já relatada (para EPOLLET).
    seen: u32,
    /// EPOLLONESHOT já disparou: parado até o próximo MOD.
    stopped: bool,
}

/// Conjunto de um epoll; compartilhado pelas duplicatas do descritor.
pub type Set = Arc<Mutex<BTreeMap<u64, Interest>>>;

fn lock(c: &Set) -> std::sync::MutexGuard<'_, BTreeMap<u64, Interest>> {
    c.lock().expect("mutex de epoll envenenado")
}

fn from(e: &Fd) -> u32 {
    match e {
        Fd::Pipe {
            f, write: false, ..
        } => pipe::ready_read(f.as_raw_handle()),
        Fd::Pipe { f, .. } => pipe::ready_write(f.as_raw_handle()),
        Fd::Stdin => pipe::ready_input(),
        Fd::Socket(s) => s.ready(),
        Fd::Stdout | Fd::Stderr => WRITE,
        // Um epoll dentro de outro: o conjunto de dentro não é percorrido aqui.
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

/// Eventos prontos de `fd` (`POLLNVAL` se não estiver aberto).
pub fn readiness(fd: u64) -> u32 {
    with(|t| from_fd(t, fd))
}

/// O descritor foi fechado ou reaproveitado: sai de todos os conjuntos.
pub(super) fn forget(t: &Table, fd: u64) {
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

/// epoll_ctl; `event` é (events, data) para ADD e MOD.
pub fn control(epfd: u64, op: u64, fd: u64, event: (u32, u64)) -> i64 {
    with(|t| {
        let c = match set(t, epfd) {
            Ok(c) => c,
            Err(e) => return e,
        };
        match t.fds.get(fd as usize) {
            // Arquivo comum e diretório não entram em epoll.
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

/// Até `max` eventos prontos, como (events, data).
pub fn collect(epfd: u64, max: usize) -> Result<Vec<(u32, u64)>, i64> {
    with(|t| {
        let c = set(t, epfd)?;
        let mut output = Vec::new();
        for (&fd, i) in lock(&c).iter_mut() {
            if output.len() == max {
                break;
            }
            if i.stopped {
                continue;
            }
            let now = from_fd(t, fd) & (i.events | POLLERR | POLLHUP);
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
