//! The host's side of a terminal. The terminal itself is one of the container's
//! ([`crate::files::pty`]), with its line discipline and settings; here are the Windows console
//! that shows it, kept in raw VT mode underneath, and the threads that take what is typed there
//! to the terminal and what the programs write there back.

use crate::files::pty::{self, Host};
use crate::files::{console, pipe};
use crate::threads;
use std::fs::File;
use std::io::{Read, Write};
use std::mem::ManuallyDrop;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType};
use windows_sys::Win32::System::Console::{
    CONSOLE_SCREEN_BUFFER_INFO, GetConsoleMode, GetConsoleScreenBufferInfo, GetStdHandle,
    STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCP, SetConsoleMode, SetConsoleOutputCP,
};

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

/// Runs `f` on the screen: of the output, or, when that goes through a pipe on its way to the
/// console (the process outside the sandbox copies it), of the console that has the keys.
fn on_screen<R>(f: impl FnOnce(HANDLE) -> R) -> Option<R> {
    let out = std_handle(STD_OUTPUT_HANDLE);
    if is_console(out) {
        return Some(f(out));
    }
    if !stdin_is_console() {
        return None;
    }
    let screen = (File::options().read(true).write(true))
        .open("CONOUT$")
        .ok()?;
    Some(f(screen.as_raw_handle()))
}

/// Size of the console window as (rows, columns); without a console, what a `resize` said, or
/// (24, 80).
pub fn window_size() -> (u16, u16) {
    let window = |out: HANDLE| {
        // SAFETY: plain data, all zeroes is valid; the structure is the one the call fills in.
        let mut i: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: as above.
        (unsafe { GetConsoleScreenBufferInfo(out, &mut i) } != 0).then(|| {
            let rows = (i.srWindow.Bottom - i.srWindow.Top + 1).max(1) as u16;
            let cols = (i.srWindow.Right - i.srWindow.Left + 1).max(1) as u16;
            (rows, cols)
        })
    };
    on_screen(window)
        .flatten()
        .or_else(|| read_size(&size_file()?))
        .unwrap_or((24, 80))
}

/// Where the size of a terminal with no console behind it is kept (`rows cols`); a `resize`
/// writes it.
fn size_file() -> Option<PathBuf> {
    std::env::var_os(VAR_SIZE).map(Into::into).or_else(|| {
        // The control folder: what a sandboxed container can read of the host.
        std::env::var_os(crate::status::VAR_CTL).map(|d| PathBuf::from(d).join(SIZE_FILE))
    })
}

pub const SIZE_FILE: &str = "tty.size";
/// The path of that file, for a container with no control folder of its own.
pub const VAR_SIZE: &str = "ELFO_TTY_SIZE";
/// The same for those who write it: a field of the running container.
pub const SIZE_FIELD: &str = "tty_size";

fn read_size(path: &Path) -> Option<(u16, u16)> {
    let t = std::fs::read_to_string(path).ok()?;
    let mut it = t.split_whitespace().filter_map(|x| x.parse().ok());
    Some((it.next()?, it.next()?))
}

/// Follows the size of the window: `changed` runs after each new one, starting from `last`.
pub fn watch_size(mut last: (u16, u16), mut changed: impl FnMut((u16, u16)) + Send + 'static) {
    worker("tty-size", move || {
        loop {
            std::thread::sleep(Duration::from_millis(100));
            let now = window_size();
            if now != last {
                last = now;
                changed(now);
            }
        }
    });
}

