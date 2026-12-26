//! Descriptors that Linux creates without a file: eventfd, timerfd, pidfd and the sound devices. The state of eventfd and
//! timerfd lives in an unnamed RAM file, so it is shared between parent and child across fork.

use super::fifo::{self, Fifo};
use super::inotify::Inotify;
use super::memory::Memory;
use super::meta::{S_IFIFO, Stat};
use crate::audio::alsa::Sound;
use crate::ram::{RamNode, common};
use crate::sys::errno::*;
use crate::sysv::QueueMq;
use crate::{bell, signals, sys, threads};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

const FULL: u64 = u64::MAX - 1;
const EVENT: u64 = 1;
const CLOCK: u64 = 2;
pub const PROCESS: u64 = 3;
const QUEUE: u64 = 4;
const WATCH: u64 = 5;
const QUEUE_MQ: u64 = 6;
const SOUND: u64 = 7;
const MEMORY: u64 = 8;
const TFD_TIMER_ABSTIME: u64 = 1;

enum Kind {
    Event {
        node: Arc<RamNode>,
        semaphore: bool,
    },
    /// State: next expiry (0 = stopped) and interval, in ns.
    Clock {
        node: Arc<RamNode>,
        clock: u64,
    },
    Process {
        pid: u32,
        h: usize,
    },
    /// FIFO opened by name.
    Fifo(Fifo),
    Inotify(Inotify),
    /// POSIX message queue.
    Mq(QueueMq),
    /// A device of the sound card.
    Sound(Sound),
    /// `/proc/<pid>/mem`.
    Memory(Memory),
}

pub struct Object {
    kind: Kind,
    /// O_NONBLOCK: shared by the duplicates.
    pub without_wait: AtomicBool,
}

fn state<const N: usize>(node: &RamNode) -> [u64; N] {
    let mut b = [[0u8; 8]; N];
    node.load(b.as_flattened_mut());
    b.map(u64::from_le_bytes)
}

fn write<const N: usize>(node: &RamNode, v: [u64; N]) -> Result<(), i64> {
    node.store(v.map(u64::to_le_bytes).as_flattened())
}

fn now(clock: u64) -> u64 {
    sys::clock(clock).map_or(0, |d| d.as_nanos() as u64)
}

/// How many times the clock fired up to `now`, and the next expiry.
fn firings(next: u64, interval: u64, now: u64) -> (u64, u64) {
    if next == 0 || now < next {
        return (0, next);
    }
    match (now - next).checked_div(interval) {
        None => (1, 0),
        Some(q) => (1 + q, next.saturating_add((1 + q).saturating_mul(interval))),
    }
}

impl Object {
    fn new(kind: Kind, without_wait: bool) -> Arc<Object> {
        Arc::new(Object {
            kind,
            without_wait: AtomicBool::new(without_wait),
        })
    }

    pub fn event(initial: u64, semaphore: bool, without_wait: bool) -> Result<Arc<Object>, i64> {
        let node = RamNode::passable()?;
        write(&node, [initial])?;
        Ok(Object::new(Kind::Event { node, semaphore }, without_wait))
    }

    pub fn clock(clock: u64, without_wait: bool) -> Result<Arc<Object>, i64> {
        if sys::clock(clock).is_none() {
            return Err(-EINVAL);
        }
        let node = RamNode::passable()?;
        write(&node, [0, 0])?;
        Ok(Object::new(Kind::Clock { node, clock }, without_wait))
    }

