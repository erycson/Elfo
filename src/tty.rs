//! Simulated terminal (`-t`). Windows has no tty device, so the loader makes one: the guest sees
//! a Linux terminal (`isatty`, `termios`, window size, line editing, echo, `^C`/`^Z`/`^D`), and the
//! host console is kept in raw VT mode underneath. The line discipline (canonical mode, echo,
//! erase/kill, signals) runs here, in the process that owns the console: the container itself for
//! `run -t`, and the `exec -t` client for `exec` (the guest then reads a pipe and only the
//! terminal settings travel to the client, in the `.tty` file of the request).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Console::{
    CONSOLE_SCREEN_BUFFER_INFO, GetConsoleMode, GetConsoleScreenBufferInfo, GetStdHandle,
    STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCP, SetConsoleMode, SetConsoleOutputCP,
};

pub const ISIG: u32 = 0o1;
pub const ICANON: u32 = 0o2;
pub const ECHO: u32 = 0o10;
pub const ECHOE: u32 = 0o20;
pub const ECHOK: u32 = 0o40;
pub const ECHONL: u32 = 0o100;
pub const ECHOCTL: u32 = 0o1000;
pub const ICRNL: u32 = 0o400;
pub const INLCR: u32 = 0o100;
pub const IGNCR: u32 = 0o200;
pub const OPOST: u32 = 0o1;
pub const ONLCR: u32 = 0o4;

pub const VINTR: usize = 0;
pub const VQUIT: usize = 1;
pub const VERASE: usize = 2;
pub const VKILL: usize = 3;
pub const VEOF: usize = 4;
pub const VSUSP: usize = 10;
pub const VWERASE: usize = 14;

/// `struct termios` of the kernel (what `TCGETS` returns): 36 bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Term {
    pub i: u32,
    pub o: u32,
    pub c: u32,
    pub l: u32,
    pub line: u8,
    pub cc: [u8; 19],
}

/// What a Linux terminal starts with (`stty sane`).
pub const SANE: Term = Term {
    i: 0o2400,
    o: 0o5,
    c: 0o277,
    l: 0o105073,
    line: 0,
    cc: [
        3, 28, 127, 21, 4, 0, 1, 0, 17, 19, 26, 0, 18, 15, 23, 22, 0, 0, 0,
    ],
};

