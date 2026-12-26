//! Terminals: the one of `-t` and the pseudo-terminals of programs (`/dev/ptmx`, `/dev/pts/N`).
//! Windows has none that a Linux program can drive, so the loader makes them. A terminal is one
//! object of the container: its settings, its size, its session, its foreground group, what was
//! typed and what was written are in the common memory, for all the processes alike.
//!
//! Of a pseudo-terminal, whether the other side is still open is told by the handles of a pipe,
//! which Windows closes with whoever has them; nothing goes through it. The other side of the
//! terminal of `-t` is the loader itself (see [`Host`]).

mod line;
mod termios;

use super::pipe;
use super::wait::{POLLERR, POLLHUP, POLLIN, POLLOUT};
use crate::ram::common;
use crate::shape::{shapes, shared};
use crate::signals::{SIGCONT, SIGHUP, SIGWINCH};
use crate::sys::errno::{
    EAGAIN, EFAULT, EINVAL, EIO, ENOENT, ENOMEM, ENOSPC, ENOTTY, EPERM, ERESTART, ESRCH,
};
use crate::{bell, mem, signals, threads, tree};
use line::Line;
use std::collections::BTreeMap;
use std::fs::File;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use termios::{TOSTOP, Term, VSTART, VSTOP};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::WaitForMultipleObjects;

const POLLPRI: u32 = 0x2;
const READ: u32 = POLLIN | 0x40;
const WRITE: u32 = POLLOUT | 0x100;
const SLOTS: usize = 256;
const O_NOCTTY: u64 = 0o400;
const SIGTTIN: u32 = 21;
const SIGTTOU: u32 = 22;

#[repr(C)]
struct Slot {
    /// Processes holding the master; 0 = the number is free.
    holders: u32,
    /// The master is the loader.
    host: bool,
    locked: bool,
    /// The slave was opened by name: who keeps it open for that purpose lets go.
    opened: bool,
    /// The master is gone: for the slaves there is nothing more.
    hung: bool,
    /// Which use of the number this is.
    generation: u32,
    session: u32,
    foreground: u32,
    /// Of a terminal that hung up, for when the leader of its session ends (`tty_old_pgrp`).
    old: (u32, u32),
    /// `struct winsize`: rows, columns and the size in pixels.
    size: [u16; 4],
    line: Line,
}
shared!(Slot {
    holders,
    host,
    locked,
    opened,
    hung,
    generation,
    session,
    foreground,
    old,
    size,
    line,
});

/// What is kept in the common memory.
pub const KEPT: &[u64] = shapes!(Slot);

impl Slot {
    fn begin(&mut self, host: bool) {
        self.holders = 1;
        self.host = host;
        self.locked = !host;
        (self.opened, self.hung) = (false, false);
        self.generation = self.generation.wrapping_add(1);
        (self.session, self.foreground, self.old) = (0, 0, (0, 0));
        self.size = [0; 4];
        self.line.start();
    }

    /// The number is taken. That of a terminal of the loader stays so until it lets it go.
    fn used(&self) -> bool {
        self.holders != 0
    }

    fn is_open(&self) -> bool {
        self.used() && !self.hung
    }
}

/// The slot `n`, if there ever was a terminal of that number. With the lock held.
fn at(n: usize) -> Option<&'static mut Slot> {
    let root = common::ptys_root();
    // SAFETY: the root, the table and the slots are only touched with the lock held, and a slot
    // is never given back.
    unsafe {
        let table = (n < SLOTS && *root != 0).then_some(*root as *const u64)?;
        ((*table.add(n)) as *mut Slot).as_mut()
    }
}

/// Runs `f` on slot `n` with the common memory locked.
fn slot<R>(n: u32, f: impl FnOnce(&mut Slot) -> R) -> Option<R> {
    let _lock = common::lock();
    at(n as usize).map(f)
}

