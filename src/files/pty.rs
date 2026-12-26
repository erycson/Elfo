//! Pseudo-terminals (`/dev/ptmx`, `/dev/pts/N`). Windows has none that a Linux program can drive,
//! so the loader makes them: the two directions are anonymous NT pipes, the line discipline runs
//! in the process that writes the master, and what both sides must agree on (termios, window
//! size, foreground group, session) lives in the tree's common memory.

use super::pipe;
use super::wait::{POLLHUP, POLLIN, POLLOUT};
use crate::ram::common;
use crate::sys::errno::{EAGAIN, EFAULT, EINVAL, EIO, ENOTTY, ERESTART, ESRCH};
use crate::tty::{self, Discipline, Term};
use crate::{mem, signals, threads, tree};
use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Pipes::PeekNamedPipe;

const READ: u32 = POLLIN | 0x40;
const WRITE: u32 = POLLOUT | 0x100;
const SLOTS: usize = 256;
const VTIME: usize = 5;
const VMIN: usize = 6;
const O_NOCTTY: u64 = 0o400;
const SIGWINCH: u64 = 28;

#[repr(C)]
struct Slot {
    /// Processes holding the master; 0 = the number is free.
    holders: u32,
    locked: u32,
    /// The slave was opened by name: who keeps it open for that purpose lets go.
    opened: u32,
    /// `^D` not yet delivered to the slave.
    eofs: u32,
    session: u32,
    foreground: u32,
    rows: u16,
    cols: u16,
    term: [u8; 36],
    /// `TIOCPKT`: every read of the master starts with a status byte.
    packet: u32,
}

/// Runs `f` on slot `n` with the tree locked.
fn slot<R>(n: u32, f: impl FnOnce(&mut Slot) -> R) -> Option<R> {
    if n as usize >= SLOTS {
        return None;
    }
    let _lock = common::lock();
    let root = common::ptys_root();
    // SAFETY: the root and the table are only touched with the lock held.
    unsafe {
        if *root == 0 {
            *root = common::allocate(SLOTS * size_of::<Slot>())?;
        }
        Some(f(&mut *(*root as *mut Slot).add(n as usize)))
    }
}

fn term(n: u32) -> Term {
    slot(n, |s| Term::from_bytes(&s.term))
        .flatten()
        .unwrap_or(tty::SANE)
}

/// One open file description of either side.
pub struct End {
    pub n: u32,
    pub master: bool,
    rx: File,
    tx: File,
    pub without_wait: AtomicBool,
    /// Master: the line being edited and the echo waiting to be read.
    line: Mutex<(Discipline, VecDeque<u8>)>,
}

impl End {
    fn new(n: u32, master: bool, rx: File, tx: File, without_wait: bool) -> Self {
        End {
            n,
            master,
            rx,
            tx,
            without_wait: AtomicBool::new(without_wait),
            line: Mutex::default(),
        }
    }
}

impl End {
    /// The pipe handles, to send the descriptor to another process (`SCM_RIGHTS`).
    pub fn handles(&self) -> (HANDLE, HANDLE) {
        (self.rx.as_raw_handle(), self.tx.as_raw_handle())
    }

    /// A descriptor that arrived from another process.
    pub fn received(n: u32, master: bool, rx: File, tx: File, without_wait: bool) -> Arc<Self> {
        let end = Arc::new(End::new(n, master, rx, tx, without_wait));
        inherited(&end);
        end
    }
}

impl Drop for End {
    fn drop(&mut self) {
        if self.master {
            slot(self.n, |s| s.holders = s.holders.saturating_sub(1));
        }
    }
}

/// The slave side of the ptys this process (or its parent) created, so it can be opened by name.
static STASH: Mutex<BTreeMap<u32, Arc<End>>> = Mutex::new(BTreeMap::new());

fn stash() -> std::sync::MutexGuard<'static, BTreeMap<u32, Arc<End>>> {
    STASH.lock().expect("pty mutex poisoned")
}

