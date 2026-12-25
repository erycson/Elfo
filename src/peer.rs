//! What a descriptor sent to another container (`SCM_RIGHTS`) needs from the process that has it,
//! such as a file of a mounted volume or a stream of sound: the other one's requests about it go
//! there, over a named pipe between the user's processes outside an `AppContainer`. The processes
//! of the containers have theirs among themselves (`vmaccess`, `procpeer`).

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::{ERROR_PIPE_CONNECTED, GetLastError, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_UNLIMITED_INSTANCES,
};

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

/// Answers on the pipe `name` with `answer` from now on; a second time changes nothing.
pub fn serve(name: &str, answer: impl Fn(&[u8]) -> Vec<u8> + Send + Sync + 'static) {
    if !SERVED.lock().expect("pipes").insert(name.to_string()) {
        return;
    }
    let wide: Vec<u16> = path(name).encode_utf16().chain([0]).collect();
    // The first instance is there before the descriptor arrives.
    let Some(mut pipe) = instance(&wide) else {
        return;
    };
    let answer = Arc::new(answer);
    std::thread::spawn(move || {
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
            std::thread::spawn(move || {
                while let Ok(request) = receive(&mut served) {
                    if send(&mut served, &answer(&request)).is_err() {
                        break;
                    }
                }
            });
        }
    });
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