/// Takes the first free number for a new terminal. Returns it with its generation.
fn begin(host: bool) -> Result<(u32, u32), i64> {
    let _lock = common::lock();
    // The container is there already, and the program it runs has nobody to tell.
    let made = |block: fn() -> Option<u64>| match host {
        true => Ok(common::sure(block)),
        false => block().ok_or(-ENOMEM),
    };
    let root = common::ptys_root();
    for n in 0..SLOTS {
        if at(n).is_some_and(|s| s.used()) {
            continue;
        }
        // SAFETY: as in `at`; a new block is zeroed, which is valid.
        let s = unsafe {
            if *root == 0 {
                *root = made(|| common::allocate_row::<u64>(0, SLOTS))?;
            }
            let entry = (*root as *mut u64).add(n);
            if *entry == 0 {
                *entry = made(|| common::allocate_of::<Slot>(0))?;
            }
            &mut *(*entry as *mut Slot)
        };
        s.begin(host);
        return Ok((n as u32, s.generation));
    }
    Err(-ENOSPC)
}

/// The bell of one side of terminal `n`: rung when there is something for whoever waits there.
fn key(n: u32, master: bool) -> u64 {
    0x7074_7900 << 32 | u64::from(n) << 1 | u64::from(master)
}

fn sid() -> u32 {
    tree::session(std::process::id()).unwrap_or_else(tree::my)
}

fn pgrp() -> u32 {
    tree::group(std::process::id()).unwrap_or_else(tree::my)
}

/// The session whose terminal this process let go of (`TIOCNOTTY`), which the others keep.
static DETACHED: AtomicU32 = AtomicU32::new(0);

/// The session of this process, unless it has no terminal by its own wish.
fn attached_session() -> u32 {
    match sid() {
        s if s == DETACHED.load(Ordering::Relaxed) => 0,
        s => s,
    }
}

/// One open file description of either side.
pub struct End {
    pub n: u32,
    pub master: bool,
    generation: u32,
    /// The pipe that tells whether the other side is open: the slave has the reading end. The
    /// terminal of `-t` has none.
    link: Option<File>,
    pub without_wait: AtomicBool,
}

/// What a descriptor carries to another process (`SCM_RIGHTS`).
pub struct Parts {
    pub n: u32,
    pub generation: u32,
    pub master: bool,
    pub without_wait: bool,
}

impl End {
    pub fn parts(&self) -> (Parts, Option<HANDLE>) {
        let parts = Parts {
            n: self.n,
            generation: self.generation,
            master: self.master,
            without_wait: self.without_wait.load(Ordering::Relaxed),
        };
        (parts, self.link.as_ref().map(File::as_raw_handle))
    }

    /// A descriptor that arrived from another process.
    pub fn received(p: &Parts, link: Option<File>) -> Arc<Self> {
        let end = Arc::new(End {
            n: p.n,
            master: p.master,
            generation: p.generation,
            link,
            without_wait: AtomicBool::new(p.without_wait),
        });
        if end.master {
            end.shared(false);
        }
        end
    }

    /// One more process holds this master, or (`no`) it does not after all.
    pub fn shared(&self, no: bool) {
        slot(self.n, |s| {
            if s.generation == self.generation && !s.hung {
                s.holders = if no { s.holders - 1 } else { s.holders + 1 };
            }
        });
    }
}

impl Drop for End {
    fn drop(&mut self) {
        // Closed first: the one woken has to find it closed.
        drop(self.link.take());
        if self.master {
            let last = slot(self.n, |s| {
                if s.generation != self.generation || s.hung {
                    return false;
                }
                s.holders = s.holders.saturating_sub(1);
                s.holders == 0
            });
            if last == Some(true) {
                hang_up(self.n, self.generation);
            }
        }
        bell::ring(key(self.n, !self.master));
    }
}

/// The slave side of the ptys this process (or its parent) created, so it can be opened by name.
static STASH: Mutex<BTreeMap<u32, Arc<End>>> = Mutex::new(BTreeMap::new());

fn stash() -> std::sync::MutexGuard<'static, BTreeMap<u32, Arc<End>>> {
    STASH.lock().expect("pty mutex poisoned")
}

/// `execve`: the slave kept for opening by name only matters while the master stays open.
pub fn on_exec(masters: &[u32]) {
    let gone: Vec<Arc<End>> = {
        let mut stash = stash();
        let numbers: Vec<u32> = stash.keys().copied().collect();
        let closed = numbers.iter().filter(|n| !masters.contains(n));
        closed.filter_map(|n| stash.remove(n)).collect()
    };
    drop(gone);
}