impl Term {
    pub fn to_bytes(self) -> [u8; 36] {
        let mut b = [0u8; 36];
        for (n, v) in [self.i, self.o, self.c, self.l].iter().enumerate() {
            b[n * 4..n * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        b[16] = self.line;
        b[17..].copy_from_slice(&self.cc);
        b
    }

    pub fn from_bytes(b: &[u8]) -> Option<Term> {
        if b.len() < 36 {
            return None;
        }
        let w = |n: usize| u32::from_le_bytes([b[n], b[n + 1], b[n + 2], b[n + 3]]);
        let mut cc = [0u8; 19];
        cc.copy_from_slice(&b[17..36]);
        Some(Term {
            i: w(0),
            o: w(4),
            c: w(8),
            l: w(12),
            line: b[16],
            cc,
        })
    }
}

/// `-t` was asked for: the guest sees a terminal on descriptors 0, 1 and 2.
static ON: AtomicBool = AtomicBool::new(false);
static TERM: Mutex<Term> = Mutex::new(SANE);
/// `exec -t`: where the terminal settings are published for the client (`<base>.tty`).
static REMOTE: Mutex<Option<PathBuf>> = Mutex::new(None);
/// Foreground process group (`TIOCGPGRP`).
static FOREGROUND: AtomicU32 = AtomicU32::new(1);

pub fn enable() {
    ON.store(true, Ordering::Relaxed);
}

pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

pub fn foreground() -> u32 {
    FOREGROUND.load(Ordering::Relaxed)
}

pub fn set_foreground(g: u32) {
    FOREGROUND.store(g, Ordering::Relaxed);
}

/// The process of an `exec -t`: its terminal settings go to the client.
pub fn enable_remote(base: PathBuf) {
    enable();
    set_foreground(crate::tree::my());
    publish(&base, SANE);
    *REMOTE.lock().expect("tty mutex poisoned") = Some(base);
}

fn publish(base: &std::path::Path, t: Term) {
    let hex: String = t.to_bytes().iter().map(|b| format!("{b:02x}")).collect();
    let tmp = base.with_extension("ttyt");
    if std::fs::write(&tmp, hex).is_ok() {
        let _ = std::fs::rename(&tmp, base.with_extension("tty"));
    }
}

/// The settings published by the guest of an `exec -t` (client side).
pub fn published(base: &std::path::Path) -> Term {
    let Ok(text) = std::fs::read_to_string(base.with_extension("tty")) else {
        return SANE;
    };
    let bytes: Vec<u8> = (0..text.len() / 2)
        .filter_map(|n| u8::from_str_radix(text.get(n * 2..n * 2 + 2)?, 16).ok())
        .collect();
    Term::from_bytes(&bytes).unwrap_or(SANE)
}

pub fn get() -> Term {
    *TERM.lock().expect("tty mutex poisoned")
}

/// `TCSETS`: stores the settings and applies them where the console is.
pub fn set(t: Term) {
    *TERM.lock().expect("tty mutex poisoned") = t;
    if let Some(base) = REMOTE.lock().expect("tty mutex poisoned").as_ref() {
        publish(base, t);
    } else {
        apply_output(t);
    }
}

// ───────────────────────────── console (host side) ─────────────────────────────

fn std_handle(which: u32) -> HANDLE {
    // SAFETY: GetStdHandle has no preconditions.
    unsafe { GetStdHandle(which) }
}

fn is_console(h: HANDLE) -> bool {
    let mut m = 0;
    // SAFETY: a plain query; an invalid handle makes it fail.
    !h.is_null() && h as isize != -1 && unsafe { GetConsoleMode(h, &mut m) } != 0
}

pub fn stdout_is_console() -> bool {
    is_console(std_handle(STD_OUTPUT_HANDLE))
}

pub fn stdin_is_console() -> bool {
    is_console(std_handle(STD_INPUT_HANDLE))
}

/// Size of the console window as (rows, columns); (24, 80) without a console.
pub fn window_size() -> (u16, u16) {
    let out = std_handle(STD_OUTPUT_HANDLE);
    let mut i: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: the structure is the one the call fills in.
    if is_console(out) && unsafe { GetConsoleScreenBufferInfo(out, &mut i) } != 0 {
        let rows = (i.srWindow.Bottom - i.srWindow.Top + 1).max(1) as u16;
        let cols = (i.srWindow.Right - i.srWindow.Left + 1).max(1) as u16;
        return (rows, cols);
    }
    size_file().and_then(|f| read_size(&f)).unwrap_or((24, 80))
}

/// Where the size of a terminal with no console behind it is kept (`rows cols`); a `resize`
/// writes it.
fn size_file() -> Option<std::path::PathBuf> {
    std::env::var_os("ELFO_TTY_SIZE")
        .map(Into::into)
        .or_else(|| {
            // The control folder: what a sandboxed container can read of the host.
            std::env::var_os(crate::status::VAR_CTL)
                .map(|d| std::path::PathBuf::from(d).join(SIZE_FILE))
        })
}

pub const SIZE_FILE: &str = "tty.size";

fn read_size(path: &std::path::Path) -> Option<(u16, u16)> {
    let t = std::fs::read_to_string(path).ok()?;
    let mut it = t.split_whitespace().filter_map(|x| x.parse().ok());
    Some((it.next()?, it.next()?))
}

/// Follows the size of a terminal with no console: `changed` runs after each new one.
pub fn watch_size(mut changed: impl FnMut() + Send + 'static) {
    if is_console(std_handle(STD_OUTPUT_HANDLE)) || size_file().is_none() {
        return;
    }
    // Read before the thread starts: a change made meanwhile is not taken for the start.
    let mut last = window_size();
    let _ = std::thread::Builder::new()
        .name("tty-size".into())
        .stack_size(256 << 10)
        .spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_millis(100));
                let now = window_size();
                if now != last {
                    last = now;
                    changed();
                }
            }
        });
}

const ENABLE_PROCESSED_INPUT: u32 = 0x1;
const ENABLE_LINE_INPUT: u32 = 0x2;
const ENABLE_ECHO_INPUT: u32 = 0x4;
const ENABLE_QUICK_EDIT_MODE: u32 = 0x40;
const ENABLE_EXTENDED_FLAGS: u32 = 0x80;
const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x200;
const ENABLE_PROCESSED_OUTPUT: u32 = 0x1;
const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x4;
const DISABLE_NEWLINE_AUTO_RETURN: u32 = 0x8;

