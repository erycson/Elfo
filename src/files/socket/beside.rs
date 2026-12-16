//! TCP between two sockets of one container runs over AF_UNIX, which on Windows carries more
//! than twice the small messages of its TCP loopback. A listener that the loopback reaches also
//! listens on an AF_UNIX twin, and a `connect` to 127.0.0.1 or ::1 takes it. The guest still
//! sees TCP: its addresses, its options, the events of `poll` and the resets.

use super::{AF_INET, AF_INET6, SOCK_STREAM, Socket, folder, lock, port_of, raw, unix_host};
use crate::ports;
use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
use windows_sys::Win32::Networking::WinSock as ws;

/// The listeners of a guest port that have a twin: IPv4, IPv6 only, and dual-stack.
const V4: u8 = 1;
const V6: u8 = 2;
const DUAL: u8 = 4;

const MAPPED: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 127, 0, 0, 1];
const LOCALHOST6: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];

/// The twin's address. A port being listened on is one in the whole machine, as for TCP.
fn path(real: u16, v6: bool) -> PathBuf {
    let family = if v6 { 6 } else { 4 };
    folder().join(format!("t{real}-{family}"))
}

/// A handle that deletes the twin's file when the last copy of it closes: with the socket, or
/// by the kernel when the processes holding it are killed. Inherited by `fork`, like the socket.
fn delete_with_us(file: &Path) -> Option<File> {
    const DELETE: u32 = 0x0001_0000;
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;
    /// The socket file is a reparse point: this handle is for the file itself.
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let held = OpenOptions::new()
        .access_mode(DELETE)
        .share_mode(7)
        .custom_flags(DELETE_ON_CLOSE | OPEN_REPARSE_POINT)
        .open(file)
        .ok()?;
    // SAFETY: a handle just opened.
    let inherited = unsafe {
        SetHandleInformation(
            held.as_raw_handle(),
            HANDLE_FLAG_INHERIT,
            HANDLE_FLAG_INHERIT,
        )
    };
    (inherited != 0).then_some(held)
}

/// The address the guest sees on a socket of `domain`, for 127.0.0.1 or ::1.
fn loopback(domain: u16, v6: bool, port: u16) -> Vec<u8> {
    let mut a = vec![0u8; if domain == AF_INET6 { 28 } else { 16 }];
    a[..2].copy_from_slice(&domain.to_le_bytes());
    a[2..4].copy_from_slice(&port.to_be_bytes());
    if domain == AF_INET6 {
        a[8..24].copy_from_slice(if v6 { &LOCALHOST6 } else { &MAPPED });
    } else {
        a[4..8].copy_from_slice(&[127, 0, 0, 1]);
    }
    a
}

impl Socket {
    fn is_tcp(&self) -> bool {
        self.kind == SOCK_STREAM && matches!(self.domain, AF_INET | AF_INET6)
    }

    /// `listen`: opens the twin. Without it the listener is only slower, so nothing is reported.
    pub(super) fn listen_beside(&self, queue: i32) {
        if !self.is_tcp() || self.twin.load(Ordering::Acquire) != 0 {
            return;
        }
        let Ok(h) = self.name_host() else { return };
        let real = port_of(&h);
        let v6 = self.domain == AF_INET6;
        let kind = if !v6 {
            match h.get(4..8) {
                Some([0, 0, 0, 0] | [127, 0, 0, 1]) => V4,
                _ => return,
            }
        } else {
            match h.get(8..24) {
                Some(a) if a == LOCALHOST6 => V6,
                Some(a) if a == [0; 16] => {
                    let mut only = [0u8; 4];
                    let mut n = 4;
                    // SAFETY: output int.
                    let r = unsafe {
                        ws::getsockopt(
                            self.s(),
                            ws::IPPROTO_IPV6,
                            ws::IPV6_V6ONLY,
                            only.as_mut_ptr(),
                            &mut n,
                        )
                    };
                    if r == 0 && only == [0; 4] { DUAL } else { V6 }
                }
                _ => return,
            }
        };
        let file = path(real, v6);
        let Ok(address) = unix_host(&file) else {
            return;
        };
        let Ok(s) = raw(i32::from(ws::AF_UNIX), ws::SOCK_STREAM) else {
            return;
        };
        let _ = std::fs::remove_file(&file);
        // SAFETY: a sockaddr of the given size, on a socket just made.
        let ok = unsafe {
            ws::bind(s, address.as_ptr().cast(), address.len() as i32) == 0
                && ws::listen(s, queue) == 0
        };
        if let Some(held) = ok.then(|| delete_with_us(&file)).flatten() {
            *lock(&self.twin_file) = Some(held);
            self.twin.store(s, Ordering::Release);
            ports::beside(ports::from_real(real, false)).fetch_or(kind, Ordering::SeqCst);
        } else {
            // SAFETY: ours.
            unsafe { ws::closesocket(s) };
            let _ = std::fs::remove_file(&file);
        }
    }