/// Opens `/dev/ptmx`.
pub fn open_master(without_wait: bool) -> Result<Arc<End>, i64> {
    let (rx, tx) = pipe::raw_pipe()?;
    let (n, generation) = begin(false)?;
    let end = |master: bool, link: File, without_wait: bool| {
        Arc::new(End {
            n,
            master,
            generation,
            link: Some(link),
            without_wait: AtomicBool::new(without_wait),
        })
    };
    let before = stash().insert(n, end(false, rx, false));
    drop(before);
    Ok(end(true, tx, without_wait))
}

/// Opens `/dev/pts/N`; `held` is a slave of `n` among the process's descriptors, if any.
pub fn open_slave(n: u32, flags: u64, held: Option<Arc<End>>) -> Result<Arc<End>, i64> {
    let state = slot(n, |s| {
        s.is_open().then_some((s.locked, s.host, s.generation))
    })
    .flatten();
    let (locked, host, generation) = state.ok_or(-ENOENT)?;
    if locked {
        return Err(-EIO);
    }
    let link = if host {
        None
    } else {
        // Kept, so it can be opened again after being closed (xterm opens it, closes it and has
        // the child open it again); the master lets it go with `release`.
        let kept = stash().get(&n).cloned();
        let source = [kept, held]
            .into_iter()
            .flatten()
            .find(|e| e.generation == generation);
        let source = source.ok_or(-EIO)?;
        let link = source.link.as_ref().ok_or(-EIO)?;
        Some(link.try_clone().map_err(|e| super::io_errno(&e))?)
    };
    let me = sid();
    // A session leader without a terminal takes the first one it opens.
    let takes = flags & O_NOCTTY == 0 && me == tree::my() && controlling().is_none();
    slot(n, |s| {
        s.opened = true;
        if takes && s.session == 0 {
            (s.session, s.foreground) = (me, pgrp());
            DETACHED.store(0, Ordering::Relaxed);
        }
    });
    Ok(Arc::new(End {
        n,
        master: false,
        generation,
        link,
        without_wait: AtomicBool::new(flags & super::O_NONBLOCK != 0),
    }))
}

/// The first terminal that `which` is true of.
fn first(which: impl Fn(&Slot) -> bool) -> Option<u32> {
    let _lock = common::lock();
    (0..SLOTS)
        .find(|&n| at(n).is_some_and(|s| s.is_open() && which(s)))
        .map(|n| n as u32)
}

/// The pty that is the controlling terminal of this process's session.
pub fn controlling() -> Option<u32> {
    let sid = attached_session();
    first(|s| sid != 0 && s.session == sid)
}

/// The controlling terminal of session `sid` and its foreground group, for `/proc/<pid>/stat`.
pub fn of_session(sid: u32) -> Option<(u32, u32)> {
    let n = first(|s| sid != 0 && s.session == sid)?;
    Some((n, slot(n, |s| s.foreground)?))
}

/// Numbers in use, for the listing of `/dev/pts`.
pub fn numbers() -> Vec<u32> {
    (0..SLOTS as u32).filter(|&n| exists(n)).collect()
}

pub fn exists(n: u32) -> bool {
    slot(n, |s| s.is_open()) == Some(true)
}

/// Lets go of the slave kept by name once it was opened, so the master sees it close.
fn release(n: u32) {
    if slot(n, |s| s.opened) == Some(true) {
        let kept = stash().remove(&n);
        drop(kept);
    }
}

// ---- job control ----

fn signal(group: u32, signals: &[u32]) {
    if group != 0 {
        for &s in signals {
            tree::signal_group(group, s);
        }
    }
}

/// `__tty_hangup`: the master is gone, and the session loses its terminal.
fn hang_up(n: u32, generation: u32) {
    let session = slot(n, |s| {
        if s.generation != generation || s.hung {
            return 0;
        }
        s.hung = true;
        if !s.host {
            s.holders = 0;
        }
        s.old = (s.session, s.foreground);
        s.foreground = 0;
        std::mem::take(&mut s.session)
    });
    bell::ring(key(n, false));
    if let Some(leader) = session.filter(|&s| s != 0) {
        tree::signal_process(leader, SIGHUP);
        tree::signal_process(leader, SIGCONT);
    }
}