static SAVED: Mutex<Option<(u32, u32)>> = Mutex::new(None);

/// Puts the console in the state a terminal emulator would have: keys arrive as bytes (VT
/// sequences for the special ones), nothing is edited or echoed by Windows, output understands
/// escape sequences and UTF-8. The previous modes come back with `restore`.
pub fn grab_console() {
    let (i, o) = (std_handle(STD_INPUT_HANDLE), std_handle(STD_OUTPUT_HANDLE));
    let (mut mi, mut mo) = (0, 0);
    // SAFETY: plain queries and settings on the process's own console handles.
    unsafe {
        if is_console(i) && GetConsoleMode(i, &mut mi) != 0 {
            let mut saved = SAVED.lock().expect("tty mutex poisoned");
            if saved.is_none() {
                GetConsoleMode(o, &mut mo);
                *saved = Some((mi, mo));
            }
            SetConsoleMode(
                i,
                (mi & !(ENABLE_LINE_INPUT
                    | ENABLE_ECHO_INPUT
                    | ENABLE_PROCESSED_INPUT
                    | ENABLE_QUICK_EDIT_MODE))
                    | ENABLE_VIRTUAL_TERMINAL_INPUT
                    | ENABLE_EXTENDED_FLAGS,
            );
            SetConsoleCP(65001);
        }
        if is_console(o) && GetConsoleMode(o, &mut mo) != 0 {
            SetConsoleMode(
                o,
                mo | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING,
            );
            SetConsoleOutputCP(65001);
        }
    }
}

/// `OPOST|ONLCR` off means the guest wants `\n` to stay a plain line feed.
pub fn apply_output(t: Term) {
    let o = std_handle(STD_OUTPUT_HANDLE);
    let mut m = 0;
    // SAFETY: plain query and setting on the process's console handle.
    unsafe {
        if is_console(o) && GetConsoleMode(o, &mut m) != 0 {
            let m = if t.o & OPOST != 0 && t.o & ONLCR != 0 {
                m & !DISABLE_NEWLINE_AUTO_RETURN
            } else {
                m | DISABLE_NEWLINE_AUTO_RETURN
            };
            SetConsoleMode(o, m);
        }
    }
}

/// Gives the console back as it was.
pub fn restore() {
    put_back(SAVED.lock().expect("tty mutex poisoned").take());
}

/// The same for a process that dies in a panic, which waits for nobody.
pub fn restore_now() {
    if let Ok(mut saved) = SAVED.try_lock() {
        put_back(saved.take());
    }
}

fn put_back(saved: Option<(u32, u32)>) {
    if let Some((i, o)) = saved {
        // SAFETY: the modes the console had when it was grabbed.
        unsafe {
            SetConsoleMode(std_handle(STD_INPUT_HANDLE), i);
            SetConsoleMode(std_handle(STD_OUTPUT_HANDLE), o);
        }
    }
}

// ───────────────────────────── line discipline ─────────────────────────────

/// Bytes between the keyboard and the guest's `read`.
#[derive(Default)]
pub struct Discipline {
    /// Line being edited (canonical mode).
    line: Vec<u8>,
    /// What a `read` can take now.
    ready: VecDeque<u8>,
    /// `^D` on an empty line: the next `read` returns 0.
    eof: bool,
}

/// What came of feeding the keyboard's bytes: echo for the screen and signals to deliver.
#[derive(Default)]
pub struct Fed {
    pub echo: Vec<u8>,
    pub signals: Vec<u32>,
}

impl Discipline {
    pub fn has_data(&self) -> bool {
        !self.ready.is_empty() || self.eof
    }

    /// Takes what is ready into `buf`; `Some(0)` is the end of file of `^D`.
    pub fn take(&mut self, buf: &mut [u8]) -> Option<usize> {
        if !self.ready.is_empty() {
            let n = buf.len().min(self.ready.len());
            for slot in buf.iter_mut().take(n) {
                *slot = self.ready.pop_front().unwrap_or(0);
            }
            return Some(n);
        }
        if self.eof {
            self.eof = false;
            return Some(0);
        }
        None
    }

    /// The input ended (the console closed): what is half written is delivered.
    pub fn flush(&mut self) {
        self.ready.extend(self.line.drain(..));
    }