    pub fn process(pid: u32, without_wait: bool) -> Result<Arc<Object>, i64> {
        // SAFETY: handle inheritable by the fork child; closed on Drop.
        let h = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                1,
                pid,
            )
        };
        if h.is_null() {
            return Err(-ESRCH);
        }
        Ok(Object::new(
            Kind::Process { pid, h: h as usize },
            without_wait,
        ))
    }

    /// The POSIX queue descriptor, if it is one.
    pub fn queue_mq(&self) -> Option<&QueueMq> {
        match &self.kind {
            Kind::Mq(q) => Some(q),
            _ => None,
        }
    }

    pub fn mq(q: QueueMq, without_wait: bool) -> Arc<Object> {
        Object::new(Kind::Mq(q), without_wait)
    }

    pub fn inotify(without_wait: bool) -> Result<Arc<Object>, i64> {
        Ok(Object::new(Kind::Inotify(Inotify::new()?), without_wait))
    }

    pub fn sound(s: Sound, without_wait: bool) -> Arc<Object> {
        Object::new(Kind::Sound(s), without_wait)
    }

    pub fn of_memory(m: Memory) -> Arc<Object> {
        Object::new(Kind::Memory(m), false)
    }

    /// The memory of a process, if it is that.
    pub fn memory(&self) -> Option<&Memory> {
        match &self.kind {
            Kind::Memory(m) => Some(m),
            _ => None,
        }
    }

    /// The sound device, if it is one.
    pub fn device(&self) -> Option<&Sound> {
        match &self.kind {
            Kind::Sound(s) => Some(s),
            _ => None,
        }
    }

    /// The inotify descriptor, if it is one.
    pub fn watch(&self) -> Option<&Inotify> {
        match &self.kind {
            Kind::Inotify(i) => Some(i),
            _ => None,
        }
    }

    /// Opens a FIFO. Without `O_NONBLOCK`, `wait_rendezvous` waits for the other end.
    pub fn fifo(
        key: u64,
        no: Option<Arc<RamNode>>,
        name: String,
        acc: u64,
        without_wait: bool,
    ) -> Result<(Arc<Object>, [u64; 2]), i64> {
        let (f, gens) = Fifo::open(key, no, name, acc, without_wait)?;
        Ok((Object::new(Kind::Fifo(f), without_wait), gens))
    }

    /// The `open` of one end only waits for the other (already done if `O_NONBLOCK`).
    pub fn wait_rendezvous(&self, gens: [u64; 2]) -> Result<(), i64> {
        let Kind::Fifo(f) = &self.kind else {
            return Ok(());
        };
        if self.without_wait.load(Relaxed) {
            return Ok(());
        }
        match fifo::wait(false, None, || f.rendezvous(gens)) {
            r if r < 0 => Err(r),
            _ => Ok(()),
        }
    }

    /// For `SCM_RIGHTS`: kind, two data words and the handle, if any.
    pub fn export(&self) -> ([u64; 3], Option<HANDLE>) {
        let esp = u64::from(self.without_wait.load(Relaxed)) << 8;
        match &self.kind {
            Kind::Event { node, semaphore } => {
                ([EVENT, esp | u64::from(*semaphore), node.in_flight()], None)
            }
            Kind::Clock { node, clock } => ([CLOCK, esp | clock, node.in_flight()], None),
            Kind::Process { pid, h } => ([PROCESS, esp, u64::from(*pid)], Some(*h as HANDLE)),
            Kind::Fifo(f) => {
                fifo::in_flight(f);
                let mode = u64::from(f.read) | u64::from(f.write) << 1;
                ([QUEUE, esp | mode, f.key()], None)
            }
            Kind::Inotify(i) => ([WATCH, esp, i.in_flight()], None),
            Kind::Sound(s) => {
                let (what, no) = s.export();
                ([SOUND, esp | what, no], None)
            }
            Kind::Memory(m) => {
                let (mode, real) = m.export();
                ([MEMORY, esp | mode, real], None)
            }
            Kind::Mq(q) => {
                let mode = u64::from(q.read) | u64::from(q.write) << 1;
                ([QUEUE_MQ, esp | mode, q.in_flight()], None)
            }
        }
    }

    pub fn import([kind, data, x]: [u64; 3], h: Option<HANDLE>) -> Arc<Object> {
        let kind = match kind {
            WATCH => Kind::Inotify(Inotify::receive(x)),
            QUEUE_MQ => Kind::Mq(QueueMq::arrived(x, data & 1 != 0, data & 2 != 0)),
            QUEUE => match fifo::receive(x, data & 1 != 0, data & 2 != 0, format!("pipe:[{x}]")) {
                Ok(f) => Kind::Fifo(f),
                // No room for another end: the descriptor arrives unused.
                Err(_) => Kind::Process { pid: 0, h: 0 },
            },
            EVENT => Kind::Event {
                node: RamNode::receive(x),
                semaphore: data & 0xff != 0,
            },
            MEMORY => Kind::Memory(Memory::import(data & 0xff, x)),
            SOUND => Kind::Sound(Sound::import(data & 0xff, x)),
            CLOCK => Kind::Clock {
                node: RamNode::receive(x),
                clock: data & 0xff,
            },
            _ => Kind::Process {
                pid: x as u32,
                h: h.map_or(0, |h| h as usize),
            },
        };
        Object::new(kind, data >> 8 != 0)
    }

    pub fn name(&self) -> String {
        match &self.kind {
            Kind::Event { .. } => "anon_inode:[eventfd]".into(),
            Kind::Clock { .. } => "anon_inode:[timerfd]".into(),
            Kind::Process { .. } => "anon_inode:[pidfd]".into(),
            Kind::Fifo(f) => f.name().into(),
            Kind::Inotify(_) => "anon_inode:inotify".into(),
            Kind::Mq(_) => "anon_inode:[mqueue]".into(),
            Kind::Sound(s) => s.name(),
            Kind::Memory(m) => m.name().into(),
        }
    }

    /// Whether it is a FIFO: `stat` and bytes waiting.
    pub fn stat_fifo(&self) -> Option<Stat> {
        let Kind::Fifo(f) = &self.kind else {
            return None;
        };
        Some(match &f.no {
            Some(n) => n.meta.stat(0),
            None => Stat::simple(S_IFIFO | 0o600, 0, f.key()),
        })
    }

    pub fn bytes_read(&self) -> Option<usize> {
        match &self.kind {
            Kind::Fifo(f) => Some(f.used()),
            Kind::Inotify(i) => Some(i.used()),
            _ => None,
        }
    }

    /// (can read, can write) according to how it was opened.
    pub fn access(&self) -> (bool, bool) {
        match &self.kind {
            Kind::Fifo(f) => (f.read, f.write),
            Kind::Inotify(_) => (true, false),
            Kind::Mq(q) => (q.read, q.write),
            Kind::Memory(m) => m.access(),
            _ => (true, true),
        }
    }

    pub fn pid(&self) -> Option<u32> {
        match self.kind {
            Kind::Process { pid, .. } => Some(pid),
            _ => None,
        }
    }

    /// The locks that guard what the object is.
    fn held_lock(&self) -> (common::Lock, Option<common::BusLock>) {
        match &self.kind {
            Kind::Event { node, .. } | Kind::Clock { node, .. } => node.held_lock(),
            _ => (common::lock(), None),
        }
    }

    /// Before the descriptor goes to the container of root `root`.
    pub fn deliver_to(&self, root: u32) {
        match &self.kind {
            Kind::Event { node, .. } | Kind::Clock { node, .. } => node.deliver_to(root),
            Kind::Sound(s) if root != crate::tree::root() => s.send_away(root),
            _ => {}
        }
    }

    /// Readiness for poll: (read, write).
    pub fn ready(&self) -> (bool, bool) {
        let _t = self.held_lock();
        match &self.kind {
            Kind::Event { node, .. } => {
                let [v] = state(node);
                (v > 0, v < FULL)
            }
            Kind::Clock { node, clock } => {
                let [next, interval] = state(node);
                (firings(next, interval, now(*clock)).0 > 0, false)
            }
            // SAFETY: process handle opened by this object.
            Kind::Process { h, .. } => (
                unsafe { WaitForSingleObject(*h as HANDLE, 0) } == WAIT_OBJECT_0,
                false,
            ),
            Kind::Fifo(f) => f.ready(),
            Kind::Inotify(i) => (i.ready(), false),
            Kind::Mq(q) => q.ready(),
            Kind::Memory(_) => (true, true),
            Kind::Sound(s) => {
                // It asks Windows, which takes its time.
                drop(_t);
                s.ready()
            }
        }
    }

    /// The bell of who changes it, if they ring one (0: none). See `bell`.
    pub fn bell(&self) -> u32 {
        match &self.kind {
            Kind::Event { node, .. } => bell::shared(node.meta.ino),
            Kind::Fifo(f) => bell::shared(f.key()),
            _ => 0,
        }
    }

    /// Repeats `attempt` until it gives a result, the wait is interrupted or the descriptor does not wait.
    fn wait(&self, mut attempt: impl FnMut() -> Option<i64>) -> i64 {
        let bell = self.bell();
        let mut listening: Option<bell::Listening> = None;
        loop {
            if let Some(l) = &listening {
                l.reset();
            }
            {
                let _t = self.held_lock();
                if let Some(r) = attempt() {
                    drop(_t);
                    self.ring();
                    return r;
                }
            }
            if self.without_wait.load(Relaxed) {
                return -EAGAIN;
            }
            if signals::delivery() || threads::dying() {
                return -ERESTART;
            }
            if listening.is_none() {
                listening = Some(bell::listen(bell));
                continue;
            }
            let bells: Vec<_> = listening.iter().flat_map(|l| l.handles()).collect();
            signals::sleep_or(Duration::from_millis(1), &bells);
        }
    }

    fn ring(&self) {
        bell::sound(self.bell());
    }

    pub fn read(&self, buf: &mut [u8]) -> i64 {
        if let Kind::Fifo(f) = &self.kind {
            if buf.is_empty() {
                return if f.read { 0 } else { -EBADF };
            }
            return fifo::wait_on(self.without_wait.load(Relaxed), self.bell(), || {
                f.try_le(buf)
            });
        }
        if let Kind::Inotify(i) = &self.kind {
            return fifo::wait(self.without_wait.load(Relaxed), None, || i.try_le(buf));
        }
        if let Kind::Sound(s) = &self.kind {
            return s.read(buf, self.without_wait.load(Relaxed));
        }
        if let Kind::Memory(m) = &self.kind {
            return m.read(buf);
        }
        if buf.len() < 8 {
            return -EINVAL;
        }
        let v = match &self.kind {
            Kind::Event { node, semaphore } => self.wait(|| {
                let [v] = state(node);
                if v == 0 {
                    return None;
                }
                let remove = if *semaphore { 1 } else { v };
                Some(write(node, [v - remove]).map_or_else(|e| e, |()| remove as i64))
            }),
            Kind::Clock { node, clock } => self.wait(|| {
                let [next, interval] = state(node);
                let (n, after) = firings(next, interval, now(*clock));
                if n == 0 {
                    return None;
                }
                Some(write(node, [after, interval]).map_or_else(|e| e, |()| n as i64))
            }),
            Kind::Process { .. }
            | Kind::Fifo(_)
            | Kind::Inotify(_)
            | Kind::Mq(_)
            | Kind::Memory(_)
            | Kind::Sound(_) => {
                return -EINVAL;
            }
        };
        // The counters do not exceed `FULL`; errors are small negatives.
        if (-4095..0).contains(&v) {
            return v;
        }
        buf[..8].copy_from_slice(&(v as u64).to_le_bytes());
        8
    }

    pub fn write(&self, data: &[u8]) -> i64 {
        if let Kind::Fifo(f) = &self.kind {
            return self.write_fifo(f, data);
        }
        if let Kind::Sound(s) = &self.kind {
            return s.write(data, self.without_wait.load(Relaxed));
        }
        if let Kind::Memory(m) = &self.kind {
            return m.write(data);
        }
        let Kind::Event { node, .. } = &self.kind else {
            return -EINVAL;
        };
        let Some(&b) = data.first_chunk::<8>() else {
            return -EINVAL;
        };
        let add = u64::from_le_bytes(b);
        if add == u64::MAX {
            return -EINVAL;
        }
        self.wait(|| {
            let [v] = state(node);
            (add <= FULL - v).then(|| write(node, [v + add]).map_or_else(|e| e, |()| 8))
        })
    }

    fn write_fifo(&self, f: &Fifo, data: &[u8]) -> i64 {
        if data.is_empty() {
            return if f.write { 0 } else { -EBADF };
        }
        let mut done = 0;
        while done < data.len() {
            let r = fifo::wait_on(self.without_wait.load(Relaxed), self.bell(), || {
                f.try_write(&data[done..])
            });
            if r < 0 {
                return if done > 0 { done as i64 } else { r };
            }
            done += r as usize;
        }
        done as i64
    }

    /// (interval, remaining) of the clock, in ns.
    pub fn query(&self) -> Result<(u64, u64), i64> {
        let Kind::Clock { node, clock } = &self.kind else {
            return Err(-EINVAL);
        };
        let _t = node.held_lock();
        let [next, interval] = state(node);
        let t = now(*clock);
        let (_, next) = firings(next, interval, t);
        Ok((
            interval,
            if next == 0 {
                0
            } else {
                next.saturating_sub(t).max(1)
            },
        ))
    }

    /// timerfd_settime; returns the previous state.
    pub fn arm(&self, flags: u64, interval: u64, value: u64) -> Result<(u64, u64), i64> {
        let Kind::Clock { node, clock } = &self.kind else {
            return Err(-EINVAL);
        };
        let _t = common::lock();
        let before = self.query()?;
        let next = match value {
            0 => 0,
            v if flags & TFD_TIMER_ABSTIME != 0 => v,
            v => now(*clock).saturating_add(v),
        };
        write(node, [next, interval])?;
        Ok(before)
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        if let Kind::Process { h, .. } = self.kind {
            // SAFETY: handle of this object.
            unsafe { CloseHandle(h as HANDLE) };
        }
    }
}