/// `disassociate_ctty`: the leader of session `sid` ended, or (`gives_up`) wants no terminal.
fn leave(sid: u32, gives_up: bool) {
    let mut told = Vec::new();
    {
        let _lock = common::lock();
        for s in (0..SLOTS).filter_map(at) {
            if s.session == sid {
                (s.session, told) = (0, vec![(std::mem::take(&mut s.foreground), gives_up)]);
            } else if s.old.0 == sid {
                told.push((std::mem::take(&mut s.old).1, true));
            }
        }
    }
    for (group, goes_on) in told {
        signal(
            group,
            if goes_on {
                &[SIGHUP, SIGCONT]
            } else {
                &[SIGHUP]
            },
        );
    }
}

/// The process with the pid `virt` ended: if it led a session, its terminal is let go.
pub fn leader_ends(virt: u32, session: u32) {
    if virt == session && virt != 0 {
        leave(session, false);
    }
}

/// `__tty_check_change`: what the reading or changing of its terminal by a process in the
/// background answers, if it is one.
fn background(n: u32, signal_sent: u32) -> Option<i64> {
    let (session, foreground) = slot(n, |s| (s.session, s.foreground))?;
    let group = pgrp();
    if session == 0 || session != attached_session() || foreground == 0 || foreground == group {
        return None;
    }
    let ignored =
        signals::mask() & 1 << (signal_sent - 1) != 0 || signals::action(signal_sent)[0] == 1;
    if ignored {
        return (signal_sent == SIGTTIN).then_some(-EIO);
    }
    if tree::orphaned(group, None) {
        return Some(-EIO);
    }
    tree::signal_group(group, signal_sent);
    Some(-ERESTART)
}

// ---- reading and writing ----

/// The wait of a guest for the other side.
struct Turns {
    key: u64,
    turns: u32,
    listening: Option<bell::Listening>,
}

impl Turns {
    fn new(key: u64) -> Self {
        Turns {
            key,
            turns: 0,
            listening: None,
        }
    }

    /// To be called before looking.
    fn look(&self) {
        if let Some(l) = &self.listening {
            l.reset();
        }
    }

    /// False when a signal interrupts.
    fn wait(&mut self) -> bool {
        if signals::delivery() || threads::dying() {
            return false;
        }
        pipe::wait_turn(self.key, &mut self.turns, &mut self.listening);
        true
    }
}

/// What was typed, with the signals of its keys sent. How much was taken; None: it hung up.
fn type_in(n: u32, generation: u32, data: &[u8]) -> Option<usize> {
    let mut keys = Vec::new();
    let (taken, group) = slot(n, |s| {
        (s.generation == generation && !s.hung)
            .then(|| (s.line.type_in(data, &mut keys), s.foreground))
    })??;
    after_typing(n, group, &keys);
    Some(taken)
}

fn after_typing(n: u32, group: u32, keys: &[u32]) {
    bell::ring(key(n, false));
    bell::ring(key(n, true));
    signal(group, keys);
}

impl End {
    fn key(&self) -> u64 {
        key(self.n, self.master)
    }

    /// The bell that rings when something changes for this side.
    pub fn bell(&self) -> u32 {
        bell::of(self.key())
    }

    /// Whether the other side is closed.
    fn alone(&self) -> bool {
        let Some(link) = &self.link else { return false };
        match self.master {
            true => pipe::room(link.as_raw_handle()).is_none(),
            false => pipe::available(link.as_raw_handle()).is_none(),
        }
    }

    /// Runs `f` on the terminal; None once it hung up.
    fn live<R>(&self, f: impl FnOnce(&mut Slot) -> R) -> Option<R> {
        if !self.master && self.alone() {
            // Whoever had the master was killed.
            hang_up(self.n, self.generation);
        }
        slot(self.n, |s| {
            (s.generation == self.generation && !s.hung).then(|| f(s))
        })
        .flatten()
    }

    fn waits(&self) -> bool {
        !self.without_wait.load(Ordering::Relaxed)
    }

    pub fn read(&self, buf: &mut [u8]) -> i64 {
        if buf.is_empty() {
            return 0;
        }
        if self.master {
            return self.read_master(buf);
        }
        match background(self.n, SIGTTIN) {
            Some(e) => e,
            None => self.read_slave(buf),
        }
    }