fn worker(name: &str, f: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new()
        .name(name.into())
        .stack_size(256 << 10)
        .spawn(f);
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
/// escape sequences and UTF-8, and `\n` only goes down (the line discipline adds the `\r`). The
/// previous modes come back with `restore`.
/// Without `keys` they stay with Windows, for which `^C` ends the run.
pub fn grab_console(keys: bool) {
    let i = std_handle(STD_INPUT_HANDLE);
    let mut mi = 0;
    // SAFETY: a plain query of the process's own console handle.
    if !is_console(i) || unsafe { GetConsoleMode(i, &mut mi) } == 0 {
        return;
    }
    let screen = |o: HANDLE| {
        let mut mo = 0;
        // SAFETY: plain query and settings on the console's screen.
        unsafe {
            GetConsoleMode(o, &mut mo);
            SetConsoleMode(
                o,
                mo | ENABLE_PROCESSED_OUTPUT
                    | ENABLE_VIRTUAL_TERMINAL_PROCESSING
                    | DISABLE_NEWLINE_AUTO_RETURN,
            );
            SetConsoleOutputCP(65001);
        }
        mo
    };
    let mo = on_screen(screen).unwrap_or(0);
    let mut saved = SAVED.lock().expect("tty mutex poisoned");
    saved.get_or_insert((mi, mo));
    if !keys {
        return;
    }
    // SAFETY: settings on the process's own console handle.
    unsafe {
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
        unsafe { SetConsoleMode(std_handle(STD_INPUT_HANDLE), i) };
        if o != 0 {
            // SAFETY: as above.
            on_screen(|h| unsafe { SetConsoleMode(h, o) });
        }
    }
}

// ───────────────────────────── the keyboard ─────────────────────────────

/// Hands `typed` what comes in the standard input, as it comes, until that is over or `typed`
/// says so (false). The keys of a console are its bytes, `^Z` and all.
pub fn read_keyboard(mut typed: impl FnMut(&[u8]) -> bool) {
    let h = std_handle(STD_INPUT_HANDLE);
    if is_console(h) {
        return console::keys(h, typed);
    }
    if h.is_null() || h as isize == -1 {
        return;
    }
    // SAFETY: an invalid handle only makes the query fail.
    let kind = unsafe { GetFileType(h) };
    if !matches!(kind, FILE_TYPE_PIPE | FILE_TYPE_DISK) {
        return;
    }
    // SAFETY: the handle belongs to the process; ManuallyDrop keeps it from being closed here.
    let mut f = ManuallyDrop::new(unsafe { File::from_raw_handle(h) });
    let mut buf = vec![0u8; 16 << 10];
    let mut quiet = 0;
    loop {
        // A read that waits in a pipe holds back whoever else asks something of the handle.
        if kind == FILE_TYPE_PIPE {
            match pipe::available(h) {
                None => return,
                Some(0) => {
                    quiet = (quiet + 1).min(10);
                    std::thread::sleep(Duration::from_millis(quiet));
                    continue;
                }
                Some(_) => quiet = 0,
            }
        }
        match f.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) if !typed(&buf[..n]) => return,
            Ok(_) => {}
        }
    }
}

// ───────────────────────────── the terminal of a container ─────────────────────────────

/// Types `data` on the terminal, waiting for room; false once it is over.
fn type_all(host: Host, mut data: &[u8]) -> bool {
    while !data.is_empty() {
        let taken = {
            let _p = threads::port_host();
            host.type_in(data)
        };
        match taken {
            None => return false,
            Some(0) => std::thread::sleep(Duration::from_millis(5)),
            Some(n) => data = &data[n..],
        }
    }
    true
}

/// Who takes what the programs write to where it is seen.
#[derive(Default)]
struct Screen {
    /// Something was taken and is still being written.
    busy: AtomicBool,
    shown: AtomicU64,
}

impl Screen {
    /// Until the terminal hangs up.
    fn show(&self, host: Host, mut out: impl Write) {
        let mut buf = vec![0u8; 32 << 10];
        let bells = {
            let _p = threads::port_host();
            host.listen()
        };
        loop {
            bells.reset();
            self.busy.store(true, SeqCst);
            let got = {
                let _p = threads::port_host();
                host.output(&mut buf)
            };
            match got {
                Some(0) => {
                    self.busy.store(false, SeqCst);
                    pty::sleep_on(&bells, Duration::from_millis(100));
                }
                Some(n) => {
                    // With nobody to see it, the programs go on all the same.
                    let _ = out.write_all(&buf[..n]);
                    self.shown.fetch_add(1, SeqCst);
                    self.busy.store(false, SeqCst);
                }
                None => {
                    self.busy.store(false, SeqCst);
                    return;
                }
            }
        }
    }

