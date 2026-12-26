//! What a descriptor sent to another container (`SCM_RIGHTS`) needs from the process that has it,
//! such as a file of a mounted volume or a stream of sound: the other one's requests about it go
//! there, over a named pipe between the user's processes outside an `AppContainer`. The processes
//! of the containers have theirs among themselves (`vmaccess`, `procpeer`).

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_UNLIMITED_INSTANCES,
};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use crate::tree;

/// The pipes this process serves.
static SERVED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// No message is longer: the data of one write and its few numbers.
const LIMIT: usize = 4 << 20;

fn path(name: &str) -> String {
    // In an `AppContainer` no pipe can be made but below `LOCAL`.
    format!(r"\\.\pipe\LOCAL\elfo-peer-{name}")
}

fn send(pipe: &mut File, data: &[u8]) -> io::Result<()> {
    pipe.write_all(&(data.len() as u32).to_le_bytes())?;
    pipe.write_all(data)
}

fn receive(pipe: &mut File) -> io::Result<Vec<u8>> {
    let mut size = [0; 4];
    pipe.read_exact(&mut size)?;
    let size = u32::from_le_bytes(size) as usize;
    if size > LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut data = vec![0; size];
    pipe.read_exact(&mut data)?;
    Ok(data)
}

fn instance(wide: &[u16]) -> Option<File> {
    // SAFETY: a NUL-terminated name; default security, which lets only the user write.
    let h = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            PIPE_ACCESS_DUPLEX,
            PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            65536,
            65536,
            0,
            std::ptr::null(),
        )
    };
    // SAFETY: the new handle is owned by the file.
    (h != INVALID_HANDLE_VALUE).then(|| unsafe { File::from_raw_handle(h) })
}

/// Whether this process serves `name`.
pub fn serves(name: &str) -> bool {
    SERVED.lock().expect("pipes").contains(name)
}

/// Answers on the pipe `name` with `answer` from now on; a second time changes nothing. False if
/// Windows gives no pipe.
pub fn serve(name: &str, answer: impl Fn(&[u8]) -> Vec<u8> + Send + Sync + 'static) -> bool {
    if !SERVED.lock().expect("pipes").insert(name.to_string()) {
        return true;
    }
    let wide: Vec<u16> = path(name).encode_utf16().chain([0]).collect();
    // The first instance is there before the descriptor arrives.
    let Some(mut pipe) = instance(&wide) else {
        crate::trace!("no pipe {name}: {}", io::Error::last_os_error());
        SERVED.lock().expect("pipes").remove(name);
        return false;
    };
    let answer = Arc::new(answer);
    let accepting = std::thread::spawn(move || {
        loop {
            // SAFETY: a pipe handle of this thread.
            let connected = unsafe {
                ConnectNamedPipe(pipe.as_raw_handle(), std::ptr::null_mut()) != 0
                    || GetLastError() == ERROR_PIPE_CONNECTED
            };
            let Some(next) = instance(&wide) else {
                return;
            };
            let mut served = std::mem::replace(&mut pipe, next);
            if !connected {
                continue;
            }
            let answer = Arc::clone(&answer);
            let answering = std::thread::spawn(move || {
                while let Ok(request) = receive(&mut served) {
                    if send(&mut served, &answer(&request)).is_err() {
                        break;
                    }
                }
            });
            crate::threads::answers_others(&answering);
        }
    });
    crate::threads::answers_others(&accepting);
    true
}

/// How often whoever waits for a process makes sure that it can still answer.
const LOOK: Duration = Duration::from_millis(10);

/// One transfer on `pipe`, opened for overlapped ones, that ends at `until`, or once there is no
/// `hope` of it.
fn by(
    pipe: &File,
    until: Instant,
    hope: &impl Fn() -> bool,
    start: impl Fn(HANDLE, *mut OVERLAPPED) -> i32,
) -> io::Result<usize> {
    let h = pipe.as_raw_handle();
    // SAFETY: the event is closed below, and the transfer has ended when `o` goes: it is waited
    // for, also after it is given up.
    unsafe {
        let event = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut o: OVERLAPPED = std::mem::zeroed();
        o.hEvent = event;
        let mut n = 0;
        let started = start(h, &mut o) != 0 || GetLastError() == ERROR_IO_PENDING;
        let mut late = false;
        let done = started && {
            loop {
                let left = until.saturating_duration_since(Instant::now());
                if WaitForSingleObject(event, left.min(LOOK).as_millis() as u32) == WAIT_OBJECT_0 {
                    break;
                }
                if left <= LOOK || !hope() {
                    late = true;
                    CancelIoEx(h, &o);
                    break;
                }
            }
            GetOverlappedResult(h, &o, &mut n, 1) != 0
        };
        let error = io::Error::last_os_error();
        CloseHandle(event);
        match (done, late) {
            (true, _) => Ok(n as usize),
            (_, true) => Err(io::ErrorKind::TimedOut.into()),
            _ => Err(error),
        }
    }
}