    fn read_master(&self, buf: &mut [u8]) -> i64 {
        let mut turns = Turns::new(self.key());
        loop {
            turns.look();
            release(self.n);
            // Before looking: what the slaves wrote last is still to read.
            let alone = self.alone();
            let got = self.live(|s| {
                if !s.line.packet {
                    return s.line.take_output(buf);
                }
                // Every read starts with a status byte, 0 before data.
                buf[0] = std::mem::take(&mut s.line.status);
                if buf[0] != 0 {
                    return 1;
                }
                match s.line.output() {
                    0 => 0,
                    _ => 1 + s.line.take_output(&mut buf[1..]),
                }
            });
            match got {
                None => return -EIO,
                Some(0) if alone => return -EIO,
                Some(0) => {}
                Some(n) => {
                    bell::ring(key(self.n, false));
                    return n as i64;
                }
            }
            if !self.waits() {
                return -EAGAIN;
            }
            if !turns.wait() {
                return -ERESTART;
            }
        }
    }

    fn read_slave(&self, buf: &mut [u8]) -> i64 {
        let mut turns = Turns::new(self.key());
        let mut since = Instant::now();
        let mut got = 0;
        let part = |got: usize, otherwise: i64| if got > 0 { got as i64 } else { otherwise };
        loop {
            turns.look();
            let mut keys = Vec::new();
            let look = self.live(|s| {
                let minimum = s.line.minimum();
                let read = s.line.readable(false).then(|| {
                    let read = s.line.read(&mut buf[got..]);
                    // What waited for the room.
                    s.line.settle(&mut keys);
                    read
                });
                (minimum, read, s.foreground)
            });
            let Some((minimum, read, group)) = look else {
                return got as i64;
            };
            if let Some((n, line)) = read {
                got += n;
                since = Instant::now();
                after_typing(self.n, group, &keys);
                let enough = minimum.map_or(1, |(least, _)| usize::from(least).max(1));
                if line || got == buf.len() || got >= enough {
                    return got as i64;
                }
                continue;
            }
            // VMIN = 0: the read gives up after VTIME tenths of a second; else, that long after
            // the last key.
            if let Some((least, tenths)) = minimum
                && (least == 0 || (got > 0 && tenths != 0))
                && since.elapsed() >= Duration::from_millis(u64::from(tenths) * 100)
            {
                return got as i64;
            }
            if !self.waits() {
                return part(got, -EAGAIN);
            }
            if !turns.wait() {
                return part(got, -ERESTART);
            }
        }
    }

    pub fn write(&self, data: &[u8]) -> i64 {
        if !self.master
            && slot(self.n, |s| s.line.term().l & TOSTOP != 0) == Some(true)
            && let Some(e) = background(self.n, SIGTTOU)
        {
            return e;
        }
        let mut turns = Turns::new(self.key());
        let mut done = 0;
        let part = |done: usize, otherwise: i64| if done > 0 { done as i64 } else { otherwise };
        loop {
            turns.look();
            let rest = &data[done..];
            let taken = match self.master {
                // What the "keyboard" types goes through the line discipline.
                true => type_in(self.n, self.generation, rest),
                false => self.live(|s| s.line.write(rest)),
            };
            let Some(taken) = taken else {
                return part(done, -EIO);
            };
            if taken > 0 {
                bell::ring(key(self.n, !self.master));
            }
            done += taken;
            if done == data.len() {
                return done as i64;
            }
            if !self.waits() {
                return part(done, -EAGAIN);
            }
            if !turns.wait() {
                return part(done, -ERESTART);
            }
        }
    }

    pub fn ready(&self) -> u32 {
        if !self.master {
            let ready = self.live(|s| (s.line.readable(true), s.line.room() > 0));
            let Some((read, write)) = ready else {
                return READ | WRITE | POLLERR | POLLHUP;
            };
            return if read { READ } else { 0 } | if write { WRITE } else { 0 };
        }
        release(self.n);
        let alone = self.alone();
        let ready = self.live(|s| {
            let told = s.line.packet && s.line.status != 0;
            let read = if told || s.line.output() > 0 { READ } else { 0 };
            let write = if s.line.typing_room() > 0 { WRITE } else { 0 };
            read | write | if told { POLLPRI } else { 0 }
        });
        ready.unwrap_or(READ | WRITE | POLLERR) | if alone { POLLHUP } else { 0 }
    }
}

// ---- requests ----