    pub fn feed(&mut self, bytes: &[u8], t: Term) -> Fed {
        let mut out = Fed::default();
        let canon = t.l & ICANON != 0;
        for &raw in bytes {
            let mut b = raw;
            if t.l & ISIG != 0 {
                let sig = if b == t.cc[VINTR] {
                    Some((2, "^C"))
                } else if b == t.cc[VQUIT] {
                    Some((3, "^\\"))
                } else if b == t.cc[VSUSP] {
                    Some((20, "^Z"))
                } else {
                    None
                };
                if let Some((s, shown)) = sig {
                    self.line.clear();
                    out.signals.push(s);
                    if t.l & ECHO != 0 {
                        out.echo.extend_from_slice(shown.as_bytes());
                        out.echo.extend_from_slice(b"\r\n");
                    }
                    continue;
                }
            }
            if b == b'\r' {
                if t.i & IGNCR != 0 {
                    continue;
                }
                if t.i & ICRNL != 0 {
                    b = b'\n';
                }
            } else if b == b'\n' && t.i & INLCR != 0 {
                b = b'\r';
            }
            if !canon {
                self.ready.push_back(b);
                echo(&mut out.echo, b, t);
                continue;
            }
            if b == t.cc[VERASE] || b == 8 {
                if let Some(n) = self.line.pop() {
                    // A UTF-8 character leaves as a whole.
                    let mut n = n;
                    while n & 0xC0 == 0x80 {
                        match self.line.pop() {
                            Some(p) => n = p,
                            None => break,
                        }
                    }
                    if t.l & ECHO != 0 && t.l & ECHOE != 0 {
                        out.echo.extend_from_slice(b"\x08 \x08");
                    }
                }
            } else if b == t.cc[VKILL] {
                let n = self.line.drain(..).filter(|c| c & 0xC0 != 0x80).count();
                if t.l & ECHO != 0 && t.l & ECHOK != 0 {
                    for _ in 0..n {
                        out.echo.extend_from_slice(b"\x08 \x08");
                    }
                }
            } else if b == t.cc[VWERASE] {
                while self.line.last() == Some(&b' ') {
                    self.line.pop();
                    if t.l & ECHO != 0 {
                        out.echo.extend_from_slice(b"\x08 \x08");
                    }
                }
                while self.line.last().is_some_and(|c| *c != b' ') {
                    self.line.pop();
                    if t.l & ECHO != 0 {
                        out.echo.extend_from_slice(b"\x08 \x08");
                    }
                }
            } else if b == t.cc[VEOF] {
                if self.line.is_empty() {
                    self.eof = true;
                } else {
                    self.ready.extend(self.line.drain(..));
                }
            } else if b == b'\n' {
                self.line.push(b);
                self.ready.extend(self.line.drain(..));
                if t.l & (ECHO | ECHONL) != 0 {
                    out.echo.extend_from_slice(b"\r\n");
                }
            } else {
                self.line.push(b);
                echo(&mut out.echo, b, t);
            }
        }
        out
    }
}

fn echo(out: &mut Vec<u8>, b: u8, t: Term) {
    if t.l & ECHO == 0 {
        return;
    }
    if b == b'\n' {
        out.extend_from_slice(b"\r\n");
    } else if b < 32 && b != b'\t' && t.l & ECHOCTL != 0 {
        out.push(b'^');
        out.push(b + 64);
    } else if b == 127 && t.l & ECHOCTL != 0 {
        out.extend_from_slice(b"^?");
    } else {
        out.push(b);
    }
}

// ───────────────────────────── reading the console (guest) ─────────────────────────────

static INPUT: Mutex<Option<Discipline>> = Mutex::new(None);

pub fn ready() -> bool {
    INPUT
        .lock()
        .expect("tty mutex poisoned")
        .as_ref()
        .is_some_and(Discipline::has_data)
}

/// What the guest of an `exec -t` wrote, as a remote terminal must get it: `\n` becomes
/// `\r\n` while the guest asks for it (`ONLCR`).
pub fn output_bytes(base: &std::path::Path, data: &[u8]) -> Vec<u8> {
    let t = published(base);
    if t.o & OPOST == 0 || t.o & ONLCR == 0 {
        return data.to_vec();
    }
    let mut out = Vec::with_capacity(data.len() + 8);
    for &b in data {
        if b == b'\n' {
            out.push(b'\r');
        }
        out.push(b);
    }
    out
}

/// The echo goes to the screen the guest writes to.
pub fn show_bytes(bytes: &[u8]) {
    show(bytes);
}