/// The fork child holds one more copy of the master `end`.
pub fn inherited(end: &End) {
    if end.master {
        slot(end.n, |s| s.holders += 1);
    }
}

/// `execve`: the slave kept for opening by name only matters while the master stays open.
pub fn on_exec(masters: &[u32]) {
    stash().retain(|n, _| masters.contains(n));
}

/// Opens `/dev/ptmx`.
pub fn open_master(without_wait: bool) -> Result<Arc<End>, i64> {
    // The console of `-t` is pts/0.
    let first = u32::from(tty::on());
    let n = (first..SLOTS as u32)
        .find(|&n| {
            slot(n, |s| {
                if s.holders != 0 {
                    return false;
                }
                *s = Slot {
                    holders: 1,
                    locked: 1,
                    opened: 0,
                    eofs: 0,
                    session: 0,
                    foreground: 0,
                    rows: 0,
                    cols: 0,
                    term: tty::SANE.to_bytes(),
                    packet: 0,
                };
                true
            })
            .unwrap_or(false)
        })
        .ok_or(-crate::sys::errno::ENOSPC)?;
    let (input_rx, input_tx) = pipe::raw_pipe()?;
    let (output_rx, output_tx) = pipe::raw_pipe()?;
    let slave = End::new(n, false, input_rx, output_tx, false);
    stash().insert(n, Arc::new(slave));
    Ok(Arc::new(End::new(
        n,
        true,
        output_rx,
        input_tx,
        without_wait,
    )))
}

/// Opens `/dev/pts/N`; `held` is a slave of `n` among the process's descriptors, if any.
pub fn open_slave(n: u32, flags: u64, held: Option<Arc<End>>) -> Result<Arc<End>, i64> {
    let locked = slot(n, |s| (s.holders != 0).then_some(s.locked != 0))
        .flatten()
        .ok_or(-crate::sys::errno::ENOENT)?;
    if locked {
        return Err(-EIO);
    }
    // Kept, so it can be opened again after being closed (xterm opens it, closes it and has the
    // child open it again); the master lets it go with `release`.
    let kept = stash().get(&n).cloned();
    let source = kept.or(held).ok_or(-EIO)?;
    let copy = |f: &File| f.try_clone().map_err(|e| super::io_errno(&e));
    let end = End::new(
        n,
        false,
        copy(&source.rx)?,
        copy(&source.tx)?,
        flags & super::O_NONBLOCK != 0,
    );
    let me = tree::my();
    // A session leader without a terminal takes the first one it opens.
    let leader = flags & O_NOCTTY == 0 && tree::session(std::process::id()) == Some(me);
    let free = leader && controlling().is_none();
    slot(n, |s| {
        s.opened = 1;
        if free && s.session == 0 {
            s.session = me;
            s.foreground = tree::group(std::process::id()).unwrap_or(me);
        }
    });
    Ok(Arc::new(end))
}

/// The pty that is the controlling terminal of this process's session.
pub fn controlling() -> Option<u32> {
    let sid = tree::session(std::process::id())?;
    (0..SLOTS as u32).find(|&n| slot(n, |s| s.holders != 0 && s.session == sid) == Some(true))
}

/// Numbers in use, for the listing of `/dev/pts`.
pub fn numbers() -> Vec<u32> {
    (0..SLOTS as u32).filter(|&n| exists(n)).collect()
}

pub fn exists(n: u32) -> bool {
    slot(n, |s| s.holders != 0) == Some(true)
}

/// Lets go of the slave kept by name once it was opened, so the master sees it close.
fn release(n: u32) {
    if slot(n, |s| s.opened != 0) == Some(true) {
        stash().remove(&n);
    }
}

/// Waits a little for the other side; false when a signal interrupts.
fn pause(turns: &mut u32) -> bool {
    if signals::delivery() || threads::dying() {
        return false;
    }
    *turns = turns.saturating_add(1);
    if *turns < 64 && threads::yield_briefly() {
        return true;
    }
    *turns = (*turns).max(64);
    let step = u64::from(*turns - 63).min(100) * 10;
    signals::sleep(Duration::from_micros(step));
    true
}