const TCGETS: u64 = 0x5401;
const TCSETS: u64 = 0x5402;
const TCSETSF: u64 = 0x5404;
const TCSBRK: u64 = 0x5409;
const TCXONC: u64 = 0x540A;
const TCFLSH: u64 = 0x540B;
const TIOCEXCL: u64 = 0x540C;
const TIOCNXCL: u64 = 0x540D;
const TIOCSCTTY: u64 = 0x540E;
const TIOCGPGRP: u64 = 0x540F;
const TIOCSPGRP: u64 = 0x5410;
const TIOCOUTQ: u64 = 0x5411;
const TIOCSTI: u64 = 0x5412;
const TIOCGWINSZ: u64 = 0x5413;
const TIOCSWINSZ: u64 = 0x5414;
const FIONREAD: u64 = 0x541B;
const TIOCPKT: u64 = 0x5420;
const TIOCNOTTY: u64 = 0x5422;
const TIOCGETD: u64 = 0x5424;
const TCSBRKP: u64 = 0x5425;
const TIOCGSID: u64 = 0x5429;
const TCGETS2: u64 = 0x802C_542A;
const TCSETS2: u64 = 0x402C_542B;
const TCSETSF2: u64 = 0x402C_542D;
const TIOCGPTN: u64 = 0x8004_5430;
const TIOCSPTLCK: u64 = 0x4004_5431;
const TIOCGPKT: u64 = 0x8004_5438;
const TIOCGPTLCK: u64 = 0x8004_5439;

/// Terminal requests on a pty; `None` for the ones any descriptor answers.
pub fn ioctl(end: &End, request: u64, arg: u64) -> Option<i64> {
    let known = matches!(
        request,
        TCGETS..=TCSETSF
            | TCSBRK..=TIOCSWINSZ
            | FIONREAD
            | TIOCPKT
            | TIOCNOTTY..=TCSBRKP
            | TIOCGSID
            | TCGETS2
            | TCSETS2..=TCSETSF2
            | TIOCGPTN
            | TIOCSPTLCK
            | TIOCGPKT
            | TIOCGPTLCK
    );
    known.then(|| {
        // Hung up, only what forgets it is of use (`hung_up_tty_ioctl`).
        if end.live(|_| ()).is_none() {
            return if request == TIOCSPGRP { -ENOTTY } else { -EIO };
        }
        answer(end, request, arg)
    })
}

/// Whether the terminal is the one of this process (`current->signal->tty`).
fn is_mine(n: u32) -> bool {
    controlling() == Some(n)
}