/// As [`ask`], but a process that has the pipe and does not answer by `until`, as one that is
/// suspended, or once there is no `hope` that it does, gives `TimedOut`.
fn ask_until(
    name: &str,
    request: &[u8],
    until: Instant,
    hope: impl Fn() -> bool,
) -> io::Result<Vec<u8>> {
    let pipe = loop {
        let opened = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(FILE_FLAG_OVERLAPPED)
            .open(path(name));
        match opened {
            // All instances busy for a moment.
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                if Instant::now() >= until || !hope() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            other => break other?,
        }
    };
    let message = [&(request.len() as u32).to_le_bytes()[..], request].concat();
    let mut sent = 0;
    while sent < message.len() {
        let rest = &message[sent..];
        // SAFETY: `rest` outlives the transfer, which `by` waits for.
        sent += by(&pipe, until, &hope, |h, o| unsafe {
            WriteFile(h, rest.as_ptr(), rest.len() as u32, std::ptr::null_mut(), o)
        })?;
    }
    let read = |data: &mut [u8]| {
        let mut at = 0;
        while at < data.len() {
            let (to, room) = (data[at..].as_mut_ptr(), (data.len() - at) as u32);
            // SAFETY: `data` outlives the transfer, which `by` waits for.
            at += by(&pipe, until, &hope, |h, o| unsafe {
                ReadFile(h, to, room, std::ptr::null_mut(), o)
            })?;
        }
        Ok::<(), io::Error>(())
    };
    let mut size = [0; 4];
    read(&mut size)?;
    let size = u32::from_le_bytes(size) as usize;
    if size > LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut data = vec![0; size];
    read(&mut data)?;
    Ok(data)
}

/// The processes that did not answer in time, suspended for one: until they answer again they are not
/// waited for, so whoever reads many things of one waits once.
static SILENT: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());

/// How long one of those is given.
const SOON: Duration = Duration::from_millis(5);

/// Asks process `pid` of the container, which serves `name` once it is rung. None if it ended
/// or cannot serve, at once, or does not answer within `limit`.
pub fn ask_process(pid: u32, name: &str, request: &[u8], limit: Duration) -> Option<Vec<u8>> {
    let silent = SILENT.lock().expect("silent").contains(&pid);
    let wait = if silent { SOON } else { limit };
    let until = Instant::now() + wait;
    let mut served = false;
    let answer = loop {
        if !tree::exist(pid) {
            break None;
        }
        match ask_until(name, request, until, || !tree::falling(pid)) {
            Ok(reply) => break Some(reply),
            Err(e) => crate::trace!("process {pid} does not answer on {name}: {e}"),
        }
        if tree::falling(pid) {
            break None;
        }
        if Instant::now() >= until {
            SILENT.lock().expect("silent").insert(pid);
            return None;
        }
        match tree::ring_for_memory(pid) {
            tree::Peer::Rung => {}
            // Its pipes came between the two looks, or this process cannot open them.
            tree::Peer::Serving if !served => {
                served = true;
                continue;
            }
            tree::Peer::Serving | tree::Peer::Refused => break None,
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    if silent {
        SILENT.lock().expect("silent").remove(&pid);
    }
    answer
}

/// Asks the process that serves `name`; an error means there is none.
pub fn ask(name: &str, request: &[u8]) -> io::Result<Vec<u8>> {
    let path = path(name);
    let mut tries = 0;
    loop {
        match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(mut pipe) => {
                return send(&mut pipe, request).and_then(|()| receive(&mut pipe));
            }
            // All instances busy for a moment.
            Err(e) if e.raw_os_error() == Some(231) && tries < 50 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(e) => return Err(e),
        }
    }
}