    /// Waits until everything written is seen. Gives up on a screen that takes nothing.
    fn drain(&self, host: Host) {
        host.let_go();
        let (mut seen, mut since) = (0, Instant::now());
        while !host.is_drained() || self.busy.load(SeqCst) {
            let shown = self.shown.load(SeqCst);
            if shown != seen {
                (seen, since) = (shown, Instant::now());
            }
            if since.elapsed() > Duration::from_secs(10) {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// The terminal of this container's first program, once there.
static MASTER: Mutex<Option<(Host, Arc<Screen>)>> = Mutex::new(None);

fn master() -> Option<(Host, Arc<Screen>)> {
    MASTER.lock().expect("tty mutex poisoned").clone()
}

/// "0": what is typed is not for the terminal (`-t` without `-i`).
pub const VAR_INPUT: &str = "ELFO_TTY_INPUT";

/// `-t`: gives the first program its terminal, before it starts.
pub fn start() {
    if std::env::var_os("ELFO_TTY").is_none_or(|v| v != "1") {
        return;
    }
    let size = window_size();
    let Some(host) = pty::host(size) else { return };
    crate::files::on_terminal(&host.slave());
    let screen = Arc::new(Screen::default());
    *MASTER.lock().expect("tty mutex poisoned") = Some((host, screen.clone()));
    let input = std::env::var_os(VAR_INPUT).is_none_or(|v| v != "0");
    grab_console(input);
    worker("tty-output", move || {
        // SAFETY: the handle belongs to the process; ManuallyDrop keeps it from being closed here.
        let out =
            ManuallyDrop::new(unsafe { File::from_raw_handle(std_handle(STD_OUTPUT_HANDLE)) });
        screen.show(host, &*out);
    });
    if input {
        worker("tty-input", move || {
            let console = stdin_is_console();
            read_keyboard(|data| type_all(host, data));
            // The end of an attached input leaves a terminal as it is; a console that is gone
            // does not.
            if console {
                let _p = threads::port_host();
                host.hang_up();
            }
        });
    }
    watch_size(size, move |size| {
        let _p = threads::port_host();
        host.resize(size);
    });
}

/// The programs are over: what they wrote is seen before this process ends, and the console is
/// given back.
pub fn finish() {
    if let Some((host, screen)) = master() {
        screen.drain(host);
    }
    restore();
}

/// The window was closed. False without a terminal.
pub fn hang_up() -> bool {
    let master = master();
    if let Some((host, _)) = &master {
        host.hang_up();
    }
    master.is_some()
}

/// The terminal of an `exec -t`, whose other side is files the client reads and writes: `in` has
/// what is typed, `size` the window, and `out` gets what is shown.
pub struct Remote {
    host: Host,
    screen: Arc<Screen>,
    over: Arc<AtomicBool>,
}

/// What an `exec -t` shows, until its client detaches: then it goes nowhere.
struct Shown {
    out: File,
    left: PathBuf,
    over: bool,
}

impl Write for Shown {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if !self.over && self.left.exists() {
            self.over = true;
            let _ = self.out.set_len(0);
        }
        if !self.over {
            self.out.write_all(data)?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Remote {
    pub fn open(base: &Path) -> Option<Remote> {
        let size = read_size(&base.with_extension("size")).unwrap_or((24, 80));
        Some(Remote {
            host: pty::host(size)?,
            screen: Arc::default(),
            over: Arc::default(),
        })
    }

    /// In the process of the exec: the terminal becomes that of its session.
    pub fn take(&self) {
        crate::files::on_terminal(&self.host.slave());
    }

    pub fn serve(&self, base: &Path) {
        let host = self.host;
        if let Ok(out) = File::options()
            .append(true)
            .open(base.with_extension("out"))
        {
            let screen = self.screen.clone();
            let out = Shown {
                out,
                left: base.with_extension(crate::engine::LEFT_MARK),
                over: false,
            };
            worker("exec-output", move || screen.show(host, out));
        }
        let (over, base) = (self.over.clone(), base.to_path_buf());
        worker("exec-input", move || {
            let mut input = File::open(base.with_extension("in")).ok();
            let mut buf = vec![0u8; 16 << 10];
            let mut quiet = 0;
            let mut turn = 0;
            while !over.load(SeqCst) {
                if turn == 0
                    && let Some(size) = read_size(&base.with_extension("size"))
                {
                    let _p = threads::port_host();
                    host.resize(size);
                }
                turn = (turn + 1) % 4;
                match input.as_mut().map(|f| f.read(&mut buf)) {
                    Some(Ok(n)) if n > 0 => {
                        quiet = 0;
                        if !type_all(host, &buf[..n]) {
                            return;
                        }
                    }
                    _ => {
                        quiet = (quiet + 1).min(15);
                        std::thread::sleep(Duration::from_millis(quiet));
                    }
                }
            }
        });
    }

    /// The program ended: the terminal hangs up, and what was written reaches the client.
    pub fn close(self) {
        self.over.store(true, SeqCst);
        {
            let _p = threads::port_host();
            self.host.hang_up();
        }
        self.screen.drain(self.host);
        let _p = threads::port_host();
        self.host.free();
    }
}