/// Length of the first line in the pipe (with its newline), looking at `max` bytes.
fn line_length(f: &File, max: usize) -> Option<usize> {
    let mut peek = vec![0u8; max.min(4096)];
    let mut n = 0u32;
    // SAFETY: the buffer has the length passed.
    let ok = unsafe {
        PeekNamedPipe(
            f.as_raw_handle(),
            peek.as_mut_ptr().cast(),
            peek.len() as u32,
            &mut n,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(())?;
    peek[..n as usize]
        .iter()
        .position(|&b| b == b'\n')
        .map(|i| i + 1)
}

impl End {
    fn echo_waiting(&self) -> usize {
        self.line.lock().expect("pty mutex poisoned").1.len()
    }

    pub fn read(&self, buf: &mut [u8]) -> i64 {
        if self.master {
            self.read_master(buf)
        } else {
            self.read_slave(buf)
        }
    }

    /// In packet mode the data comes after a byte that says it is data.
    fn read_master(&self, buf: &mut [u8]) -> i64 {
        if buf.is_empty() || slot(self.n, |s| s.packet != 0) != Some(true) {
            return self.read_output(buf);
        }
        let (status, data) = buf.split_at_mut(1);
        let n = self.read_output(data);
        // A buffer of one byte takes only the status.
        if n < 0 {
            return n;
        }
        status[0] = 0;
        n + 1
    }

    fn read_output(&self, buf: &mut [u8]) -> i64 {
        let mut turns = 0;
        loop {
            release(self.n);
            {
                let echo = &mut self.line.lock().expect("pty mutex poisoned").1;
                if !echo.is_empty() {
                    let n = buf.len().min(echo.len());
                    for (slot, b) in buf.iter_mut().zip(echo.drain(..n)) {
                        *slot = b;
                    }
                    return n as i64;
                }
            }
            match pipe::available(self.rx.as_raw_handle()) {
                None => return -EIO,
                Some(0) => {}
                Some(_) => return pipe::read(&self.rx, 0, true, buf),
            }
            if self.without_wait.load(Ordering::Relaxed) {
                return -EAGAIN;
            }
            if !pause(&mut turns) {
                return -ERESTART;
            }
        }
    }

    fn read_slave(&self, buf: &mut [u8]) -> i64 {
        let mut turns = 0;
        let start = Instant::now();
        loop {
            let t = term(self.n);
            let canonical = t.l & tty::ICANON != 0;
            match pipe::available(self.rx.as_raw_handle()) {
                None => return 0,
                Some(0) => {
                    let eof = slot(self.n, |s| {
                        let pending = s.eofs > 0;
                        s.eofs = s.eofs.saturating_sub(1);
                        pending
                    });
                    if eof == Some(true) {
                        return 0;
                    }
                }
                Some(n) => {
                    let mut len = buf.len().min(n as usize);
                    if canonical && let Some(line) = line_length(&self.rx, len) {
                        len = line;
                    }
                    return pipe::read(&self.rx, 0, true, &mut buf[..len]);
                }
            }
            if self.without_wait.load(Ordering::Relaxed) {
                return -EAGAIN;
            }
            // VMIN = 0: the read gives up after VTIME tenths of a second.
            if !canonical
                && t.cc[VMIN] == 0
                && start.elapsed() >= Duration::from_millis(u64::from(t.cc[VTIME]) * 100)
            {
                return 0;
            }
            if !pause(&mut turns) {
                return -ERESTART;
            }
        }
    }

    pub fn write(&self, data: &[u8]) -> i64 {
        if self.master {
            self.write_master(data)
        } else {
            self.write_slave(data)
        }
    }

    /// What the "keyboard" types goes through the line discipline.
    fn write_master(&self, data: &[u8]) -> i64 {
        let t = term(self.n);
        let (ready, eof, sent) = {
            let mut g = self.line.lock().expect("pty mutex poisoned");
            let fed = g.0.feed(data, t);
            g.1.extend(fed.echo);
            let (mut ready, mut eof) = (Vec::new(), false);
            let mut chunk = [0u8; 4096];
            while let Some(n) = g.0.take(&mut chunk) {
                if n == 0 {
                    eof = true;
                    break;
                }
                ready.extend_from_slice(&chunk[..n]);
            }
            (ready, eof, fed.signals)
        };
        if !ready.is_empty() {
            let r = pipe::write(&self.tx, 0, false, true, &ready);
            if r < 0 {
                return if r == -crate::sys::errno::EPIPE {
                    -EIO
                } else {
                    r
                };
            }
        }
        if eof {
            slot(self.n, |s| s.eofs += 1);
        }
        for s in sent {
            signal_foreground(self.n, u64::from(s));
        }
        data.len() as i64
    }

    fn write_slave(&self, data: &[u8]) -> i64 {
        let t = term(self.n);
        let translated;
        let out = if t.o & tty::OPOST != 0 && t.o & tty::ONLCR != 0 && data.contains(&b'\n') {
            let mut v = Vec::with_capacity(data.len() + 16);
            for &b in data {
                if b == b'\n' {
                    v.push(b'\r');
                }
                v.push(b);
            }
            translated = v;
            &translated[..]
        } else {
            data
        };
        let r = pipe::write(&self.tx, 0, false, true, out);
        match r {
            r if r == -crate::sys::errno::EPIPE => -EIO,
            r if r < 0 => r,
            _ => data.len() as i64,
        }
    }

    pub fn ready(&self) -> u32 {
        let h = self.rx.as_raw_handle();
        let out = pipe::ready_write(self.tx.as_raw_handle()) & WRITE;
        if self.master {
            release(self.n);
            if self.echo_waiting() > 0 {
                return READ | out;
            }
        } else if slot(self.n, |s| s.eofs > 0) == Some(true) {
            return READ | out;
        }
        out | match pipe::available(h) {
            Some(0) => 0,
            Some(_) => READ,
            None => POLLHUP | READ,
        }
    }
}

fn signal_foreground(n: u32, signal: u64) {
    let group = slot(n, |s| s.foreground).unwrap_or(0);
    if group != 0 {
        let _ = signals::kill((-i64::from(group)) as u64, signal);
    }
}

const TCGETS: u64 = 0x5401;
const TCSETS: u64 = 0x5402;
const TCSETSW: u64 = 0x5403;
const TCSETSF: u64 = 0x5404;
const TCSBRK: u64 = 0x5409;
const TCFLSH: u64 = 0x540B;
const TIOCSCTTY: u64 = 0x540E;
const TIOCGPGRP: u64 = 0x540F;
const TIOCSPGRP: u64 = 0x5410;
const TIOCOUTQ: u64 = 0x5411;
const TIOCGWINSZ: u64 = 0x5413;
const TIOCSWINSZ: u64 = 0x5414;
const FIONREAD: u64 = 0x541B;
const TIOCNOTTY: u64 = 0x5422;
const TIOCPKT: u64 = 0x5420;
const TIOCGSID: u64 = 0x5429;
const TIOCGPTN: u64 = 0x8004_5430;
const TIOCSPTLCK: u64 = 0x4004_5431;
const TIOCGPKT: u64 = 0x8004_5438;

/// Terminal requests on a pty; `None` for the ones any descriptor answers.
pub fn ioctl(end: &End, request: u64, arg: u64) -> Option<i64> {
    let n = end.n;
    if matches!(request, TCSBRK | TIOCOUTQ | TIOCNOTTY) {
        if request == TIOCOUTQ && arg != 0 {
            // SAFETY: the guest's int.
            unsafe { mem::write(arg, 4, 0) };
        }
        if request == TIOCNOTTY {
            slot(n, |s| s.session = 0);
        }
        return Some(0);
    }
    if request == TIOCSCTTY {
        let me = tree::session(std::process::id()).unwrap_or_else(tree::my);
        let group = tree::group(std::process::id()).unwrap_or(me);
        slot(n, |s| {
            s.session = me;
            s.foreground = group;
        });
        return Some(0);
    }
    if request == TCFLSH {
        if arg != 1 {
            let mut chunk = [0u8; 4096];
            while pipe::available(end.rx.as_raw_handle()).is_some_and(|n| n > 0)
                && pipe::read(&end.rx, 0, true, &mut chunk) > 0
            {}
        }
        return Some(0);
    }
    if !matches!(
        request,
        TCGETS
            | TCSETS
            | TCSETSW
            | TCSETSF
            | TIOCGPGRP
            | TIOCSPGRP
            | TIOCGWINSZ
            | TIOCSWINSZ
            | FIONREAD
            | TIOCGSID
            | TIOCGPTN
            | TIOCSPTLCK
            | TIOCPKT
            | TIOCGPKT
    ) {
        return None;
    }
    if arg == 0 {
        return Some(-EFAULT);
    }
    // SAFETY (all the accesses below): `arg` is the structure the request defines.
    let int = || unsafe { mem::read(arg, 4) } as u32;
    let put = |v: u32| unsafe { mem::write(arg, 4, u64::from(v)) };
    Some(match request {
        TCGETS => {
            let b = term(n).to_bytes();
            for (i, w) in b.chunks(4).enumerate() {
                let mut x = [0u8; 4];
                x[..w.len()].copy_from_slice(w);
                // SAFETY: the guest's 36-byte `struct termios`.
                unsafe { mem::write(arg + 4 * i as u64, 4, u64::from(u32::from_le_bytes(x))) };
            }
            0
        }
        TCSETS | TCSETSW | TCSETSF => {
            let mut b = [0u8; 36];
            for i in 0..9u64 {
                // SAFETY: the guest's 36-byte `struct termios`.
                let w = unsafe { mem::read(arg + 4 * i, 4) } as u32;
                b[i as usize * 4..i as usize * 4 + 4].copy_from_slice(&w.to_le_bytes());
            }
            slot(n, |s| s.term = b);
            0
        }
        TIOCGWINSZ => {
            let (r, c) = slot(n, |s| (s.rows, s.cols)).unwrap_or((0, 0));
            // SAFETY: the guest's 8-byte `struct winsize`.
            unsafe {
                mem::write(arg, 2, u64::from(r));
                mem::write(arg + 2, 2, u64::from(c));
                mem::write(arg + 4, 4, 0);
            }
            0
        }
        TIOCSWINSZ => {
            // SAFETY: the guest's 8-byte `struct winsize`.
            let (r, c) = unsafe { (mem::read(arg, 2) as u16, mem::read(arg + 2, 2) as u16) };
            let changed = slot(n, |s| {
                let changed = (s.rows, s.cols) != (r, c);
                (s.rows, s.cols) = (r, c);
                changed
            });
            if changed == Some(true) {
                signal_foreground(n, SIGWINCH);
            }
            0
        }
        TIOCGPGRP => {
            put(slot(n, |s| s.foreground).unwrap_or(0));
            0
        }
        TIOCSPGRP => {
            let group = int();
            if group == 0 {
                -ESRCH
            } else {
                slot(n, |s| s.foreground = group);
                0
            }
        }
        TIOCGSID => {
            put(slot(n, |s| s.session).unwrap_or(0));
            0
        }
        FIONREAD => {
            let waiting = pipe::available(end.rx.as_raw_handle()).unwrap_or(0);
            let echo = if end.master { end.echo_waiting() } else { 0 };
            put(waiting + echo as u32);
            0
        }
        TIOCGPTN => {
            if end.master {
                put(n);
                0
            } else {
                -EINVAL
            }
        }
        TIOCPKT if end.master => {
            let packet = u32::from(int() != 0);
            slot(n, |s| s.packet = packet);
            0
        }
        TIOCGPKT if end.master => {
            put(slot(n, |s| s.packet).unwrap_or(0));
            0
        }
        TIOCPKT | TIOCGPKT => -ENOTTY,
        TIOCSPTLCK => {
            let locked = u32::from(int() != 0);
            slot(n, |s| s.locked = locked);
            0
        }
        _ => -EINVAL,
    })
}
