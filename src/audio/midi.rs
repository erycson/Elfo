//! What the containers given `/dev/snd` share of the sound card, as they would the kernel of one
//! Linux host: the ALSA sequencer and the raw MIDI device, over the MIDI devices of Windows,
//! and who holds each PCM substream. One process of Windows has it all (the hub): the parent of
//! each container passes the requests of its programs on through a named pipe.

pub mod events;
mod ports;
pub mod seq;

use crate::sys::errno::*;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::os::windows::process::CommandExt;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{ERROR_PIPE_CONNECTED, GetLastError, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_UNLIMITED_INSTANCES,
};

/// The requests: an operation, then words and bytes.
pub const OPEN_SEQ: u8 = 1;
pub const OPEN_RAW: u8 = 2;
pub const CLOSE: u8 = 3;
pub const IOCTL: u8 = 4;
pub const WRITE: u8 = 5;
pub const READ: u8 = 6;
pub const POLL: u8 = 7;
pub const RAW_INFO: u8 = 8;
pub const PORTS: u8 = 9;
pub const PROC: u8 = 10;
/// The PCM substreams of the card, which the containers share.
pub const CLAIM: u8 = 11;
pub const UNCLAIM: u8 = 12;

/// The command line of the hub.
pub const HUB: &str = "__midi-hub";

/// The longest request or reply.
const LIMIT: usize = 1 << 20;

fn pipe_name() -> String {
    // The tests have a sequencer of their own, which is not the one of the user's containers.
    let apart = std::env::var_os("ELFO_AUDIO_TEST").map_or(0, |f| {
        f.to_string_lossy()
            .bytes()
            .fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
                (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
            })
    });
    let user = std::env::var("USERNAME").unwrap_or_default();
    format!(
        r"\\.\pipe\elfo-midi-{}-{user}-{apart:x}",
        env!("CARGO_PKG_VERSION")
    )
}

fn send(to: &mut File, data: &[u8]) -> io::Result<()> {
    let mut m = (data.len() as u32).to_le_bytes().to_vec();
    m.extend_from_slice(data);
    to.write_all(&m)
}

fn receive(from: &mut File) -> io::Result<Vec<u8>> {
    let mut length = [0u8; 4];
    from.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if length > LIMIT {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    let mut data = vec![0; length];
    from.read_exact(&mut data)?;
    Ok(data)
}

/// Starts the hub, in a process that outlives this one.
fn spawn() {
    const DETACHED_PROCESS: u32 = 0x8;
    const BREAKAWAY: u32 = 0x0100_0000;
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut command = std::process::Command::new(exe);
    command
        .arg(HUB)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // A job that does not let its processes leave refuses the first.
    if command
        .creation_flags(DETACHED_PROCESS | BREAKAWAY)
        .spawn()
        .is_err()
    {
        let _ = command.creation_flags(DETACHED_PROCESS).spawn();
    }
}

fn connect() -> Option<File> {
    let name = pipe_name();
    let start = Instant::now();
    let mut asked = None::<Instant>;
    while start.elapsed() < Duration::from_secs(5) {
        if let Ok(f) = OpenOptions::new().read(true).write(true).open(&name) {
            return Some(f);
        }
        if asked.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
            spawn();
            asked = Some(Instant::now());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

/// The connection of the parent of a container to the hub.
static HUB_PIPE: Mutex<Option<File>> = Mutex::new(None);

fn failed(error: i64) -> Vec<u8> {
    let mut reply = vec![1u8];
    reply.extend_from_slice(&(-error as i32).to_le_bytes());
    reply
}

/// A request of a program of the container, in its parent. The reply is 1, a result and data.
pub fn request(data: &[u8]) -> Vec<u8> {
    if data.first() == Some(&PORTS) {
        let mut reply = vec![1u8];
        reply.extend_from_slice(&(ports::list().len() as u32).to_le_bytes());
        return reply;
    }
    let mut hub = HUB_PIPE.lock().unwrap_or_else(|e| e.into_inner());
    if hub.is_none() {
        *hub = connect();
    }
    let Some(pipe) = hub.as_mut() else {
        return failed(ENODEV);
    };
    match send(pipe, data).and_then(|()| receive(pipe)) {
        Ok(reply) => reply,
        Err(_) => {
            *hub = None;
            failed(ENODEV)
        }
    }
}

/// One instance of the pipe, waiting for a connection.
fn instance(name: &[u16], first: bool) -> Option<File> {
    let open = PIPE_ACCESS_DUPLEX
        | if first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            0
        };
    // SAFETY: a NUL-terminated name; default security, which lets only the user write.
    let h = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            open,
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

/// The process of the hub: serves until no container is connected for a while.
pub fn hub() {
    let name: Vec<u16> = pipe_name().encode_utf16().chain([0]).collect();
    // There is one already.
    let Some(mut pipe) = instance(&name, true) else {
        return;
    };
    let sequencer = seq::Shared::start();
    let connections = Arc::new(AtomicU32::new(0));
    let open = connections.clone();
    std::thread::spawn(move || {
        let mut idle = 0;
        while idle < 10 {
            std::thread::sleep(Duration::from_millis(500));
            idle = if open.load(Ordering::Acquire) == 0 {
                idle + 1
            } else {
                0
            };
        }
        std::process::exit(0);
    });
    let mut number = 0u32;
    loop {
        // SAFETY: a pipe handle of this function.
        let connected = unsafe {
            ConnectNamedPipe(pipe.as_raw_handle(), std::ptr::null_mut()) != 0
                || GetLastError() == ERROR_PIPE_CONNECTED
        };
        let Some(next) = instance(&name, false) else {
            return;
        };
        let mut served = std::mem::replace(&mut pipe, next);
        if !connected {
            continue;
        }
        number += 1;
        connections.fetch_add(1, Ordering::AcqRel);
        let (sequencer, connections) = (sequencer.clone(), connections.clone());
        std::thread::spawn(move || {
            while let Ok(request) = receive(&mut served) {
                if send(&mut served, &sequencer.request(number, &request)).is_err() {
                    break;
                }
            }
            sequencer.gone(number);
            connections.fetch_sub(1, Ordering::AcqRel);
        });
    }
}