fn answer(end: &End, request: u64, arg: u64) -> i64 {
    let n = end.n;
    let writes = matches!(
        request,
        TCSETS..=TCSETSF
            | TCSETS2..=TCSETSF2
            | TCSBRK..=TCFLSH
            | TCSBRKP
            | TIOCSPGRP
    );
    // Only the one in front changes the terminal.
    if writes && let Some(e) = background(n, SIGTTOU) {
        return match (request, e) {
            (TIOCSPGRP, e) if e == -EIO => -ENOTTY,
            _ => e,
        };
    }
    let takes_number = matches!(request, TCSBRK..=TIOCSCTTY | TIOCNOTTY | TCSBRKP);
    if arg == 0 && !takes_number {
        return -EFAULT;
    }
    // SAFETY (all the accesses below): `arg` is the structure the request defines.
    let int = || unsafe { mem::read(arg, 4) } as u32;
    let put = |v: u32| {
        // SAFETY: as above.
        unsafe { mem::write(arg, 4, u64::from(v)) };
        0
    };
    let on = |f: &mut dyn FnMut(&mut Slot) -> i64| slot(n, |s| f(s)).unwrap_or(-EIO);
    match request {
        TCGETS | TCGETS2 => {
            let (term, speeds) =
                slot(n, |s| (s.line.term(), s.line.speeds)).unwrap_or((termios::SANE, [0; 2]));
            let mut b = term.to_bytes().to_vec();
            if request == TCGETS2 {
                b.extend(speeds.iter().flat_map(|v| v.to_le_bytes()));
            }
            for (i, w) in b.as_chunks::<4>().0.iter().enumerate() {
                let w = u32::from_le_bytes(*w);
                // SAFETY: the guest's `struct termios` or `termios2`.
                unsafe { mem::write(arg + 4 * i as u64, 4, u64::from(w)) };
            }
            0
        }
        TCSETS..=TCSETSF | TCSETS2..=TCSETSF2 => {
            // SAFETY: the guest's `struct termios` or `termios2`.
            let word = |i: u64| unsafe { mem::read(arg + 4 * i, 4) } as u32;
            let mut b = [0u8; 36];
            for (i, w) in b.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                w.copy_from_slice(&word(i as u64).to_le_bytes());
            }
            let term = Term::from_bytes(&b);
            let speeds = match term.speed() {
                Some(s) => [s; 2],
                None if request >= TCSETS2 => [word(9), word(10)],
                None => [38400; 2],
            };
            let flushes = matches!(request, TCSETSF | TCSETSF2);
            let mut keys = Vec::new();
            let group = slot(n, |s| {
                if flushes {
                    s.line.flush_input();
                }
                s.line.set_term(term);
                s.line.speeds = speeds;
                s.line.settle(&mut keys);
                s.foreground
            });
            // Who reads goes by the new settings, and stopped output may go on.
            after_typing(n, group.unwrap_or(0), &keys);
            0
        }
        // What is written is with the other side at once.
        TCSBRK | TCSBRKP | TIOCEXCL | TIOCNXCL => 0,
        TIOCOUTQ | TIOCGETD => put(0),
        TCXONC => {
            let done = on(&mut |s| {
                match arg {
                    _ if end.master => {}
                    0 | 1 => s.line.flow(arg == 1),
                    2 => s.line.send(VSTOP),
                    3 => s.line.send(VSTART),
                    _ => return -EINVAL,
                }
                0
            });
            bell::ring(key(n, true));
            bell::ring(key(n, false));
            done
        }
        TCFLSH => {
            let done = on(&mut |s| {
                match (arg, end.master) {
                    (0, false) => s.line.flush_input(),
                    (1, false) | (0, true) => s.line.flush_output(),
                    (1, true) => s.line.flush_pending(),
                    (2, _) => {
                        s.line.flush_input();
                        s.line.flush_output();
                    }
                    _ => return -EINVAL,
                }
                0
            });
            bell::ring(key(n, true));
            bell::ring(key(n, false));
            done
        }
        TIOCSTI => {
            // SAFETY: the guest's char.
            let c = unsafe { mem::read(arg, 1) } as u8;
            type_in(n, end.generation, &[c]);
            0
        }
        TIOCGWINSZ => {
            let size = slot(n, |s| s.size).unwrap_or_default();
            for (i, v) in (0..).zip(size) {
                // SAFETY: the guest's 8-byte `struct winsize`.
                unsafe { mem::write(arg + 2 * i, 2, u64::from(v)) };
            }
            0
        }
        TIOCSWINSZ => {
            // SAFETY: the guest's 8-byte `struct winsize`.
            let size = [0, 2, 4, 6].map(|i| unsafe { mem::read(arg + i, 2) } as u16);
            resize(n, end.generation, size);
            0
        }
        TIOCSCTTY => {
            let me = sid();
            let has = controlling();
            if me == tree::my() && has == Some(n) {
                return 0;
            }
            if me != tree::my() || has.is_some() {
                return -EPERM;
            }
            let group = pgrp();
            on(&mut |s| {
                if s.session != 0 && arg != 1 {
                    return -EPERM;
                }
                (s.session, s.foreground) = (me, group);
                DETACHED.store(0, Ordering::Relaxed);
                0
            })
        }
        TIOCNOTTY => {
            if !is_mine(n) {
                return -ENOTTY;
            }
            match sid() {
                me if me == tree::my() => leave(me, true),
                me => DETACHED.store(me, Ordering::Relaxed),
            }
            0
        }
        TIOCGPGRP if end.master || is_mine(n) => put(slot(n, |s| s.foreground).unwrap_or(0)),
        TIOCGSID if end.master || is_mine(n) => match slot(n, |s| s.session) {
            None | Some(0) => -ENOTTY,
            Some(s) => put(s),
        },
        TIOCSPGRP if is_mine(n) => match int() {
            g if g as i32 <= 0 => {
                if g == 0 {
                    -ESRCH
                } else {
                    -EINVAL
                }
            }
            g => match tree::session_of_group(g) {
                None => -ESRCH,
                Some(s) if s != sid() => -EPERM,
                Some(_) => on(&mut |s| {
                    s.foreground = g;
                    0
                }),
            },
        },
        FIONREAD => {
            let waiting = slot(n, |s| match end.master {
                true => s.line.output(),
                false => s.line.waiting(),
            });
            put(waiting.unwrap_or(0) as u32)
        }
        TIOCGPTN if end.master => put(n),
        TIOCSPTLCK if end.master => {
            let locked = int() != 0;
            on(&mut |s| {
                s.locked = locked;
                0
            })
        }
        TIOCGPTLCK if end.master => put(u32::from(slot(n, |s| s.locked) == Some(true))),
        TIOCPKT if end.master => {
            let packet = int() != 0;
            on(&mut |s| {
                if packet && !s.line.packet {
                    s.line.status = 0;
                }
                s.line.packet = packet;
                0
            })
        }
        TIOCGPKT if end.master => put(u32::from(slot(n, |s| s.line.packet) == Some(true))),
        _ => -ENOTTY,
    }
}

