//! A terminal for the tests: a pseudo console of Windows, which has no window, with `elfo` in it.
//! What the test types arrives as keys, and what the screen shows comes back as text.

use std::ffi::c_void;
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Console::{
    COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
    InitializeProcThreadAttributeList, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};

const PSEUDOCONSOLE: usize = 0x0002_0016;
/// Longer than anything takes on a busy machine.
const PATIENCE: Duration = Duration::from_secs(60);

pub struct Terminal {
    console: HPCON,
    keys: Arc<Mutex<File>>,
    shown: Arc<Mutex<Vec<u8>>>,
    process: HANDLE,
    /// What was shown up to here was already looked at.
    seen: usize,
}

fn pipe() -> (File, File) {
    let (mut r, mut w): (HANDLE, HANDLE) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: outputs of this stack; each handle gets one owner.
    unsafe {
        assert!(CreatePipe(&mut r, &mut w, std::ptr::null(), 0) != 0);
        (File::from_raw_handle(r), File::from_raw_handle(w))
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// The text without the sequences that move the cursor and paint; a jump to another place is a
/// line of its own.
fn plain(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        if c == 'H' {
                            out.push('\n');
                        }
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\x07' || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[allow(dead_code)]
impl Terminal {
    /// Runs `elfo` with `args` in a console of 24 lines of 80 columns.
    pub fn open(args: &[&str], home: &std::path::Path) -> Terminal {
        let ((keys_in, keys), (screen, screen_out)) = (pipe(), pipe());
        let mut console: HPCON = 0;
        let size = COORD { X: 80, Y: 24 };
        // SAFETY: handles of the pipes above, which the console duplicates.
        let r = unsafe {
            CreatePseudoConsole(
                size,
                keys_in.as_raw_handle() as HANDLE,
                screen_out.as_raw_handle() as HANDLE,
                0,
                &mut console,
            )
        };
        assert!(r >= 0, "CreatePseudoConsole: {r:#x}");
        drop((keys_in, screen_out));
        let keys = Arc::new(Mutex::new(keys));
        let shown = Arc::new(Mutex::new(Vec::new()));
        listen(screen, Arc::clone(&shown), Arc::clone(&keys));

        let mut line = format!("\"{}\"", env!("CARGO_BIN_EXE_elfo"));
        for a in args {
            line += &format!(" \"{}\"", a.replace('"', "\\\""));
        }
        let mut line = wide(&line);
        let environment: Vec<u16> = std::env::vars()
            .filter(|(k, _)| !k.eq_ignore_ascii_case("ELFO_HOME") && !k.starts_with('='))
            .chain([("ELFO_HOME".to_string(), home.to_string_lossy().into_owned())])
            .flat_map(|(k, v)| wide(&format!("{k}={v}")))
            .chain([0])
            .collect();
        let mut size = 0;
        // SAFETY: the list lives in `list` until the process is made; the outputs are of here.
        let process = unsafe {
            InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size);
            let mut list = vec![0u8; size];
            let mut info: STARTUPINFOEXW = std::mem::zeroed();
            info.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            // Empty: those of the test, a pipe, would be taken otherwise.
            info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            info.lpAttributeList = list.as_mut_ptr().cast();
            assert!(InitializeProcThreadAttributeList(info.lpAttributeList, 1, 0, &mut size) != 0);
            assert!(
                UpdateProcThreadAttribute(
                    info.lpAttributeList,
                    0,
                    PSEUDOCONSOLE,
                    console as *const c_void,
                    size_of::<HPCON>(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                ) != 0
            );
            let mut made: PROCESS_INFORMATION = std::mem::zeroed();
            let ok = CreateProcessW(
                std::ptr::null(),
                line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                environment.as_ptr().cast(),
                std::ptr::null(),
                &raw const info.StartupInfo,
                &mut made,
            );
            assert!(ok != 0, "{}", std::io::Error::last_os_error());
            CloseHandle(made.hThread);
            made.hProcess
        };
        Terminal {
            console,
            keys,
            shown,
            process,
            seen: 0,
        }
    }

    pub fn press(&self, keys: &str) {
        let mut f = self.keys.lock().expect("the keys");
        f.write_all(keys.as_bytes()).expect("type");
    }

    /// All that was shown, without the sequences.
    pub fn text(&self) -> String {
        plain(&self.shown.lock().expect("the screen"))
    }

    /// Waits until the screen shows `what` after what was already waited for.
    pub fn expect(&mut self, what: &str) {
        assert!(
            self.shows(what, PATIENCE),
            "no {what:?} after {} of:\n{}",
            self.seen,
            self.text()
        );
    }

    /// The same, for as long as `time`; whether it was shown.
    pub fn shows(&mut self, what: &str, time: Duration) -> bool {
        let begin = Instant::now();
        loop {
            let text = self.text();
            if let Some(at) = text.get(self.seen..).and_then(|t| t.find(what)) {
                self.seen += at + what.len();
                return true;
            }
            if begin.elapsed() > time {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn resize(&self, rows: i16, cols: i16) {
        // SAFETY: a console that is open.
        let r = unsafe { ResizePseudoConsole(self.console, COORD { X: cols, Y: rows }) };
        assert!(r >= 0, "ResizePseudoConsole: {r:#x}");
    }

    /// The status `elfo` ended with.
    pub fn ends(&self) -> u32 {
        let mut code = 0;
        // SAFETY: the handle of the process, which this owns.
        unsafe {
            let r = WaitForSingleObject(self.process, PATIENCE.as_millis() as u32);
            assert!(r == WAIT_OBJECT_0, "did not end:\n{}", self.text());
            GetExitCodeProcess(self.process, &mut code);
        }
        code
    }

    /// Closes the window, as its button does.
    pub fn hang_up(&mut self) {
        let console = std::mem::take(&mut self.console);
        if console != 0 {
            // SAFETY: open until here.
            unsafe { ClosePseudoConsole(console) };
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // SAFETY: the handle of the process, closed once.
        unsafe {
            if WaitForSingleObject(self.process, 0) != WAIT_OBJECT_0 {
                TerminateProcess(self.process, 1);
            }
            CloseHandle(self.process);
        }
        self.hang_up();
    }
}

fn listen(mut screen: File, shown: Arc<Mutex<Vec<u8>>>, keys: Arc<Mutex<File>>) {
    std::thread::spawn(move || {
        let mut piece = [0; 4096];
        let mut asked = false;
        while let Ok(n @ 1..) = screen.read(&mut piece) {
            let mut s = shown.lock().expect("the screen");
            s.extend_from_slice(&piece[..n]);
            // The console asks what terminal this is, and waits for the answer.
            if !asked && s.windows(3).any(|w| w == b"\x1b[c") {
                asked = true;
                let _ = keys.lock().expect("the keys").write_all(b"\x1b[?61c");
            }
        }
    });
}