    pub(super) fn close_twin(&self) {
        let s = self.twin.swap(0, Ordering::AcqRel);
        if s != 0 {
            // SAFETY: the handle belonged to this structure alone.
            unsafe { ws::closesocket(s as ws::SOCKET) };
            *lock(&self.twin_file) = None;
        }
    }

    /// Connects through the twin of the listener at `end` (the guest's address), if it has one.
    /// False leaves the socket as it was, for TCP to try.
    pub(super) fn connect_beside(&self, end: &[u8]) -> bool {
        if !self.is_tcp()
            || self.bound.load(Ordering::Relaxed)
            || self.listening.load(Ordering::Relaxed)
            || self.connection.outcome().state.load(Ordering::SeqCst) != 0
        {
            return false;
        }
        let v6 = match (self.domain, end.get(4..8), end.get(8..24)) {
            (AF_INET, Some([127, 0, 0, 1]), _) => false,
            (AF_INET6, _, Some(a)) if a == LOCALHOST6 => true,
            (AF_INET6, _, Some(a)) if a == MAPPED => false,
            _ => return false,
        };
        let guest = u16::from_be_bytes([end[2], end[3]]);
        let kinds = ports::beside(guest).load(Ordering::SeqCst);
        let twin_v6 = match v6 {
            false if kinds & V4 != 0 => false,
            false if kinds & DUAL != 0 => true,
            true if kinds & (V6 | DUAL) != 0 => true,
            _ => return false,
        };
        if self.name_pair_host().is_ok() {
            return false;
        }
        let real = ports::for_connection(guest, false);
        let Ok(address) = unix_host(&path(real, twin_v6)) else {
            return false;
        };
        let Ok(s) = raw(i32::from(ws::AF_UNIX), ws::SOCK_STREAM) else {
            return false;
        };
        let mut random = [0u8; 2];
        crate::sys::random(&mut random);
        // Linux's ephemeral range.
        let port = 32768 + u16::from_le_bytes(random) % 28232;
        let [high, low] = port.to_be_bytes();
        let hello = [b'T', u8::from(v6), high, low];
        let connected = crate::threads::run_blocking(|| {
            let mut nb = 0u32;
            // SAFETY: FIONBIO argument; a sockaddr and a buffer of the given sizes.
            unsafe {
                ws::ioctlsocket(s, ws::FIONBIO, &mut nb);
                let connected = ws::connect(s, address.as_ptr().cast(), address.len() as i32) == 0
                    && ws::send(s, hello.as_ptr(), 4, 0) == 4;
                nb = 1;
                ws::ioctlsocket(s, ws::FIONBIO, &mut nb);
                connected
            }
        });
        if !connected {
            // SAFETY: ours.
            unsafe { ws::closesocket(s) };
            return false;
        }
        *lock(&self.local) = loopback(self.domain, v6, port);
        *lock(&self.pair) = loopback(self.domain, v6, guest);
        self.over_unix.store(true, Ordering::Relaxed);
        let old = self.connection.socket.swap(s, Ordering::SeqCst);
        // SAFETY: the old socket belonged to this structure alone.
        unsafe { ws::closesocket(old as ws::SOCKET) };
        true
    }

    /// The connection `new`, accepted from the twin: its addresses and the listener's options.
    /// Returns the address of the caller.
    pub(super) fn accepted_beside(&self, new: &Socket) -> Result<Vec<u8>, i64> {
        let [_, v6, high, low] = new.introduction::<4>().unwrap_or_default();
        let listen = self.name()?;
        let port = u16::from_be_bytes([listen[2], listen[3]]);
        let from = loopback(self.domain, v6 != 0, u16::from_be_bytes([high, low]));
        *lock(&new.local) = loopback(self.domain, v6 != 0, port);
        *lock(&new.pair) = from.clone();
        new.over_unix.store(true, Ordering::Relaxed);
        *lock(&new.connection.options) = lock(&self.connection.options).clone();
        Ok(from)
    }

    /// `setsockopt` on the host; over AF_UNIX, what Windows refuses there is only kept.
    pub(super) fn host_option(&self, level: i32, name: i32, value: &[u8]) -> Result<(), i64> {
        match self.connection.set_option(level, name, value) {
            0 => Ok(()),
            _ if self.over_unix.load(Ordering::Relaxed) => {
                let mut options = lock(&self.connection.options);
                options.retain(|o| (o.0, o.1) != (level, name));
                options.push((level, name, value.to_vec()));
                Ok(())
            }
            e => Err(e),
        }
    }

    /// `getsockopt` over AF_UNIX: what was set, or Linux's answer for an untouched TCP socket.
    pub(super) fn option_beside(&self, level: i32, name: i32) -> Vec<u8> {
        let set = lock(&self.connection.options)
            .iter()
            .find(|o| (o.0, o.1) == (level, name))
            .map(|o| o.2.clone());
        let mut v = set.unwrap_or_else(|| {
            let buffer = level == ws::SOL_SOCKET && matches!(name, ws::SO_SNDBUF | ws::SO_RCVBUF);
            if buffer { 65536u32 } else { 0 }.to_le_bytes().to_vec()
        });
        v.resize(v.len().max(4), 0);
        v
    }
}