/// `tty_do_resize`: the programs in front are told of a new size.
fn resize(n: u32, generation: u32, size: [u16; 4]) {
    let told = slot(n, |s| {
        let changed = s.generation == generation && s.size != size;
        if changed {
            s.size = size;
        }
        changed.then_some(s.foreground)
    });
    if let Some(Some(group)) = told {
        signal(group, &[SIGWINCH]);
    }
}

// ---- the side of the loader ----

/// The master of the terminal of `-t`, which the loader has: what is typed on the console (or
/// comes from the client) goes in, and what the programs write comes out.
#[derive(Clone, Copy)]
pub struct Host {
    n: u32,
    generation: u32,
}

/// Makes the terminal of `-t`.
pub fn host((rows, cols): (u16, u16)) -> Option<Host> {
    let (n, generation) = begin(true).ok()?;
    slot(n, |s| s.size = [rows, cols, 0, 0]);
    Some(Host { n, generation })
}

impl Host {
    /// The descriptor the first program has, whose session the terminal is of.
    pub fn slave(self) -> Arc<End> {
        slot(self.n, |s| (s.session, s.foreground) = (sid(), pgrp()));
        Arc::new(End {
            n: self.n,
            master: false,
            generation: self.generation,
            link: None,
            without_wait: AtomicBool::new(false),
        })
    }

    /// Types `data`. Returns how much of it was taken, or None once it hung up.
    pub fn type_in(self, data: &[u8]) -> Option<usize> {
        type_in(self.n, self.generation, data)
    }

    pub fn resize(self, (rows, cols): (u16, u16)) {
        resize(self.n, self.generation, [rows, cols, 0, 0]);
    }

    /// Takes what the programs wrote, or None once it hung up and there is nothing left.
    pub fn output(self, buf: &mut [u8]) -> Option<usize> {
        let got = slot(self.n, |s| {
            let n = if s.generation == self.generation {
                s.line.take_output(buf)
            } else {
                0
            };
            (n > 0 || !s.hung).then_some(n)
        })
        .flatten();
        if got.is_some_and(|n| n > 0) {
            bell::ring(key(self.n, false));
        }
        got
    }

    /// Whether everything written was taken.
    pub fn is_drained(self) -> bool {
        slot(self.n, |s| {
            s.generation != self.generation || s.line.output() == 0
        }) != Some(false)
    }

    /// `^S` holds nothing back from a terminal that is over.
    pub fn let_go(self) {
        slot(self.n, |s| {
            if s.generation == self.generation && s.line.stopped() {
                s.line.flow(true);
            }
        });
        bell::ring(key(self.n, true));
    }

    pub fn hang_up(self) {
        hang_up(self.n, self.generation);
        bell::ring(key(self.n, true));
    }

    /// After hanging up, with nothing more to take: the number is free.
    pub fn free(self) {
        slot(self.n, |s| {
            if s.generation == self.generation {
                s.holders = 0;
            }
        });
    }

    /// Hears of new output while the result lives; `reset` it before looking.
    pub fn listen(self) -> bell::Listening {
        bell::listen(bell::of(key(self.n, true)))
    }
}

/// Sleeps until `bells` ring, for at most `longest`. For the threads of the loader.
pub fn sleep_on(bells: &bell::Listening, longest: Duration) {
    let events: Vec<HANDLE> = bells.handles().collect();
    if events.is_empty() {
        return std::thread::sleep(longest);
    }
    // SAFETY: events of this process.
    unsafe {
        WaitForMultipleObjects(
            events.len() as u32,
            events.as_ptr(),
            0,
            longest.as_millis() as u32,
        );
    }
}