fn show(bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    use std::io::Write;
    let out = std_handle(STD_OUTPUT_HANDLE);
    if out.is_null() || out as isize == -1 {
        return;
    }
    // SAFETY: the handle belongs to the process; ManuallyDrop keeps it from being closed here.
    let mut f = std::mem::ManuallyDrop::new(unsafe {
        <std::fs::File as std::os::windows::io::FromRawHandle>::from_raw_handle(out)
    });
    let _ = f.write_all(bytes);
}

/// `read` of descriptor 0 when it is a terminal. `raw` reads what the console has (blocks).
pub fn read(buf: &mut [u8], mut raw: impl FnMut(&mut [u8]) -> i64) -> i64 {
    let mut chunk = vec![0u8; 4096];
    loop {
        {
            let mut g = INPUT.lock().expect("tty mutex poisoned");
            if let Some(n) = g.get_or_insert_with(Discipline::default).take(buf) {
                return n as i64;
            }
        }
        let n = raw(&mut chunk);
        if n < 0 {
            return n;
        }
        let t = get();
        let fed = {
            let mut g = INPUT.lock().expect("tty mutex poisoned");
            let d = g.get_or_insert_with(Discipline::default);
            if n == 0 {
                d.flush();
                d.eof = d.ready.is_empty();
                Fed::default()
            } else {
                d.feed(&chunk[..n as usize], t)
            }
        };
        show(&fed.echo);
        for s in fed.signals {
            // The foreground group gets the signal, as the terminal driver does.
            let _ = crate::signals::kill((-i64::from(foreground())) as u64, u64::from(s));
        }
        if n == 0 {
            let mut g = INPUT.lock().expect("tty mutex poisoned");
            let d = g.get_or_insert_with(Discipline::default);
            return d.take(buf).map_or(0, |n| n as i64);
        }
    }
}

// ───────────────────────────── ioctl ─────────────────────────────

const TCGETS: u64 = 0x5401;
const TCSETS: u64 = 0x5402;
const TCSETSW: u64 = 0x5403;
const TCSETSF: u64 = 0x5404;
const TCSBRK: u64 = 0x5409;
const TIOCSCTTY: u64 = 0x540E;
const TIOCGPGRP: u64 = 0x540F;
const TIOCSPGRP: u64 = 0x5410;
const TIOCOUTQ: u64 = 0x5411;
const TIOCGWINSZ: u64 = 0x5413;
const TIOCSWINSZ: u64 = 0x5414;
const TCFLSH: u64 = 0x540B;
const TIOCNOTTY: u64 = 0x5422;
const TIOCGSID: u64 = 0x5429;

/// Window size the `exec -t` client published (`<base>.size`: `rows cols`).
fn remote_size() -> Option<(u16, u16)> {
    let base = REMOTE.lock().expect("tty mutex poisoned").clone()?;
    read_size(&base.with_extension("size"))
}

pub fn publish_size(base: &std::path::Path) {
    let (r, c) = window_size();
    let _ = std::fs::write(base.with_extension("size"), format!("{r} {c}"));
}

