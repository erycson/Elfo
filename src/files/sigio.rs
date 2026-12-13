//! Signal-driven I/O (`O_ASYNC` + `F_SETOWN`): Windows raises nothing when a descriptor becomes
//! ready, so a thread watches the armed ones and sends the signal on each new readiness.

use std::collections::HashMap;
use std::sync::{Condvar, Mutex, MutexGuard};

const SIGIO: u32 = 29;
const EVENTS: u32 = 0x1 | 0x4 | 0x8 | 0x10; // POLLIN, POLLOUT, POLLERR, POLLHUP
const PERIOD: std::time::Duration = std::time::Duration::from_millis(10);

#[derive(Clone, Copy, Default)]
struct Entry {
    /// Process (or, if negative, group) that receives the signal; 0 for none.
    owner: i32,
    /// F_SETSIG; 0 means SIGIO.
    signal: u32,
    /// Process that turned O_ASYNC on (0 = off): only it watches, so a fork does not double.
    armed_by: u32,
    /// Readiness already signalled.
    seen: u32,
}

#[derive(Default)]
struct State {
    fds: HashMap<u64, Entry>,
    /// Process whose watcher thread is running (the thread does not cross a fork).
    watcher: u32,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static CHANGED: Condvar = Condvar::new();

fn lock() -> MutexGuard<'static, Option<State>> {
    STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn update(fd: u64, f: impl FnOnce(&mut Entry)) {
    let mut guard = lock();
    let state = guard.get_or_insert_default();
    let entry = state.fds.entry(fd).or_default();
    f(entry);
    let watched = entry.armed_by != 0 && entry.owner != 0;
    let me = std::process::id();
    if watched && state.watcher != me {
        state.watcher = me;
        std::thread::spawn(watch);
    }
    CHANGED.notify_all();
}

fn get(fd: u64) -> Entry {
    lock()
        .as_ref()
        .and_then(|s| s.fds.get(&fd).copied())
        .unwrap_or_default()
}

pub fn set_async(fd: u64, on: bool) {
    if !on && !is_async(fd) {
        return;
    }
    update(fd, |e| {
        e.armed_by = if on { std::process::id() } else { 0 };
        e.seen = 0;
    });
}

pub fn is_async(fd: u64) -> bool {
    get(fd).armed_by != 0
}

pub fn set_owner(fd: u64, owner: i32) {
    update(fd, |e| e.owner = owner);
}

pub fn owner(fd: u64) -> i32 {
    get(fd).owner
}

pub fn set_signal(fd: u64, signal: u32) {
    update(fd, |e| e.signal = signal);
}

pub fn signal(fd: u64) -> u32 {
    get(fd).signal
}

/// The descriptor was closed or reused.
pub fn forget(fd: u64) {
    if let Some(s) = lock().as_mut() {
        s.fds.remove(&fd);
    }
}

fn watch() {
    let me = std::process::id();
    loop {
        // Readiness takes the descriptor table, so it is queried without holding this lock.
        let armed: Vec<u64> = {
            let mut guard = lock();
            loop {
                let list: Vec<u64> = guard.as_ref().map_or_else(Vec::new, |s| {
                    s.fds
                        .iter()
                        .filter(|(_, e)| e.armed_by == me && e.owner != 0)
                        .map(|(fd, _)| *fd)
                        .collect()
                });
                if !list.is_empty() {
                    break list;
                }
                guard = CHANGED
                    .wait(guard)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        };
        for fd in armed {
            let _p = crate::threads::port_host();
            let ready = super::wait::readiness(fd) & EVENTS;
            let target = lock().as_mut().and_then(|s| {
                let e = s.fds.get_mut(&fd)?;
                let new = ready & !e.seen;
                e.seen = ready;
                (new != 0).then_some((e.owner, e.signal))
            });
            if let Some((owner, signal)) = target {
                let signal = if signal == 0 { SIGIO } else { signal };
                crate::signals::kill(owner as u64, u64::from(signal));
            }
        }
        std::thread::sleep(PERIOD);
    }
}