/// Terminal requests of the guest; `None` when `request` is not one of them.
pub fn ioctl(fd: u64, request: u64, arg: u64) -> Option<i64> {
    use crate::mem;
    use crate::sys::errno::{EFAULT, ENOTTY};
    if !matches!(
        request,
        TCGETS
            | TCSETS
            | TCSETSW
            | TCSETSF
            | TCSBRK
            | TIOCSCTTY
            | TIOCGPGRP
            | TIOCSPGRP
            | TIOCOUTQ
            | TIOCGWINSZ
            | TIOCSWINSZ
            | TCFLSH
            | TIOCNOTTY
            | TIOCGSID
    ) {
        return None;
    }
    if !on() || fd > 2 {
        return Some(-ENOTTY);
    }
    let need = |a: u64| if a == 0 { Err(-EFAULT) } else { Ok(()) };
    Some(match request {
        TCGETS => match need(arg) {
            // SAFETY: the guest's 36-byte `struct termios`.
            Ok(()) => {
                let b = get().to_bytes();
                for (n, w) in b.chunks(4).enumerate() {
                    let mut x = [0u8; 4];
                    x[..w.len()].copy_from_slice(w);
                    unsafe { mem::write(arg + 4 * n as u64, 4, u64::from(u32::from_le_bytes(x))) };
                }
                0
            }
            Err(e) => e,
        },
        TCSETS | TCSETSW | TCSETSF => match need(arg) {
            Ok(()) => {
                let mut b = [0u8; 36];
                for n in 0..9u64 {
                    // SAFETY: the guest's 36-byte `struct termios`.
                    let w = unsafe { mem::read(arg + 4 * n, 4) } as u32;
                    b[n as usize * 4..n as usize * 4 + 4].copy_from_slice(&w.to_le_bytes());
                }
                if let Some(t) = Term::from_bytes(&b) {
                    if request == TCSETSF {
                        *INPUT.lock().expect("tty mutex poisoned") = None;
                    }
                    set(t);
                }
                0
            }
            Err(e) => e,
        },
        TIOCGWINSZ => match need(arg) {
            Ok(()) => {
                let (r, c) = remote_size().unwrap_or_else(window_size);
                // SAFETY: the guest's 8-byte `struct winsize`.
                unsafe {
                    mem::write(arg, 2, u64::from(r));
                    mem::write(arg + 2, 2, u64::from(c));
                    mem::write(arg + 4, 4, 0);
                }
                0
            }
            Err(e) => e,
        },
        TIOCGPGRP => match need(arg) {
            Ok(()) => {
                // SAFETY: the guest's int.
                unsafe { mem::write(arg, 4, u64::from(foreground())) };
                0
            }
            Err(e) => e,
        },
        TIOCSPGRP => match need(arg) {
            Ok(()) => {
                // SAFETY: the guest's int.
                set_foreground(unsafe { mem::read(arg, 4) } as u32);
                0
            }
            Err(e) => e,
        },
        TIOCGSID => match need(arg) {
            Ok(()) => {
                // SAFETY: the guest's int.
                unsafe { mem::write(arg, 4, 1) };
                0
            }
            Err(e) => e,
        },
        TIOCOUTQ => match need(arg) {
            Ok(()) => {
                // SAFETY: the guest's int.
                unsafe { mem::write(arg, 4, 0) };
                0
            }
            Err(e) => e,
        },
        TCFLSH => {
            *INPUT.lock().expect("tty mutex poisoned") = None;
            0
        }
        // The window size, the controlling terminal and the break need no action here.
        _ => 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_line_is_delivered_at_newline_with_echo() {
        let mut d = Discipline::default();
        let f = d.feed(b"ab", SANE);
        assert_eq!(f.echo, b"ab");
        assert!(!d.has_data());
        let f = d.feed(b"\r", SANE);
        assert_eq!(f.echo, b"\r\n");
        let mut buf = [0u8; 8];
        assert_eq!(d.take(&mut buf), Some(3));
        assert_eq!(&buf[..3], b"ab\n");
    }

    #[test]
    fn erase_and_kill_edit_the_line() {
        let mut d = Discipline::default();
        d.feed(b"abc\x7f", SANE);
        d.feed(b"\n", SANE);
        let mut buf = [0u8; 8];
        assert_eq!(d.take(&mut buf), Some(3));
        assert_eq!(&buf[..3], b"ab\n");
        d.feed(b"xyz\x15q\n", SANE);
        assert_eq!(d.take(&mut buf), Some(2));
        assert_eq!(&buf[..2], b"q\n");
    }

    #[test]
    fn ctrl_c_signals_and_ctrl_d_ends_the_input() {
        let mut d = Discipline::default();
        let f = d.feed(b"x\x03", SANE);
        assert_eq!(f.signals, vec![2]);
        assert!(!d.has_data());
        d.feed(b"\x04", SANE);
        let mut buf = [0u8; 4];
        assert_eq!(d.take(&mut buf), Some(0));
        assert_eq!(d.take(&mut buf), None);
    }

    #[test]
    fn raw_mode_passes_bytes_without_echo_or_signals() {
        let raw = Term {
            l: SANE.l & !(ICANON | ECHO | ISIG),
            ..SANE
        };
        let mut d = Discipline::default();
        let f = d.feed(b"a\x03", raw);
        assert!(f.echo.is_empty() && f.signals.is_empty());
        let mut buf = [0u8; 4];
        assert_eq!(d.take(&mut buf), Some(2));
    }

    #[test]
    fn termios_round_trips_through_its_kernel_layout() {
        assert_eq!(Term::from_bytes(&SANE.to_bytes()), Some(SANE));
    }
}
