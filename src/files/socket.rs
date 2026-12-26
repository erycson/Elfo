//! Linux sockets over Winsock. The host handle always stays non-blocking; the waiting, the
//! deadline and the interruption by signal are done here, as Linux does.
//!
//! AF_UNIX: stream uses Windows AF_UNIX; the datagram, which Windows lacks, goes over UDP
//! on loopback; SEQPACKET is a stream with the size in front of each message. The guest's
//! name is a socket node at its root; the host address comes from that node's identity.

mod accepting;
mod beside;
pub mod binds;
pub mod closing;
pub mod icmp;
mod multihoming;
pub mod sctp;
pub mod table;

use super::netlink::{self, AF_NETLINK};
use super::ops;
use super::scm_rights;
use super::wait::{POLLERR, POLLHUP, POLLIN, POLLOUT};
use crate::afd;
use crate::ports::Route;
use crate::signals;
use crate::sys::errno::*;
use crate::tree;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering},
};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::Wdk::Foundation::NtClose;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Networking::WinSock as ws;
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE,
};

pub const AF_UNIX: u16 = 1;
pub const AF_INET: u16 = 2;
pub const AF_INET6: u16 = 10;
pub const SOCK_STREAM: u32 = 1;
pub const SOCK_DGRAM: u32 = 2;
pub const SOCK_SEQPACKET: u32 = 5;
const SOCK_RAW: u32 = 3;

pub const MSG_PEEK: u32 = 0x2;
pub const MSG_TRUNC: u32 = 0x20;
pub const MSG_DONTWAIT: u32 = 0x40;
pub const MSG_WAITALL: u32 = 0x100;

const S_IFSOCK: u32 = 0o140000;
const POLLRDHUP: u32 = 0x2000;
const AT_FDCWD: u64 = -100i64 as u64;
/// Largest datagram UDP carries.
const MAX_DATAGRAM: usize = 65536;

/// Address in Linux format: full sockaddr, with the family.
pub type Address = Vec<u8>;

/// State of a non-blocking `connect`.
#[derive(Default)]
struct Connection {
    own: Outcome,
    /// Used instead of `own` once a `connect` runs in the background: a forked child shares it,
    /// and so sees the end of a connect whose thread only the parent has.
    shared: OnceLock<&'static Outcome>,
    /// The host socket. `connect` may replace it with a fresh one (see `host_connect`).
    socket: AtomicUsize,
    /// The socket connects within the container networks: 1 plus the flags of the record that
    /// tells the server which container this is (see `ports::source`); 0 otherwise.
    source: AtomicU32,
    /// Host options set so far, to set again on a replacement.
    options: Mutex<Vec<(i32, i32, Vec<u8>)>>,
    /// Threads inside a blocking host `connect` of this socket. A forked child copies the count
    /// and not the threads.
    connecting: AtomicUsize,
}

/// Where a `connect` is: its state (0 none, 1 running, 2 ended) and the error to deliver.
#[derive(Default)]
struct Outcome {
    state: AtomicU8,
    error: AtomicI64,
}

/// More than the connects that can be pending at once; the slots are reused in turn.
const OUTCOMES: usize = 4000;

/// Outcomes in a section of memory that a forked child inherits.
struct Outcomes {
    next: AtomicUsize,
    slots: [Outcome; OUTCOMES],
}

fn shared_outcome() -> Option<&'static Outcome> {
    static POOL: OnceLock<Option<&'static Outcomes>> = OnceLock::new();
    let pool = POOL.get_or_init(|| {
        // SAFETY: an unnamed section of the page file, mapped once and never unmapped; its
        // zeroes are a valid `Outcomes`.
        unsafe {
            let size = size_of::<Outcomes>();
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                size as u32,
                std::ptr::null(),
            );
            if section.is_null() {
                return None;
            }
            let view = MapViewOfFile(section, FILE_MAP_ALL_ACCESS, 0, 0, size);
            CloseHandle(section);
            view.Value.cast::<Outcomes>().as_ref()
        }
    });
    pool.map(|p| &p.slots[p.next.fetch_add(1, Ordering::SeqCst) % OUTCOMES])
}

impl Connection {
    fn outcome(&self) -> &Outcome {
        self.shared.get().copied().unwrap_or(&self.own)
    }

    /// Before a background `connect`: from here on the outcome is in the shared section.
    fn share_outcome(&self) {
        if self.shared.get().is_none()
            && let Some(slot) = shared_outcome()
        {
            slot.error
                .store(self.own.error.load(Ordering::SeqCst), Ordering::SeqCst);
            slot.state
                .store(self.own.state.load(Ordering::SeqCst), Ordering::SeqCst);
            let _ = self.shared.set(slot);
        }
    }

    fn socket(&self) -> ws::SOCKET {
        self.socket.load(Ordering::SeqCst) as ws::SOCKET
    }

    fn set_option(&self, level: i32, name: i32, value: &[u8]) -> i64 {
        let mut options = lock(&self.options);
        let r = option_host(self.socket(), level, name, value);
        if r == 0 {
            options.retain(|o| (o.0, o.1) != (level, name));
            options.push((level, name, value.to_vec()));
        }
        r
    }

    /// Puts a fresh TCP socket with the same options in place, bound to a local port we choose.
    fn replace(&self, family: i32) -> bool {
        // The fork waits: the child would inherit the lock taken.
        let _p = crate::threads::port_host();
        let options = lock(&self.options);
        let Ok(new) = raw(family, ws::SOCK_STREAM) else {
            return false;
        };
        for (level, name, value) in options.iter() {
            option_host(new, *level, *name, value);
        }
        if !bind_elsewhere(new, family) {
            // SAFETY: just made here.
            unsafe { ws::closesocket(new) };
            return false;
        }
        let old = self.socket.swap(new, Ordering::SeqCst);
        // SAFETY: the old socket belonged to this structure alone.
        unsafe { ws::closesocket(old as ws::SOCKET) };
        true
    }

    /// Takes a socket connected elsewhere in place of its own.
    fn adopt(&self, new: ws::SOCKET) {
        let _p = crate::threads::port_host();
        for (level, name, value) in lock(&self.options).iter() {
            option_host(new, *level, *name, value);
        }
        let mut nb = 1u32;
        // SAFETY: FIONBIO argument.
        unsafe { ws::ioctlsocket(new, ws::FIONBIO, &mut nb) };
        let old = self.socket.swap(new, Ordering::SeqCst);
        // SAFETY: the old socket belonged to this structure alone.
        unsafe { ws::closesocket(old as ws::SOCKET) };
    }
}

/// Binds to a random port below Windows' own range (49152 up), so that it works even when
/// Windows has none left to give.
fn bind_elsewhere(s: ws::SOCKET, family: i32) -> bool {
    const FIRST: u16 = 10000;
    const COUNT: u16 = 49152 - FIRST;
    // `sockaddr_in` (16 bytes) or `sockaddr_in6` (28): the family, the port, zeros (any address).
    let mut address = [0u8; 28];
    address[..2].copy_from_slice(&(family as u16).to_le_bytes());
    let size = if family == i32::from(ws::AF_INET6) {
        28
    } else {
        16
    };
    (0..16).any(|_| {
        let mut random = [0u8; 2];
        crate::sys::random(&mut random);
        let port = FIRST + u16::from_le_bytes(random) % COUNT;
        address[2..4].copy_from_slice(&port.to_be_bytes());
        // SAFETY: an address of the given size.
        unsafe { ws::bind(s, address.as_ptr().cast(), size) == 0 }
    })
}

/// The host `sockaddr` is this machine's loopback.
fn on_loopback(h: &[u8]) -> bool {
    const MAPPED: [u8; 13] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 127];
    let family = h
        .get(..2)
        .map(|f| i32::from(u16::from_le_bytes([f[0], f[1]])));
    if family == Some(i32::from(ws::AF_INET)) {
        h.get(4) == Some(&127)
    } else if family == Some(i32::from(ws::AF_INET6)) {
        h.get(8..24)
            .is_some_and(|a| a.starts_with(&MAPPED) || (a[..15] == [0; 15] && a[15] == 1))
    } else {
        false
    }
}

/// How many times Windows sends the SYN again. It does so even after a refusal, which makes one
/// take 2 s; on the loopback nothing gets lost, and Linux answers at once.
fn resend_syn(s: ws::SOCKET, yes: bool) {
    const SIO_TCP_INITIAL_RTO: u32 = 0x9800_0011;
    // `TCP_INITIAL_RTO_PARAMETERS`: round trip unspecified, then the retransmissions
    // (0 is the system's default, 0xFE none).
    let value: [u8; 4] = [0xff, 0xff, if yes { 0 } else { 0xfe }, 0];
    let mut size = 0;
    // SAFETY: input of the given size, no output, no overlapped structure.
    unsafe {
        ws::WSAIoctl(
            s,
            SIO_TCP_INITIAL_RTO,
            value.as_ptr().cast(),
            value.len() as u32,
            std::ptr::null_mut(),
            0,
            &mut size,
            std::ptr::null_mut(),
            None,
        )
    };
}

/// Some socket holds the port of the host `sockaddr`, so a refusal from it may be only a full
/// queue.
fn taken(family: i32, h: &[u8]) -> bool {
    let Ok(s) = raw(family, ws::SOCK_STREAM) else {
        return true;
    };
    // SAFETY: a sockaddr of the given size; the socket is made and closed here.
    unsafe {
        let taken = ws::bind(s, h.as_ptr().cast(), h.len() as i32) != 0;
        ws::closesocket(s);
        taken
    }
}

/// A blocking host `connect`; returns 0 or the Winsock error.
///
/// Windows hands out local ports in order without skipping one whose earlier connection to the
/// same destination is still in TIME_WAIT, and the socket that got such a port stays unusable;
/// it also runs out of them after about 16 thousand connections. Linux does neither on the
/// loopback. With `family` (a TCP socket the guest did not bind to a port) the socket is replaced.
fn host_connect(connection: &Connection, family: Option<i32>, h: &[u8]) -> i32 {
    let mut tries = 0;
    // TCP to the loopback first goes without resending; a refusal from a port in use then asks
    // once more the usual way.
    let mut quick = on_loopback(h);
    loop {
        let s = connection.socket();
        if on_loopback(h) {
            resend_syn(s, !quick);
            // Before the SYN: the server may accept the connection at once.
            let flags = connection.source.load(Ordering::SeqCst);
            if flags != 0
                && let Some(port) = local_port(s)
            {
                crate::ports::source(port, false, flags as u16 - 1);
            }
        }
        let mut nb = 0u32;
        // SAFETY: FIONBIO argument; the descriptor lives as long as the guest has it.
        unsafe { ws::ioctlsocket(s, ws::FIONBIO, &mut nb) };
        let e = crate::afd::apart(|| {
            // SAFETY: sockaddr of the given size.
            match unsafe { ws::connect(s, h.as_ptr().cast(), h.len() as i32) } {
                0 => 0,
                // SAFETY: no preconditions.
                _ => unsafe { ws::WSAGetLastError() },
            }
        });
        let e = match e {
            // With nobody listening, the port Windows picks can be the destination's own, and
            // the socket then connects to itself: as unusable as a port in use.
            0 if family.is_some() && to_itself(s) => ws::WSAEADDRINUSE,
            e => e,
        };
        nb = 1;
        // SAFETY: same as above.
        unsafe { ws::ioctlsocket(s, ws::FIONBIO, &mut nb) };
        tries += 1;
        match family {
            Some(f) if no_port(e) && tries < 64 && connection.replace(f) => {}
            _ if quick
                && e == ws::WSAECONNREFUSED
                && !crate::ports::is_dead(port_of(h))
                && taken(i32::from(u16::from_le_bytes([h[0], h[1]])), h) =>
            {
                quick = false;
            }
            _ => return e,
        }
    }
}

fn local_port(s: ws::SOCKET) -> Option<u16> {
    let mut h = [0u8; 28];
    let mut n = 28;
    // SAFETY: a buffer of the size given.
    (unsafe { ws::getsockname(s, h.as_mut_ptr().cast(), &mut n) } == 0).then(|| port_of(&h))
}

/// A host port that refuses connections (or datagrams) for as long as this process lives: a
/// socket holds it and never listens.
pub fn hold_port(udp: bool) -> u16 {
    let kind = if udp { ws::SOCK_DGRAM } else { ws::SOCK_STREAM };
    let Ok(s) = raw(i32::from(ws::AF_INET), kind) else {
        return 1;
    };
    // Datagrams go to 127.0.0.1: holding the number elsewhere keeps it out of use.
    let mut h = loopback(0);
    if udp {
        h[7] = 2;
    } else {
        option_host(
            s,
            ws::SOL_SOCKET,
            ws::SO_EXCLUSIVEADDRUSE,
            &1u32.to_le_bytes(),
        );
    }
    // SAFETY: a sockaddr of the given size; the socket stays open on purpose.
    if unsafe { ws::bind(s, h.as_ptr().cast(), h.len() as i32) } != 0 {
        return 1;
    }
    local_port(s).unwrap_or(1)
}

/// An address in Linux format, of the family of `domain`.
fn guest_address(domain: u16, ip: IpAddr, port: u16) -> Address {
    let mut h = vec![0u8; if domain == AF_INET6 { 28 } else { 16 }];
    h[..2].copy_from_slice(&domain.to_le_bytes());
    h[2..4].copy_from_slice(&port.to_be_bytes());
    crate::ports::set_address(&mut h, ip);
    h
}

/// Both ends of a connected socket have the same address and port.
fn to_itself(s: ws::SOCKET) -> bool {
    let (mut here, mut there) = ([0u8; 28], [0u8; 28]);
    let (mut n, mut m) = (28, 28);
    // SAFETY: buffers of the sizes given.
    let asked = unsafe {
        ws::getsockname(s, here.as_mut_ptr().cast(), &mut n) == 0
            && ws::getpeername(s, there.as_mut_ptr().cast(), &mut m) == 0
    };
    asked && here == there
}

/// Windows had no usable local port for the `connect`.
fn no_port(wsa: i32) -> bool {
    matches!(wsa, ws::WSAEADDRINUSE | ws::WSAENOBUFS)
}

/// What a `connect` error is on Linux: with no local port to use, "address not available".
fn connect_error(wsa: i32) -> i64 {
    match wsa {
        0 => 0,
        e if no_port(e) => -EADDRNOTAVAIL,
        e => translate(e),
    }
}

/// A datagram socket's way to one program of the machine.
struct Machine {
    /// The destination whose sends go through it, as the host sees it, and the guest's name.
    to: Vec<u8>,
    name: Address,
    /// None outside an AppContainer, where the socket's own reaches it.
    socket: Option<ws::SOCKET>,
}

/// How many destinations keep a socket: the oldest gives way.
const MACHINES: usize = 256;

pub struct Socket {
    pub domain: u16,
    pub kind: u32,
    pub protocol: u32,
    pub without_wait: AtomicBool,
    /// The guest called `bind` with a port: the local end is its choice.
    bound: AtomicBool,
    /// Non-blocking `connect`: 0 none, 1 in progress (on a thread), 2 finished with
    /// `error` (0 or negative errno, delivered once through SO_ERROR).
    connection: Arc<Connection>,
    /// SO_RCVTIMEO and SO_SNDTIMEO in microseconds (0 = no deadline).
    deadline_rx: AtomicU64,
    deadline_tx: AtomicU64,
    listening: AtomicBool,
    /// `shutdown(SHUT_RD)`: Linux then reports the end of the stream, Windows says nothing.
    shut_read: AtomicBool,
    /// AppContainer: Windows refuses loopback into the box, so a published port has a second
    /// socket that the parent creates outside (0 = none).
    outer: AtomicUsize,
    /// A TCP listener's AF_UNIX twin, for the container's own connections (0 = none).
    twin: AtomicUsize,
    /// Keeps the twin's file while this handle, or a copy of it in a forked process, is open.
    twin_file: Mutex<Option<std::fs::File>>,
    /// A TCP connection that runs over AF_UNIX (see `beside`); `local` and `pair` then hold the
    /// whole addresses the guest sees.
    over_unix: AtomicBool,
    shut_write: AtomicBool,
    /// The address that socket will take when the guest listens.
    outer_at: Mutex<Option<Vec<u8>>>,
    /// Datagrams: who wrote to the outer socket, to answer through it.
    outer_peers: Mutex<HashSet<Vec<u8>>>,
    /// A datagram socket `connect`ed to one of them: it sends and receives outside.
    outer_connected: AtomicBool,
    /// A datagram socket's sockets to programs of the machine (see `socket_to_machine`), one
    /// for each destination; the one it is `connect`ed to, 0 without one.
    machines: Mutex<Vec<Machine>>,
    machine_connected: AtomicUsize,
    /// AF_UNIX: guest name (sun_path) of this side and of the other.
    local: Mutex<Vec<u8>>,
    pair: Mutex<Vec<u8>>,
    /// Options Windows lacks; kept for getsockopt.
    stored: Mutex<BTreeMap<(u32, u32), Vec<u8>>>,
    /// SEQPACKET: message already taken from the host by a MSG_PEEK.
    retained: Mutex<Option<(Vec<u8>, Option<scm_rights::Sender>)>>,
    sctp: sctp::State,
    icmp: icmp::State,
    pub ino: u64,
    /// Of `listen`, for the tables.
    backlog: AtomicU32,
    /// `shutdown(SHUT_WR)` before the peer closed: it ends in TIME_WAIT.
    closed_first: AtomicBool,
    /// The handle that keeps its entry in the tables of the namespace (see `table`), 0 without
    /// one, and the interface its connection goes through (0 = not connected).
    held: AtomicUsize,
    interface: AtomicU32,
    /// Others may take the host port too (`binds::Bind::host_shareable`).
    shareable: AtomicBool,
    /// Abstract name: file opened without sharing while the socket exists.
    ownership: Mutex<Option<std::fs::File>>,
    /// AF_UNIX: what ties this end to the other for `SCM_RIGHTS` (0 = nothing).
    channel: AtomicU64,
    side: AtomicU32,
    /// It queried the embedded DNS server: replies from it or from the servers it forwards to
    /// show its address.
    asked_dns: AtomicBool,
    /// AF_NETLINK: the socket's pid and the replies waiting to be read.
    pid_nl: AtomicU32,
    queue_nl: Mutex<VecDeque<Vec<u8>>>,
}

impl Drop for Socket {
    fn drop(&mut self) {
        self.sctp_closing();
        self.unlist();
        if let Some((c, side)) = self.channel() {
            scm_rights::release(c, side);
        }
        // In a forked child, a `connect` of the parent's thread is still counted by Winsock here,
        // and `closesocket` would wait for a thread that does not exist. Closing the handle is all
        // the kernel needs.
        if crate::process::cloned() && self.connection.connecting.load(Ordering::SeqCst) != 0 {
            // SAFETY: this process's handle of the socket, not used again.
            unsafe { NtClose(self.s() as HANDLE) };
        } else {
            // TCP over AF_UNIX is reset by what is left unread, as on Linux.
            if self.kind != SOCK_DGRAM && self.domain == AF_UNIX {
                closing::drain(self.s());
            }
            // SAFETY: the sockets belong to this structure alone.
            unsafe { ws::closesocket(self.s()) };
        }
        for other in self.others() {
            // SAFETY: as above.
            unsafe { ws::closesocket(other) };
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().expect("socket mutex poisoned")
}

static ONCE: OnceLock<()> = OnceLock::new();

fn start() {
    ONCE.get_or_init(|| {
        // SAFETY: output struct.
        let mut d: ws::WSADATA = unsafe { std::mem::zeroed() };
        // SAFETY: version 2.2.
        unsafe { ws::WSAStartup(0x202, &mut d) };
    });
}

/// Last Winsock error, as a negative Linux errno.
fn error() -> i64 {
    // SAFETY: no preconditions.
    translate(unsafe { ws::WSAGetLastError() })
}

pub fn translate(wsa: i32) -> i64 {
    -match wsa {
        0 => 0,
        10004 => EINTR,
        10009 => EBADF,
        10013 => EACCES,
        10014 => EFAULT,
        10022 => EINVAL,
        10024 => EMFILE,
        10035 => EAGAIN,
        10036 => EINPROGRESS,
        10037 => EALREADY,
        10038..=10045 => i64::from(wsa - 10038) + ENOTSOCK,
        10047..=10057 => i64::from(wsa - 10047) + EAFNOSUPPORT,
        10058 => EPIPE,
        10060 => ETIMEDOUT,
        10061 => ECONNREFUSED,
        10065 => EHOSTUNREACH,
        _ => EIO,
    }
}

fn family_host(domain: u16, kind: u32) -> i32 {
    match domain {
        AF_UNIX if kind == SOCK_DGRAM => i32::from(ws::AF_INET),
        AF_UNIX => i32::from(ws::AF_UNIX),
        AF_INET6 => i32::from(ws::AF_INET6),
        _ => i32::from(ws::AF_INET),
    }
}

fn raw(family: i32, kind: i32) -> Result<ws::SOCKET, i64> {
    start();
    // SAFETY: Winsock constants.
    let s = unsafe { ws::socket(family, kind, 0) };
    if s == ws::INVALID_SOCKET {
        return Err(error());
    }
    let mut yes = 1u32;
    // SAFETY: open socket; 4-byte argument.
    unsafe { ws::ioctlsocket(s, ws::FIONBIO, &mut yes) };
    Ok(s)
}

/// The published socket of a container in an AppContainer, made by the parent outside it:
/// bound to `at` (a host `sockaddr`) and, for TCP, listening.
pub fn socket_outside(
    at: &[u8],
    udp: bool,
    v6only: bool,
    shared: bool,
) -> std::io::Result<ws::SOCKET> {
    start();
    let last = || {
        // SAFETY: no preconditions.
        std::io::Error::from_raw_os_error(unsafe { ws::WSAGetLastError() })
    };
    let family = u16::from_le_bytes([at[0], at[1]]);
    let kind = if udp { ws::SOCK_DGRAM } else { ws::SOCK_STREAM };
    // SAFETY: plain socket creation.
    let s = unsafe { ws::socket(i32::from(family), kind, 0) };
    if s == ws::INVALID_SOCKET {
        return Err(last());
    }
    if family == 23 {
        option_host(
            s,
            ws::IPPROTO_IPV6,
            ws::IPV6_V6ONLY,
            &u32::from(v6only).to_le_bytes(),
        );
    }
    // Another socket of the container already has the port, which Linux lets this one take too.
    if shared {
        option_host(s, ws::SOL_SOCKET, ws::SO_REUSEADDR, &1u32.to_le_bytes());
    }
    // SAFETY: `at` is a sockaddr of the given size; `s` is open.
    let ok = unsafe {
        ws::bind(s, at.as_ptr().cast(), at.len() as i32) == 0
            && (udp || ws::listen(s, ws::SOMAXCONN as i32) == 0)
    };
    if !ok {
        let e = last();
        // SAFETY: ours.
        unsafe { ws::closesocket(s) };
        return Err(e);
    }
    Ok(s)
}

/// A socket connected to a program of this machine, made by the parent for a container in an
/// AppContainer. `to` is the guest's destination as a host `sockaddr`: an address of the machine
/// stays; a gateway, which Windows does not have, becomes the machine's own address, so that as
/// on Linux what listens only on the loopback is not reached through it. The loopback itself is
/// only the host network's.
pub fn socket_to_machine(to: &[u8], udp: bool, host_network: bool) -> std::io::Result<ws::SOCKET> {
    start();
    let last = || {
        // SAFETY: no preconditions.
        std::io::Error::from_raw_os_error(unsafe { ws::WSAGetLastError() })
    };
    let denied = || std::io::Error::from_raw_os_error(ws::WSAENETUNREACH);
    let mut at = to.to_vec();
    let (ip, _) = crate::ports::address_of(&at).ok_or_else(denied)?;
    if ip.is_loopback() || ip.is_unspecified() {
        if !host_network {
            return Err(denied());
        }
    } else if !crate::ports::of_machine(ip) {
        // Where packets to the internet leave from; nothing is sent.
        let (any, far): (IpAddr, IpAddr) = if ip.is_ipv4() {
            (
                Ipv4Addr::UNSPECIFIED.into(),
                Ipv4Addr::new(192, 0, 2, 1).into(),
            )
        } else {
            (
                Ipv6Addr::UNSPECIFIED.into(),
                Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1).into(),
            )
        };
        let own = std::net::UdpSocket::bind((any, 0))
            .and_then(|s| s.connect((far, 9)).and_then(|()| s.local_addr()))
            .map(|a| a.ip())
            .unwrap_or(if ip.is_ipv4() {
                Ipv4Addr::LOCALHOST.into()
            } else {
                Ipv6Addr::LOCALHOST.into()
            });
        if !crate::ports::set_address(&mut at, own) {
            return Err(denied());
        }
    }
    let family = i32::from(u16::from_le_bytes([at[0], at[1]]));
    let kind = if udp { ws::SOCK_DGRAM } else { ws::SOCK_STREAM };
    // SAFETY: plain socket creation.
    let s = unsafe { ws::socket(family, kind, 0) };
    if s == ws::INVALID_SOCKET {
        return Err(last());
    }
    if family == i32::from(ws::AF_INET6) {
        option_host(s, ws::IPPROTO_IPV6, ws::IPV6_V6ONLY, &0u32.to_le_bytes());
    }
    if !udp {
        // A refusal is certain on this machine.
        resend_syn(s, false);
    }
    // SAFETY: `at` is a sockaddr of the given size; `s` is open.
    if unsafe { ws::connect(s, at.as_ptr().cast(), at.len() as i32) } != 0 {
        let e = last();
        // SAFETY: ours.
        unsafe { ws::closesocket(s) };
        return Err(e);
    }
    Ok(s)
}

fn option_host(s: ws::SOCKET, level: i32, name: i32, value: &[u8]) -> i64 {
    // SAFETY: buffer of the given size.
    let r = unsafe { ws::setsockopt(s, level, name, value.as_ptr(), value.len() as i32) };
    if r == 0 { 0 } else { error() }
}

/// Windows delivers the ICMP of a datagram as an error on the next read; Linux only does this
/// on a connected UDP socket.
fn report_icmp(s: ws::SOCKET, yes: bool) {
    let value = u32::from(yes);
    let mut n = 0;
    // SAFETY: SIO_UDP_CONNRESET takes a BOOL.
    unsafe {
        ws::WSAIoctl(
            s,
            ws::SIO_UDP_CONNRESET,
            (&raw const value).cast(),
            4,
            std::ptr::null_mut(),
            0,
            &mut n,
            std::ptr::null_mut(),
            None,
        );
    }
}

fn family(end: &[u8]) -> u16 {
    end.get(..2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
}

/// Linux address (AF_INET/AF_INET6) in Windows format.
fn to_host(end: &[u8], domain: u16) -> Result<Vec<u8>, i64> {
    let min = if domain == AF_INET6 { 24 } else { 16 };
    if end.len() < min {
        return Err(-EINVAL);
    }
    if family(end) != domain {
        return Err(-EAFNOSUPPORT);
    }
    let mut h = vec![0u8; if domain == AF_INET6 { 28 } else { 16 }];
    let n = h.len().min(end.len());
    h[..n].copy_from_slice(&end[..n]);
    if domain == AF_INET6 {
        h[..2].copy_from_slice(&ws::AF_INET6.to_le_bytes());
    }
    Ok(h)
}

fn from_host(mut h: Vec<u8>, udp: bool) -> Address {
    if family(&h) == ws::AF_INET6 {
        h[..2].copy_from_slice(&AF_INET6.to_le_bytes());
    }
    if h.len() >= 4 && matches!(family(&h), 2 | 10) {
        let p = u16::from_be_bytes([h[2], h[3]]);
        if p != 0 {
            h[2..4].copy_from_slice(&crate::ports::from_real(p, udp).to_be_bytes());
        }
    }
    h
}

fn loopback(port: u16) -> Vec<u8> {
    let mut h = vec![0u8; 16];
    h[..2].copy_from_slice(&ws::AF_INET.to_le_bytes());
    h[2..4].copy_from_slice(&port.to_be_bytes());
    h[4..8].copy_from_slice(&[127, 0, 0, 1]);
    h
}

fn unix_host(path: &std::path::Path) -> Result<Vec<u8>, i64> {
    let text = path.to_str().ok_or(-EINVAL)?.as_bytes();
    if text.len() >= 108 {
        return Err(-ENAMETOOLONG);
    }
    let mut h = vec![0u8; 110];
    h[..2].copy_from_slice(&ws::AF_UNIX.to_le_bytes());
    h[2..2 + text.len()].copy_from_slice(text);
    Ok(h)
}

/// The guest nodes answered by a server outside the container (the Docker API, a forwarded SSH
/// agent) and the host socket of each.
static SERVED: Mutex<Vec<(u64, PathBuf)>> = Mutex::new(Vec::new());

/// Whether `h` is the address of one of those servers.
fn served_at(h: &[u8]) -> bool {
    lock(&SERVED)
        .iter()
        .any(|(_, host)| unix_host(host).ok().as_deref() == Some(h))
}

/// Creates the node `guest` whose connections go to the server listening at `host`.
pub fn hand(guest: &str, host: PathBuf) -> Result<(), i64> {
    if let Some((folder, _)) = guest.rsplit_once('/') {
        let mut at = String::new();
        for part in folder.split('/').filter(|p| !p.is_empty()) {
            at = format!("{at}/{part}");
            // It may exist, or be a link to a folder (`/var/run`).
            let _ = ops::mkdir(AT_FDCWD, &at, 0o755);
        }
    }
    let node = match key(guest.as_bytes(), true) {
        Ok(k) => k,
        // Left in the layer by an earlier run.
        Err(_) => key(guest.as_bytes(), false)?,
    };
    lock(&SERVED).push((node, host));
    Ok(())
}

/// The permissions and owner of a socket handed in.
pub fn own(guest: &str, mode: u32, uid: u32, gid: u32) {
    for change in [ops::Change::Mode(mode), ops::Change::Owner(uid, gid)] {
        let _ = ops::change_at(AT_FDCWD, guest, true, change);
    }
}

/// Host folder with the AF_UNIX addresses.
fn folder() -> PathBuf {
    let p = std::env::temp_dir().join("elfo-unix");
    let _ = std::fs::create_dir_all(&p);
    p
}

/// The key of a name among the containers that share a memory of the same shape. Who connects tells
/// the listener where in it their channel is: one that has other structures there, or another
/// memory, would write over what it finds. To it, nobody listens at the name.
fn summary(parts: &[&[u8]]) -> u64 {
    let shape = crate::ram::common::shape().to_le_bytes();
    // FNV-1a.
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for p in std::iter::once(&&shape[..]).chain(parts) {
        for &b in *p {
            h = (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
        }
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// The key of the socket node whose file is `id`, the same for whoever names that file.
fn path_key(id: u64) -> u64 {
    summary(&[b"path", &id.to_le_bytes()])
}

/// Connecting or sending to a socket with a path takes write permission on its node, as on Linux.
fn may_connect(name: &[u8]) -> Result<(), i64> {
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    let Ok(path) = std::str::from_utf8(&name[..end]) else {
        return Ok(());
    };
    // An abstract name has no node; a missing one is for `key` to report.
    if !path.is_empty()
        && let Ok(s) = ops::stat_at(AT_FDCWD, path, true)
        && !crate::cred::allow(&s, 2)
    {
        return Err(-EACCES);
    }
    Ok(())
}

/// Host key for an AF_UNIX name. `create`: bind (creates the node); otherwise, the node must exist.
/// An abstract name (starts with NUL) has no node.
fn key(name: &[u8], create: bool) -> Result<u64, i64> {
    if name.first() == Some(&0) {
        // Abstract names belong to the network namespace, path names to the file.
        let netns =
            std::env::var(crate::ipcns::VAR_NETNS).unwrap_or_else(|_| tree::root().to_string());
        return Ok(summary(&[netns.as_bytes(), b"abstract", name]));
    }
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    let path = std::str::from_utf8(&name[..end]).map_err(|_| -EINVAL)?;
    if path.is_empty() {
        return Err(-ENOENT);
    }
    if create {
        // Of the node made here: another process may have replaced it by now.
        let (guest, ino) = ops::make_node(AT_FDCWD, path, S_IFSOCK | 0o777)
            .map_err(|e| if e == -EEXIST { -EADDRINUSE } else { e })?;
        return Ok(path_key(super::identity(&guest, ino)));
    }
    let s = ops::stat_at(AT_FDCWD, path, true)?;
    if s.mode & super::S_IFMT != S_IFSOCK {
        return Err(-ECONNREFUSED);
    }
    let guest = ops::absolute_with_links(AT_FDCWD, path, true)?;
    let id = super::identity(&guest, s.ino);
    Ok(path_key(id))
}

/// Where the address of a socket that a container bound at the machine's file `node` is kept.
fn host_address(prefix: char, node: &std::path::Path) -> std::io::Result<PathBuf> {
    let k = path_key(super::disk::stat(node)?.ino);
    let name = format!("{prefix}{k:016x}");
    // The containers' TEMP is their AppContainer's, not this process's.
    let theirs = crate::sandbox::guest_temp().map(|t| t.join("elfo-unix").join(&name));
    match theirs {
        Some(file) if file.exists() => Ok(file),
        _ => Ok(folder().join(name)),
    }
}

/// Connects, from outside the containers, to the stream socket one of them bound at `node`,
/// a file in a folder or volume it shares.
pub fn connect_host_unix(node: &std::path::Path) -> std::io::Result<std::net::TcpStream> {
    use std::os::windows::io::FromRawSocket;
    let file = host_address('s', node)?;
    let to = unix_host(&file).map_err(|_| std::io::Error::other("path too long"))?;
    start();
    // SAFETY: creates a socket.
    let s = unsafe { ws::socket(i32::from(ws::AF_UNIX), ws::SOCK_STREAM, 0) };
    if s == ws::INVALID_SOCKET {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a socket of ours; the stream closes it. It only reads, writes and sets options.
    let stream = unsafe { std::net::TcpStream::from_raw_socket(s as u64) };
    // SAFETY: a `sockaddr_un` of the size given.
    if unsafe { ws::connect(s, to.as_ptr().cast(), to.len() as i32) } != 0 {
        // Nobody listens there.
        return Err(std::io::ErrorKind::ConnectionRefused.into());
    }
    Ok(stream)
}

/// The loopback port that stands for the datagram socket a container bound at `node`.
pub fn host_unix_datagram(node: &std::path::Path) -> std::io::Result<u16> {
    std::fs::read_to_string(host_address('o', node)?)
        .or_else(|_| std::fs::read_to_string(host_address('d', node)?))
        .ok()
        .and_then(|p| p.parse().ok())
        .ok_or_else(|| std::io::ErrorKind::ConnectionRefused.into())
}

fn unix_of(name: &[u8]) -> Address {
    let mut e = AF_UNIX.to_le_bytes().to_vec();
    e.extend_from_slice(name);
    e
}

/// Socket inodes fit in 32 bits, which is all that `sock_diag` carries.
fn new_ino() -> u64 {
    static NUMBER: AtomicU32 = AtomicU32::new(1);
    let n = NUMBER.fetch_add(1, Ordering::Relaxed);
    u64::from((std::process::id() & 0x3_ffff) << 14 | n & 0x3fff)
}

/// The address bytes and the port of a guest `sockaddr_in`/`sockaddr_in6`.
fn split(a: &[u8]) -> ([u8; 16], u16) {
    let mut ip = [0u8; 16];
    let port = a.get(2..4).map_or(0, |p| u16::from_be_bytes([p[0], p[1]]));
    if family(a) == AF_INET6 {
        if let Some(b) = a.get(8..24) {
            ip.copy_from_slice(b);
        }
    } else if let Some(b) = a.get(4..8) {
        ip[..4].copy_from_slice(b);
    }
    (ip, port)
}

/// The interface (netlink's number) that traffic with `ip` goes through; 0 if there is none.
fn interface_of(ip: IpAddr) -> u32 {
    let ip = match ip {
        IpAddr::V6(a) => a.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    };
    if ip.is_loopback() || ip.is_unspecified() || crate::ports::is_own(ip) {
        return 1;
    }
    let nics = crate::ports::nics();
    if nics.is_empty() {
        return 0;
    }
    let at = nics
        .iter()
        .position(|n| n.v4.is_some_and(|c| c.contains(ip)) || n.v6.is_some_and(|c| c.contains(ip)))
        .unwrap_or(0);
    at as u32 + 2
}

fn interface_of_address(a: &[u8]) -> u32 {
    let (ip, _) = split(a);
    match family(a) {
        AF_INET => interface_of(IpAddr::V4([ip[0], ip[1], ip[2], ip[3]].into())),
        AF_INET6 => interface_of(IpAddr::V6(ip.into())),
        _ => 0,
    }
}

impl Socket {
    /// Makes the tables of the namespace (`/proc/net`, `ss`) show the socket as it is now.
    fn publish(&self) {
        if self.domain == AF_NETLINK {
            return;
        }
        let mut e = table::Entry {
            ino: self.ino,
            family: self.domain,
            kind: self.kind as u8,
            uid: crate::cred::euid(),
            holder: u64::from(std::process::id()) << 32 | (self.s() as u64 & 0xffff_ffff),
            backlog: self.backlog.load(Ordering::Relaxed),
            ..table::Entry::default()
        };
        let listening = self.listening.load(Ordering::Relaxed);
        if self.domain == AF_UNIX {
            e.path = lock(&self.local).clone();
            let connected = !listening && self.name_pair_host().is_ok();
            e.state = if listening {
                table::LISTEN
            } else if connected {
                table::ESTABLISHED
            } else {
                table::CLOSE
            };
        } else {
            e.protocol = match (self.protocol, self.kind) {
                (sctp::IPPROTO_SCTP, _) => sctp::IPPROTO_SCTP,
                (icmp::IPPROTO_ICMP | icmp::IPPROTO_ICMPV6, _) => self.protocol,
                (_, SOCK_DGRAM) => 17,
                _ => 6,
            };
            let Ok(local) = self.name() else { return };
            (e.local, e.local_port) = split(&local);
            let pair = (!listening).then(|| self.name_pair().ok()).flatten();
            let pending = self.connection.outcome().state.load(Ordering::SeqCst) == 1;
            if let Some(pair) = &pair {
                (e.remote, e.remote_port) = split(pair);
                self.interface
                    .store(interface_of_address(pair), Ordering::Relaxed);
            }
            e.state = if listening {
                table::LISTEN
            } else if self.kind == SOCK_DGRAM {
                if e.local_port == 0 && pair.is_none() {
                    return;
                }
                if pair.is_some() {
                    table::ESTABLISHED
                } else {
                    table::CLOSE
                }
            } else if pending {
                table::SYN_SENT
            } else if pair.is_some() {
                table::ESTABLISHED
            } else {
                // A TCP socket neither listening nor connected is not listed.
                return;
            };
        }
        if self.hold() {
            table::publish(&e);
        }
    }

    /// Marks the socket as open for the tables all containers see, until it is dropped.
    fn hold(&self) -> bool {
        if self.held.load(Ordering::Relaxed) == 0 {
            let h = table::hold(self.ino);
            if h == 0 {
                return false;
            }
            if self
                .held
                .compare_exchange(0, h, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                table::release(h);
            }
        }
        true
    }

    /// Takes the socket out of the tables, unless another process still holds it.
    fn unlist(&self) {
        if self.held.load(Ordering::Relaxed) == 0 {
            return;
        }
        table::release(self.held.load(Ordering::Relaxed));
        if table::alive(self.ino) {
            return;
        }
        let first = self.closed_first.load(Ordering::Relaxed) || {
            let (waiting, ready) = table::unread(self.s());
            // Closing with data unread resets the connection, as does a linger of zero; and a
            // peer that closed first is the one that waits.
            let abort = self.getsockopt(1, 13).is_ok_and(|l| {
                l.first().is_some_and(|&on| on != 0) && l.get(4..8) == Some(&[0; 4])
            });
            waiting == 0 && !ready && !abort
        };
        // A connection that never was made leaves nothing.
        let first = first && self.name_pair().is_ok();
        table::closed(self.ino, first, self.stored_on(1, 2), self.stored_on(1, 15));
    }

    /// Counts data that went through an interface; `to` is the other end of a datagram, when
    /// the socket is not connected.
    fn count(&self, sent: bool, length: usize, to: Option<&[u8]>) {
        if !matches!(self.domain, AF_INET | AF_INET6) {
            return;
        }
        let interface = match to {
            Some(a) if !a.is_empty() => interface_of_address(a),
            _ => self.interface.load(Ordering::Relaxed),
        };
        let tcp = self.kind == SOCK_STREAM;
        table::count(interface, sent, length, tcp, self.domain == AF_INET6);
    }

    pub fn bind(&self, end: &[u8]) -> Result<(), i64> {
        self.bind_unlisted(end)?;
        if self.protocol == sctp::IPPROTO_SCTP {
            self.sctp_bound(end);
        }
        self.publish();
        Ok(())
    }

    pub fn listen(&self, queue: i32) -> Result<(), i64> {
        self.listen_unlisted(queue)?;
        // Linux's `somaxconn`.
        self.backlog
            .store(queue.clamp(0, 4096) as u32, Ordering::Relaxed);
        self.publish();
        Ok(())
    }

    pub fn connect(&self, end: &[u8]) -> Result<(), i64> {
        let end = &*self.specified(end);
        let done = self.connect_unlisted(end);
        if matches!(done, Ok(()) | Err(-115)) {
            if self.protocol == sctp::IPPROTO_SCTP {
                self.sctp_link();
            }
            self.publish();
        }
        done
    }

    /// Accepted connection and the address of the caller.
    pub fn accept(&self) -> Result<(Self, Address), i64> {
        let (new, from) = self.accept_unlisted()?;
        if self.protocol == sctp::IPPROTO_SCTP {
            new.sctp_inherit(self);
        }
        new.publish();
        Ok((new, from))
    }

    pub fn send(&self, data: &[u8], flags: u32, destination: Option<&[u8]>) -> Result<usize, i64> {
        let destination = destination.map(|d| self.specified(d));
        let destination = destination.as_deref();
        let n = self.send_uncounted(data, flags, destination)?;
        // The first datagram gave the socket a port.
        if self.kind == SOCK_DGRAM && self.held.load(Ordering::Relaxed) == 0 {
            self.publish();
        }
        self.count(true, n, destination);
        Ok(n)
    }

    /// Reads: (bytes copied, real message size, source).
    pub fn recv(&self, buf: &mut [u8], flags: u32) -> Result<(usize, usize, Address), i64> {
        let got = self.recv_uncounted(buf, flags)?;
        if flags & MSG_PEEK == 0 && got.1 > 0 {
            self.count(false, got.1, Some(&got.2));
        }
        Ok(got)
    }

    fn from(s: ws::SOCKET, domain: u16, kind: u32, protocol: u32) -> Self {
        Socket {
            domain,
            kind,
            protocol,
            without_wait: AtomicBool::new(false),
            bound: AtomicBool::new(false),
            connection: Arc::new(Connection {
                socket: AtomicUsize::new(s),
                ..Connection::default()
            }),
            deadline_rx: AtomicU64::new(0),
            deadline_tx: AtomicU64::new(0),
            listening: AtomicBool::new(false),
            shut_read: AtomicBool::new(false),
            outer: AtomicUsize::new(0),
            twin: AtomicUsize::new(0),
            twin_file: Mutex::new(None),
            over_unix: AtomicBool::new(false),
            shut_write: AtomicBool::new(false),
            outer_at: Mutex::new(None),
            outer_peers: Mutex::new(HashSet::new()),
            outer_connected: AtomicBool::new(false),
            machines: Mutex::new(Vec::new()),
            machine_connected: AtomicUsize::new(0),
            local: Mutex::new(Vec::new()),
            pair: Mutex::new(Vec::new()),
            stored: Mutex::new(BTreeMap::new()),
            retained: Mutex::new(None),
            sctp: sctp::State::default(),
            icmp: icmp::State::default(),
            ino: new_ino(),
            held: AtomicUsize::new(0),
            backlog: AtomicU32::new(0),
            closed_first: AtomicBool::new(false),
            interface: AtomicU32::new(0),
            shareable: AtomicBool::new(false),
            ownership: Mutex::new(None),
            channel: AtomicU64::new(0),
            side: AtomicU32::new(0),
            asked_dns: AtomicBool::new(false),
            pid_nl: AtomicU32::new(0),
            queue_nl: Mutex::new(VecDeque::new()),
        }
    }

    fn channel(&self) -> Option<(u64, usize)> {
        let c = self.channel.load(Ordering::Relaxed);
        (c != 0).then(|| (c, self.side.load(Ordering::Relaxed) as usize))
    }

    fn link_channel(&self, c: u64, side: usize) {
        self.side.store(side as u32, Ordering::Relaxed);
        self.channel.store(c, Ordering::Relaxed);
        if self.stored_on(1, 16) {
            scm_rights::ask_senders(c, side, true);
        }
    }

    /// Whether an option kept in the loader is on.
    fn stored_on(&self, level: u32, name: u32) -> bool {
        lock(&self.stored)
            .get(&(level, name))
            .is_some_and(|v| v.iter().any(|&b| b != 0))
    }

    /// This socket's host port.
    fn port(&self) -> u16 {
        self.name_host().map_or(0, |h| port_of(&h))
    }

    /// AF_UNIX datagram that got a port.
    fn register_port(&self) -> Result<(), i64> {
        if self.channel().is_none() {
            self.link_channel(scm_rights::port_channel(self.port())?, 0);
        }
        Ok(())
    }

    pub fn handle(&self) -> HANDLE {
        self.s() as HANDLE
    }

    /// The second socket of a published port, which travels with this one.
    pub fn outer_handle(&self) -> Option<HANDLE> {
        self.outer().map(|o| o as HANDLE)
    }

    pub fn import_outer(&self, h: HANDLE) {
        self.outer.store(h as usize, Ordering::Release);
    }

    /// What `SCM_RIGHTS` carries besides the handle.
    pub fn state(&self) -> Vec<u8> {
        let (channel, side) = self.channel().unwrap_or((0, 0));
        if channel != 0 {
            scm_rights::in_flight(channel, side);
        }
        // The twin does not travel: whoever receives the listener accepts over TCP only.
        self.close_twin();
        let mut v = Vec::new();
        let mut n = |x: u64| v.extend_from_slice(&x.to_le_bytes());
        for x in [
            u64::from(self.domain),
            u64::from(self.kind),
            u64::from(self.protocol),
            u64::from(self.without_wait.load(Ordering::Relaxed)),
            self.deadline_rx.load(Ordering::Relaxed),
            self.deadline_tx.load(Ordering::Relaxed),
            u64::from(self.listening.load(Ordering::Relaxed)),
            self.ino,
            channel,
            side as u64,
            u64::from(self.over_unix.load(Ordering::Relaxed)),
        ] {
            n(x);
        }
        let (local, pair) = (lock(&self.local), lock(&self.pair));
        n(local.len() as u64);
        v.extend_from_slice(&local);
        v.extend_from_slice(&pair);
        v
    }

    /// Socket that arrived via `SCM_RIGHTS`.
    pub fn import(s: usize, state: &[u8]) -> Self {
        start();
        let n = |i: usize| u64::from_le_bytes(state[8 * i..8 * i + 8].try_into().expect("8 bytes"));
        let mut q = Self::from(s as ws::SOCKET, n(0) as u16, n(1) as u32, n(2) as u32);
        q.without_wait.store(n(3) != 0, Ordering::Relaxed);
        q.deadline_rx.store(n(4), Ordering::Relaxed);
        q.deadline_tx.store(n(5), Ordering::Relaxed);
        q.listening.store(n(6) != 0, Ordering::Relaxed);
        q.ino = n(7);
        if n(8) != 0 {
            scm_rights::assume(n(8), n(9) as usize);
            q.link_channel(n(8), n(9) as usize);
        }
        q.over_unix.store(n(10) != 0, Ordering::Relaxed);
        let names = &state[96..];
        let (local, pair) = names.split_at(n(11) as usize);
        *lock(&q.local) = local.to_vec();
        *lock(&q.pair) = pair.to_vec();
        q
    }

    fn datagram_errors(made: Self) -> Self {
        if made.kind == SOCK_DGRAM {
            report_icmp(made.s(), false);
        }
        made
    }

    fn s(&self) -> ws::SOCKET {
        self.connection.socket()
    }

    /// The host family, when `connect` may swap the socket for a fresh one.
    fn replaceable(&self) -> Option<i32> {
        let tcp = self.kind == SOCK_STREAM && matches!(self.domain, AF_INET | AF_INET6);
        (tcp && !self.bound.load(Ordering::Relaxed)).then(|| family_host(self.domain, self.kind))
    }

    /// socket(2), without the SOCK_NONBLOCK and SOCK_CLOEXEC bits.
    pub fn new(domain: u16, kind: u32, protocol: u32) -> Result<Self, i64> {
        if domain == AF_NETLINK {
            // Only NETLINK_ROUTE (interfaces and addresses); the host handle is just a placeholder.
            if !matches!(kind, SOCK_RAW | SOCK_DGRAM) {
                return Err(-ESOCKTNOSUPPORT);
            }
            if !matches!(protocol, 0 | netlink::NETLINK_SOCK_DIAG) {
                return Err(-EPROTONOSUPPORT);
            }
            let s = raw(i32::from(ws::AF_INET), ws::SOCK_DGRAM)?;
            return Ok(Self::from(s, domain, kind, protocol));
        }
        if icmp::is_icmp(domain, kind, protocol) {
            return Self::icmp_socket(domain, kind, protocol);
        }
        match (domain, kind, protocol) {
            (AF_UNIX, SOCK_STREAM | SOCK_DGRAM | SOCK_SEQPACKET, 0) => {}
            (AF_INET | AF_INET6, SOCK_STREAM, sctp::IPPROTO_SCTP) => {}
            (AF_INET | AF_INET6, SOCK_SEQPACKET, sctp::IPPROTO_SCTP) => {
                // The listener inside is made like any one-to-one socket.
                let s = raw(family_host(domain, SOCK_STREAM), ws::SOCK_STREAM)?;
                let plain = Self::from(s, domain, kind, protocol);
                return plain.one_to_many();
            }
            (AF_INET | AF_INET6, SOCK_STREAM, 0 | 6) => {}
            (AF_INET | AF_INET6, SOCK_DGRAM, 0 | 17) => {}
            (AF_INET | AF_INET6, SOCK_DGRAM, _) => return Err(-EACCES),
            (AF_INET | AF_INET6, 3, _) => return Err(-EPERM),
            (AF_UNIX | AF_INET | AF_INET6, _, _) => return Err(-EPROTONOSUPPORT),
            _ => return Err(-EAFNOSUPPORT),
        }
        let type_host = if kind == SOCK_DGRAM {
            ws::SOCK_DGRAM
        } else {
            ws::SOCK_STREAM
        };
        let s = raw(family_host(domain, kind), type_host)?;
        if domain == AF_INET6 {
            // On Linux, an IPv6 socket also serves IPv4.
            let made = Self::from(s, domain, kind, protocol);
            made.connection
                .set_option(ws::IPPROTO_IPV6, ws::IPV6_V6ONLY, &0u32.to_le_bytes());
            return Ok(Self::datagram_errors(made));
        }
        Ok(Self::datagram_errors(Self::from(s, domain, kind, protocol)))
    }

    /// socketpair(AF_UNIX).
    pub fn pair(kind: u32) -> Result<(Self, Self), i64> {
        let a = Self::new(AF_UNIX, kind, 0)?;
        if kind == SOCK_DGRAM {
            let b = Self::new(AF_UNIX, kind, 0)?;
            for s in [&a, &b] {
                s.link_host(&loopback(0))?;
            }
            a.connect_host(&b.name_host()?)?;
            b.connect_host(&a.name_host()?)?;
            a.register_port()?;
            b.register_port()?;
            return Ok((a, b));
        }
        let listen = Self::new(AF_UNIX, kind, 0)?;
        static N: AtomicU64 = AtomicU64::new(0);
        let file = folder().join(format!(
            "p{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&file);
        let end = unix_host(&file)?;
        let done = (|| {
            listen.link_host(&end)?;
            // SAFETY: bound socket.
            if unsafe { ws::listen(listen.s(), 1) } != 0 {
                return Err(error());
            }
            // Non-blocking, Winsock's connect knocks down a fork child; with the listen
            // backlog it completes immediately.
            a.set_blocking(true);
            let r = a.connect_host(&end);
            a.set_blocking(false);
            r?;
            let (s, _) = accepting::accept(listen.s())?;
            Ok(Self::from(s, AF_UNIX, kind, 0))
        })();
        let _ = std::fs::remove_file(&file);
        let b = done?;
        let c = scm_rights::new_channel()?;
        a.link_channel(c, 0);
        scm_rights::assume(c, 1);
        b.link_channel(c, 1);
        Ok((a, b))
    }

    /// TCP and UDP over IPv4/IPv6 go through the container's port table.
    fn map_ports(&self) -> bool {
        matches!(self.domain, AF_INET | AF_INET6) && matches!(self.kind, SOCK_STREAM | SOCK_DGRAM)
    }

    /// Gives back the published host port this socket holds: a listener goes on, for the
    /// container's own connections, on a port of the system's choosing.
    pub fn leave_published(&self) {
        if !self.map_ports() {
            return;
        }
        // Whoever starts in the namespace that was left finds every port free.
        binds::forget_one(&crate::ports::namespace_name("ip"), self.ino);
        let outer = self.outer.swap(0, Ordering::AcqRel);
        if outer != 0 {
            // SAFETY: it belonged to this socket alone.
            unsafe { ws::closesocket(outer as ws::SOCKET) };
        }
        *lock(&self.outer_at) = None;
        let udp = self.kind == SOCK_DGRAM;
        let Ok(mut h) = self.name_host() else { return };
        let real = port_of(&h);
        if !crate::ports::publishes(real, udp) {
            return;
        }
        h[2..4].fill(0);
        // `-p 127.0.0.2:..` binds there; inside, the loopback must still reach it.
        if let Some((ip, _)) = crate::ports::address_of(&h)
            && !ip.is_loopback()
        {
            if h.len() >= 24 {
                h[8..24].fill(0);
            } else {
                h[4..8].fill(0);
            }
        }
        let _p = crate::threads::port_host();
        let Ok(new) = raw(family_host(self.domain, self.kind), self.kind as i32) else {
            return;
        };
        for (level, name, value) in lock(&self.connection.options).iter() {
            option_host(new, *level, *name, value);
        }
        // SAFETY: a sockaddr of the given size, on a socket just made.
        let ok = unsafe {
            ws::bind(new, h.as_ptr().cast(), h.len() as i32) == 0
                && (!self.listening.load(Ordering::Relaxed)
                    || ws::listen(new, self.backlog.load(Ordering::Relaxed).max(1) as i32) == 0)
        };
        if !ok {
            // SAFETY: ours.
            unsafe { ws::closesocket(new) };
            return;
        }
        let guest = crate::ports::from_real(real, udp);
        self.connection.adopt(new);
        if let Ok(n) = self.name_host() {
            crate::ports::register(guest, port_of(&n), udp, false);
        }
    }

    /// Of several sockets bound to a port, the connections to it are for the one that listens,
    /// which may have another host port than the last one bound.
    fn lead_to_listener(&self) {
        if !self.map_ports() || self.protocol == sctp::IPPROTO_SCTP {
            return;
        }
        let Ok(h) = self.name_host() else { return };
        let Some((ip, real)) = crate::ports::address_of(&h) else {
            return;
        };
        let guest = crate::ports::from_real(real, false);
        if crate::ports::for_connection(guest, false) != real {
            let private =
                ip.is_loopback() && (!crate::ports::nics().is_empty() || crate::ports::isolated());
            crate::ports::register(guest, real, false, private);
        }
    }

    /// This socket's `bind` of `port` on `ip`, as the other sockets compare it.
    fn claim(&self, port: u16, ip: IpAddr) -> binds::Bind {
        binds::Bind {
            port,
            udp: self.kind == SOCK_DGRAM,
            sctp: crate::ports::sctp(),
            ip,
            v6only: self.domain == AF_INET6
                && self
                    .getsockopt(41, 26)
                    .is_ok_and(|v| v.first().is_some_and(|&b| b != 0)),
            reuse_address: self.stored_on(1, 2),
            reuse_port: self.stored_on(1, 15),
            uid: crate::cred::euid(),
            shared: false,
        }
    }

    fn link_host(&self, h: &[u8]) -> Result<(), i64> {
        // SAFETY: sockaddr of the given size.
        let r = unsafe { ws::bind(self.s(), h.as_ptr().cast(), h.len() as i32) };
        if r == 0 { Ok(()) } else { Err(error()) }
    }

    /// Host connect on a local socket (loopback or AF_UNIX), waiting to finish.
    fn connect_host(&self, h: &[u8]) -> Result<(), i64> {
        match host_connect(&self.connection, self.replaceable(), h) {
            0 => Ok(()),
            e => Err(connect_error(e)),
        }
    }

    fn name_host(&self) -> Result<Vec<u8>, i64> {
        name_of(self.s())
    }

    /// The channel of a connection over AF_UNIX.
    fn connected_channel(&self) -> Option<(u64, usize)> {
        self.channel()
            .filter(|_| self.domain == AF_UNIX && self.kind != SOCK_DGRAM)
    }

    /// The other end closed with something it had not read, and nobody was told (`sk_err` of
    /// Linux). `ended`: the host says that the stream is over.
    fn reset_pending(&self, ended: bool) -> bool {
        let ended = ended && !self.shut_read.load(Ordering::Relaxed);
        self.connected_channel()
            .is_some_and(|(c, side)| scm_rights::reset(c, side, ended))
    }

    /// The same, telling it now.
    fn take_reset(&self, ended: bool) -> bool {
        self.reset_pending(ended)
            && self
                .connected_channel()
                .is_some_and(|(c, side)| scm_rights::tell(c, side))
    }

    /// SO_ERROR translated (reads and clears).
    pub fn error_pending(&self) -> i64 {
        if self.connected_channel().is_some()
            && self.take_reset(self.probe(ws::POLLRDNORM, 0) & (ws::POLLHUP | ws::POLLERR) != 0)
        {
            return -ECONNRESET;
        }
        let mut v = [0u8; 4];
        let mut n = 4;
        // SAFETY: output int.
        unsafe {
            ws::getsockopt(
                self.s(),
                ws::SOL_SOCKET,
                ws::SO_ERROR,
                v.as_mut_ptr(),
                &mut n,
            )
        };
        translate(i32::from_le_bytes(v))
    }

    fn set_blocking(&self, yes: bool) {
        let mut nb = u32::from(!yes);
        // SAFETY: FIONBIO argument.
        unsafe { ws::ioctlsocket(self.s(), ws::FIONBIO, &mut nb) };
    }
    fn outer(&self) -> Option<ws::SOCKET> {
        let o = self.outer.load(Ordering::Acquire);
        (o != 0).then_some(o as ws::SOCKET)
    }

    /// The host sockets besides the main one.
    fn others(&self) -> Vec<ws::SOCKET> {
        let twin = self.twin.load(Ordering::Acquire);
        let fixed = [self.outer(), (twin != 0).then_some(twin as ws::SOCKET)];
        let mut all: Vec<ws::SOCKET> = fixed.into_iter().flatten().collect();
        all.extend(lock(&self.machines).iter().filter_map(|m| m.socket));
        all
    }

    fn probe(&self, wants: i16, ms: i32) -> i16 {
        let read = wants & ws::POLLRDNORM != 0;
        let write = wants & ws::POLLWRNORM != 0;
        let events = asked(read, write);
        let one = |socket| afd::Watch { socket, events };
        let mut watches = vec![one(self.s())];
        watches.extend(self.others().into_iter().map(one));
        let timeout = Duration::from_millis(ms.max(0) as u64);
        let Some(seen) = afd::poll(&watches, timeout) else {
            return ws::POLLERR;
        };
        answers(seen, read, write)
    }

    /// Asks the parent for the published socket at `at` (a host `sockaddr`), with this socket's
    /// options.
    fn open_outer(&self, at: &[u8]) -> Result<(), i64> {
        let option = |level: i32, name: i32| {
            let mut v = [0u8; 4];
            let mut n = 4;
            // SAFETY: output int.
            let r = unsafe { ws::getsockopt(self.s(), level, name, v.as_mut_ptr(), &mut n) };
            (r == 0).then_some(v)
        };
        let v6only =
            at[0] == 23 && option(ws::IPPROTO_IPV6, ws::IPV6_V6ONLY).is_some_and(|v| v[0] != 0);
        let shared = self.shareable.load(Ordering::Relaxed);
        let o = crate::hostfs::socket_outside(at, self.kind == SOCK_DGRAM, v6only, shared)
            .map_err(|e| translate(e.raw_os_error().unwrap_or(0)))?;
        for (level, name) in [
            (ws::IPPROTO_TCP, ws::TCP_NODELAY),
            (ws::SOL_SOCKET, ws::SO_KEEPALIVE),
            (ws::SOL_SOCKET, ws::SO_RCVBUF),
            (ws::SOL_SOCKET, ws::SO_SNDBUF),
        ] {
            if let Some(v) = option(level, name)
                && v != [0; 4]
            {
                option_host(o as ws::SOCKET, level, name, &v);
            }
        }
        let mut nb = 1u32;
        // SAFETY: FIONBIO argument.
        unsafe { ws::ioctlsocket(o as ws::SOCKET, ws::FIONBIO, &mut nb) };
        self.outer.store(o, Ordering::Release);
        Ok(())
    }

    /// Waits to become readable or writable. EINTR if a handler runs, EAGAIN at the deadline.
    fn wait(&self, write: bool, deadline: Option<Duration>) -> Result<(), i64> {
        let wants = if write {
            ws::POLLWRNORM
        } else {
            ws::POLLRDNORM
        };
        let start = Instant::now();
        loop {
            // Outside the gate: a fork in another thread must not wait for this poll.
            if crate::threads::run_blocking(|| self.probe(wants, 10)) != 0 {
                return Ok(());
            }
            if signals::delivery() {
                // With a deadline on the socket Linux does not restart.
                return Err(if deadline.is_some() {
                    -EINTR
                } else {
                    -ERESTART
                });
            }
            if deadline.is_some_and(|p| start.elapsed() >= p) {
                return Err(-EAGAIN);
            }
        }
    }

    /// Repeats `op` while it would give EAGAIN and the socket can block.
    fn blocking<T>(
        &self,
        write: bool,
        flags: u32,
        mut op: impl FnMut() -> Result<T, i64>,
    ) -> Result<T, i64> {
        loop {
            match op() {
                Err(e) if e == -EAGAIN => {}
                r => return r,
            }
            if flags & MSG_DONTWAIT != 0 || self.without_wait.load(Ordering::Relaxed) {
                return Err(-EAGAIN);
            }
            let deadline = if write {
                &self.deadline_tx
            } else {
                &self.deadline_rx
            }
            .load(Ordering::Relaxed);
            self.wait(
                write,
                (deadline != 0).then(|| Duration::from_micros(deadline)),
            )?;
        }
    }

    /// What to wait on for any of the `wants` (Linux bits) to show up: the socket, and its
    /// published twin. Empty when readiness does not come from the host socket.
    pub fn watch(&self, wants: u32, out: &mut Vec<afd::Watch>) {
        if self.domain == AF_NETLINK
            || lock(&self.retained).is_some()
            || self.sctp_pending()
            || self.connection.outcome().state.load(Ordering::SeqCst) == 1
        {
            return;
        }
        let mut events = afd::ABORT;
        if wants & (POLLIN | 0x40) != 0 {
            events |= afd::RECEIVE | afd::DISCONNECT | afd::ACCEPT;
        }
        if wants & POLLRDHUP != 0 {
            events |= afd::DISCONNECT;
        }
        if wants & (POLLOUT | 0x100) != 0 {
            events |= afd::SEND | afd::CONNECT_FAIL;
        }
        for socket in std::iter::once(self.s()).chain(self.others()) {
            out.push(afd::Watch { socket, events });
        }
    }

    /// Events ready, in Linux bits.
    pub fn ready(&self) -> u32 {
        self.known()
            .unwrap_or_else(|| self.linux(self.probe(ws::POLLRDNORM | ws::POLLWRNORM, 0)))
    }

    /// Adds to `out` what to ask the host, to learn the readiness of many sockets at once; then
    /// `ready_from` gives it. False if the answer does not come from the host.
    pub fn ask(&self, out: &mut Vec<afd::Watch>) -> bool {
        if self.known().is_some() {
            return false;
        }
        for socket in std::iter::once(self.s()).chain(self.others()) {
            let events = asked(true, true);
            out.push(afd::Watch { socket, events });
        }
        true
    }

    /// Events ready, in Linux bits, from the AFD events that `ask` asked for.
    pub fn ready_from(&self, seen: u32) -> u32 {
        self.linux(answers(seen, true, true))
    }

    /// The readiness that is known without asking the host.
    fn known(&self) -> Option<u32> {
        if self.domain == AF_NETLINK {
            let reading = if lock(&self.queue_nl).is_empty() {
                0
            } else {
                POLLIN | 0x40
            };
            return Some(reading | POLLOUT | 0x100);
        }
        if lock(&self.retained).is_some() || self.sctp_pending() {
            return Some(POLLIN | 0x40 | POLLOUT | 0x100);
        }
        match self.connection.outcome().state.load(Ordering::SeqCst) {
            // The connection is still running on the thread: nothing is ready.
            1 => Some(0),
            2 if self.connection.outcome().error.load(Ordering::SeqCst) != 0 => {
                Some(POLLOUT | 0x100 | POLLERR | POLLHUP)
            }
            _ => None,
        }
    }

    /// Only the other side ended its writing: the connection is still open one way. Asked to the
    /// stack because the descriptor may be shared with processes that shut it down.
    fn half_closed(&self) -> bool {
        const SIO_TCP_INFO: u32 = 0xD800_0027;
        const CLOSE_WAIT: u32 = 7;
        if self.over_unix.load(Ordering::Relaxed) {
            return !self.shut_write.load(Ordering::Relaxed);
        }
        if let Some((c, side)) = self.connected_channel() {
            return !self.shut_write.load(Ordering::Relaxed) && scm_rights::half_closed(c, side);
        }
        let version = 0u32;
        // `TCP_INFO_v0`, which starts with the state.
        let mut info = [0u32; 24];
        let mut size = 0;
        // SAFETY: buffers of the given sizes, and no overlapped structure.
        let r = unsafe {
            ws::WSAIoctl(
                self.s(),
                SIO_TCP_INFO,
                (&raw const version).cast(),
                size_of_val(&version) as u32,
                info.as_mut_ptr().cast(),
                size_of_val(&info) as u32,
                &mut size,
                std::ptr::null_mut(),
                None,
            )
        };
        r == 0 && info[0] == CLOSE_WAIT
    }

    /// The host's answer (`WSAPoll` bits) in Linux bits.
    fn linux(&self, r: i16) -> u32 {
        let mut e = 0;
        if r & ws::POLLRDNORM != 0 {
            e |= POLLIN | 0x40;
        }
        if r & ws::POLLWRNORM != 0 {
            e |= POLLOUT | 0x100;
        }
        if r & ws::POLLERR != 0 {
            e |= POLLERR;
        }
        // A failure ends both directions; an orderly end of the other side only one, unless
        // this side had already ended its own.
        if r & ws::POLLERR != 0 {
            e |= POLLHUP | POLLIN | POLLRDHUP;
        } else if r & ws::POLLHUP != 0 {
            e |= POLLIN | 0x40 | POLLRDHUP;
            if !self.half_closed() {
                e |= POLLHUP;
            }
        }
        if self.shut_read.load(Ordering::Relaxed) {
            e |= POLLIN | 0x40 | POLLRDHUP;
        }
        if r & (ws::POLLERR | ws::POLLHUP) != 0 && self.reset_pending(true) {
            e |= POLLIN | 0x40 | POLLOUT | 0x100 | POLLERR | POLLHUP | POLLRDHUP;
        } else if e & POLLERR != 0
            && let Some((c, side)) = self.connected_channel()
            && scm_rights::told(c, side)
        {
            // The host never forgets its error.
            e &= !POLLERR;
        }
        e
    }

    /// Puts a message on the queue of a netlink socket (the `mq_notify` notification with `SIGEV_THREAD`).
    pub fn inject_netlink(&self, data: &[u8]) -> bool {
        if self.domain != AF_NETLINK {
            return false;
        }
        lock(&self.queue_nl).push_back(data.to_vec());
        true
    }

    /// SCTP has ports of its own, apart from TCP's.
    fn port_space(&self) -> Option<crate::ports::SctpSpace> {
        (self.protocol == sctp::IPPROTO_SCTP).then(crate::ports::sctp_space)
    }

    fn bind_unlisted(&self, end: &[u8]) -> Result<(), i64> {
        if self.is_icmp() {
            return self.icmp_bind(end);
        }
        if let Some(listener) = self.sctp_listener() {
            return listener.bind(end);
        }
        let _space = self.port_space();
        // Port 0 (netcat does this) leaves the choice to the system.
        if end.get(2..4) != Some(&[0, 0]) {
            self.bound.store(true, Ordering::Relaxed);
        }
        if self.domain == AF_NETLINK {
            if family(end) != AF_NETLINK || end.len() < 12 {
                return Err(-EINVAL);
            }
            let pid = u32::from_le_bytes(end[4..8].try_into().expect("4 bytes"));
            self.pid_nl
                .store(if pid == 0 { tree::my() } else { pid }, Ordering::Relaxed);
            return Ok(());
        }
        if self.domain != AF_UNIX {
            let mut h = to_host(end, self.domain)?;
            let guest = u16::from_be_bytes([h[2], h[3]]);
            let map = self.map_ports() && guest != 0;
            let udp = self.kind == SOCK_DGRAM;
            let mut outer = None;
            // A server on the loopback is the container's own; one on an address of the
            // container listens on every address, and shows the one asked for.
            let (mut private, mut shown) = (false, None);
            if let Some((ip, _)) = crate::ports::address_of(&h) {
                if ip.is_loopback() {
                    private = !crate::ports::nics().is_empty() || crate::ports::isolated();
                } else if crate::ports::is_own(ip) {
                    shown = Some(ip);
                    if h.len() >= 24 {
                        h[8..24].fill(0);
                    } else {
                        h[4..8].fill(0);
                    }
                }
            }
            // What the other sockets on the port mean, before the host is asked.
            let asked = map.then(|| crate::ports::address_of(&to_host(end, self.domain).ok()?));
            let exposed = !private
                && !crate::hostfs::remote()
                && crate::ports::outside_port(guest, udp).is_some();
            let asked = asked.flatten().map(|(ip, _)| {
                let mut claim = self.claim(guest, ip);
                claim.shared = claim.shares_host_port(exposed);
                claim
            });
            let namespace = crate::ports::bind_namespace();
            // A connection in TIME_WAIT keeps its port.
            if asked.as_ref().is_some_and(table::lingering) {
                return Err(-EADDRINUSE);
            }
            let others = match &asked {
                Some(claim) if self.hold() => binds::take(&namespace, self.ino, claim, true)?,
                _ => binds::Beside::default(),
            };
            if map && private {
                h[2..4].copy_from_slice(&crate::ports::to_bind_private(guest, udp).to_be_bytes());
            } else if map {
                match crate::ports::outside_port(guest, udp).filter(|_| crate::hostfs::remote()) {
                    Some(port) => {
                        let mut at = h.clone();
                        at[2..4].copy_from_slice(&port.to_be_bytes());
                        crate::ports::bind_address(&mut at, guest, udp);
                        let inside = crate::ports::inside_port(guest, udp)
                            .filter(|&p| p != port)
                            .unwrap_or(0);
                        h[2..4].copy_from_slice(&inside.to_be_bytes());
                        outer = Some((at, port));
                    }
                    None => {
                        h[2..4].copy_from_slice(&crate::ports::to_bind(guest, udp).to_be_bytes());
                        crate::ports::bind_address(&mut h, guest, udp);
                    }
                }
            }
            if let Some(real) = others.real {
                h[2..4].copy_from_slice(&real.to_be_bytes());
            } else if others.apart {
                // The published port stays with it where it is only taken at `listen`, which
                // Linux gives to one of them.
                h[2..4].fill(0);
            }
            if asked.is_some_and(|c| c.serves_together()) {
                self.shareable.store(true, Ordering::Relaxed);
            }
            if asked.is_some_and(|c| c.shared) {
                self.host_option(ws::SOL_SOCKET, ws::SO_REUSEADDR, &1u32.to_le_bytes())?;
            }
            if let Err(e) = self.link_host(&h) {
                binds::forget_one(&namespace, self.ino);
                return Err(e);
            }
            if map {
                let n = self.name_host()?;
                if let Some((at, port)) = outer {
                    crate::ports::alias(port, guest, udp);
                    if udp {
                        self.open_outer(&at)?;
                    } else {
                        *lock(&self.outer_at) = Some(at);
                    }
                }
                let real = u16::from_be_bytes([n[2], n[3]]);
                // One that another container reaches keeps the name it is reached by.
                crate::ports::register(guest, real, udp, private && !others.public);
                binds::at(&namespace, self.ino, real, !private);
            } else if self.map_ports() {
                // A port the system picked is as taken as any other.
                let real = port_of(&self.name_host()?);
                let port = crate::ports::from_real(real, udp);
                if let Some((ip, _)) = crate::ports::address_of(&to_host(end, self.domain)?)
                    && self.hold()
                {
                    binds::take(&namespace, self.ino, &self.claim(port, ip), false)?;
                    binds::at(&namespace, self.ino, real, !private);
                }
            }
            if let Some(ip) = shown {
                let port = crate::ports::from_real(self.port(), udp);
                *lock(&self.local) = guest_address(self.domain, ip, port);
            }
            return Ok(());
        }
        if family(end) != AF_UNIX {
            return Err(-EINVAL);
        }
        let mut local = lock(&self.local);
        if !local.is_empty() {
            return Err(-EINVAL);
        }
        // Only the family: abstract name chosen by the system (autobind).
        let name = if end.len() == 2 {
            static N: AtomicU64 = AtomicU64::new(0);
            let n = u64::from(std::process::id()) << 20 | N.fetch_add(1, Ordering::Relaxed);
            format!("\0{n:05x}").into_bytes()
        } else {
            end[2..].to_vec()
        };
        let k = key(&name, true)?;
        let base = folder();
        // An abstract name belongs to whoever bound it until the socket closes.
        if name[0] == 0 {
            *lock(&self.ownership) = Some(take_ownership(&base.join(format!("a{k:016x}")))?);
        }
        if self.kind == SOCK_DGRAM {
            let file = base.join(format!("d{k:016x}"));
            self.link_host(&loopback(0))?;
            let h = self.name_host()?;
            let port = u16::from_be_bytes([h[2], h[3]]);
            std::fs::write(&file, port.to_string()).map_err(|_| -EIO)?;
            // What the machine sends to an AppContainer's loopback is dropped: a socket in a
            // volume, which the machine may write to, gets a second one outside.
            let outside = base.join(format!("o{k:016x}"));
            let _ = std::fs::remove_file(&outside);
            let path = String::from_utf8_lossy(&name);
            if crate::hostfs::remote()
                && name[0] != 0
                && super::in_volume(path.trim_end_matches('\0'))
            {
                self.open_outer(&loopback(0))?;
                if let Some(o) = self.outer() {
                    let port = port_of(&name_of(o)?);
                    std::fs::write(&outside, port.to_string()).map_err(|_| -EIO)?;
                }
            }
            std::fs::write(base.join(format!("p{port}.name")), &name).map_err(|_| -EIO)?;
            self.register_port()?;
        } else {
            let file = base.join(format!("s{k:016x}"));
            let h = unix_host(&file)?;
            // Leftover from a previous run.
            let _ = std::fs::remove_file(&file);
            self.link_host(&h)?;
            std::fs::write(base.join(format!("s{k:016x}.name")), &name).map_err(|_| -EIO)?;
        }
        *local = name;
        Ok(())
    }

    /// Host address to send to, from a guest name, and what it is to the container.
    fn destination(&self, end: &[u8]) -> Result<(Vec<u8>, Route), i64> {
        if self.domain != AF_UNIX {
            let mut h = to_host(end, self.domain)?;
            let route = crate::ports::route(&mut h, self.kind == SOCK_DGRAM)?;
            return Ok((h, route));
        }
        if family(end) != AF_UNIX || end.len() <= 2 {
            return Err(-EINVAL);
        }
        may_connect(&end[2..])?;
        let k = key(&end[2..], false)?;
        if self.kind != SOCK_DGRAM
            && let Some((_, host)) = lock(&SERVED).iter().find(|(node, _)| *node == k)
        {
            return unix_host(host).map(|h| (h, Route::Outside));
        }
        let host = if self.kind == SOCK_DGRAM {
            let port = std::fs::read_to_string(folder().join(format!("d{k:016x}")))
                .ok()
                .and_then(|p| p.parse().ok())
                .ok_or(-ECONNREFUSED)?;
            loopback(port)
        } else {
            unix_host(&folder().join(format!("s{k:016x}")))?
        };
        Ok((host, Route::Outside))
    }

    /// Before a `connect` or a datagram within the container networks: takes a local port and
    /// records that it is this container's, so that the other side sees its address.
    fn record_source(&self, route: Route) -> Result<(), i64> {
        if self.domain == AF_UNIX
            || matches!(route, Route::Outside | Route::Dns)
            || crate::ports::my_service() == 0
        {
            return Ok(());
        }
        let flags = if route == Route::Loopback {
            crate::ports::OWN_LOOPBACK
        } else {
            0
        };
        if self.kind == SOCK_STREAM {
            self.ensure_bound()?;
            self.connection
                .source
                .store(u32::from(flags) + 1, Ordering::SeqCst);
        } else if !self.bound.load(Ordering::Relaxed) {
            // A bound datagram socket is known by the port table already.
            self.ensure_bound()?;
            crate::ports::source(self.port(), true, flags);
        }
        Ok(())
    }

    /// Takes a local port, if the socket has none yet, without it counting as the guest's choice.
    fn ensure_bound(&self) -> Result<(), i64> {
        if self.name_host().is_ok_and(|h| port_of(&h) != 0) {
            return Ok(());
        }
        let family = family_host(self.domain, self.kind);
        let mut h = vec![0u8; if self.domain == AF_INET6 { 28 } else { 16 }];
        h[..2].copy_from_slice(&(family as u16).to_le_bytes());
        self.link_host(&h)
    }

    /// The names a connected socket shows: the guest's destination, and its own address.
    fn name_ends(&self, end: &[u8], route: Route) {
        if self.domain == AF_UNIX {
            return;
        }
        let Ok(h) = to_host(end, self.domain) else {
            return;
        };
        let Some((ip, port)) = crate::ports::address_of(&h) else {
            return;
        };
        let udp = self.kind == SOCK_DGRAM;
        let mine = match route {
            Route::Loopback if udp => Some(ip).filter(|i| !i.is_unspecified()),
            Route::Loopback => None,
            _ => crate::ports::own_address(ip),
        };
        if let Some(mine) = mine {
            *lock(&self.local) = guest_address(self.domain, mine, self.port());
        }
        if route != Route::Loopback {
            *lock(&self.pair) = guest_address(self.domain, ip, port);
        }
    }

    /// A datagram socket `connect`ed to the embedded DNS server.
    fn connected_to_dns(&self) -> bool {
        self.domain != AF_UNIX
            && self.kind == SOCK_DGRAM
            && crate::ports::address_of(&lock(&self.pair))
                == Some((IpAddr::V4(crate::ports::DNS), 53))
    }

    /// A query to the embedded DNS server: a name of the networks is answered here, any other
    /// goes on to the machine's servers.
    fn ask_dns(&self, query: &[u8]) -> Result<usize, i64> {
        self.ensure_bound()?;
        self.asked_dns.store(true, Ordering::Relaxed);
        let six = self.domain == AF_INET6;
        match super::dns::answer(query, six) {
            super::dns::Answer::Reply(reply) => {
                let from = std::net::UdpSocket::bind((crate::ports::DNS, 0)).map_err(|_| -EIO)?;
                from.send_to(&reply, ("127.0.0.1", self.port()))
                    .map_err(|_| -EIO)?;
            }
            super::dns::Answer::Forward(server) => {
                let mut h = vec![0u8; if six { 28 } else { 16 }];
                h[..2].copy_from_slice(&(family_host(self.domain, self.kind) as u16).to_le_bytes());
                h[2..4].copy_from_slice(&53u16.to_be_bytes());
                crate::ports::set_address(&mut h, server);
                self.blocking(true, 0, || self.send_to(query, Some(&h)))?;
            }
        }
        Ok(query.len())
    }

    /// A TCP connection to the embedded DNS server: it reaches a thread of this process that
    /// answers the questions.
    fn connect_dns(&self, end: &[u8]) -> Result<(), i64> {
        if !lock(&self.pair).is_empty() {
            return Err(-EISCONN);
        }
        let six = self.domain == AF_INET6;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|_| -ECONNREFUSED)?;
        let port = listener.local_addr().map_err(|_| -ECONNREFUSED)?.port();
        let mut h = vec![0u8; if six { 28 } else { 16 }];
        h[..2].copy_from_slice(&(family_host(self.domain, self.kind) as u16).to_le_bytes());
        h[2..4].copy_from_slice(&port.to_be_bytes());
        crate::ports::set_address(&mut h, IpAddr::V4(Ipv4Addr::LOCALHOST));
        self.connect_blocking(&h)?;
        let (stream, _) = listener.accept().map_err(|_| -ECONNREFUSED)?;
        std::thread::spawn(move || super::dns::serve(stream, six));
        self.name_ends(end, Route::Dns);
        if self.without_wait.load(Ordering::Relaxed) {
            self.connection.outcome().error.store(0, Ordering::SeqCst);
            self.connection.outcome().state.store(2, Ordering::SeqCst);
            return Err(-EINPROGRESS);
        }
        Ok(())
    }

    /// What the guest sees as the sender of a datagram or the caller of a connection that
    /// really came from `h`, and the address of this container it wrote to.
    fn seen(&self, h: &[u8]) -> Option<(Address, Option<Address>)> {
        let udp = self.kind == SOCK_DGRAM;
        if self.asked_dns.load(Ordering::Relaxed)
            && let Some((ip, port)) = crate::ports::address_of(h)
            && (ip == IpAddr::V4(crate::ports::DNS) || port == 53 && super::dns::is_forwarder(ip))
        {
            let dns = guest_address(self.domain, IpAddr::V4(crate::ports::DNS), 53);
            return Some((dns, None));
        }
        let machine = lock(&self.machines).iter().find_map(|m| {
            let mut peer = vec![0u8; 128];
            let mut n = peer.len() as i32;
            let ok = match m.socket {
                // SAFETY: a buffer of the size given.
                Some(s) => unsafe { ws::getpeername(s, peer.as_mut_ptr().cast(), &mut n) == 0 },
                None => {
                    peer.clone_from(&m.to);
                    true
                }
            };
            (ok && crate::ports::address_of(&peer) == crate::ports::address_of(h))
                .then(|| m.name.clone())
        });
        if let Some(name) = machine {
            return Some((name, None));
        }
        let mine = crate::ports::from_real(self.port(), udp);
        let (ip, port, to) = crate::ports::seen(h, mine, udp)?;
        Some((
            guest_address(self.domain, ip, port),
            to.map(|to| guest_address(self.domain, to, mine)),
        ))
    }

    /// Linux address of whoever is at `h` (host).
    fn origin(&self, h: Vec<u8>) -> Address {
        if self.domain != AF_UNIX {
            return match self.seen(&h) {
                Some((from, _)) => from,
                None => from_host(h, self.kind == SOCK_DGRAM),
            };
        }
        let file = if self.kind == SOCK_DGRAM && h.len() >= 4 {
            Some(folder().join(format!("p{}.name", u16::from_be_bytes([h[2], h[3]]))))
        } else {
            let path: Vec<u8> = h.iter().skip(2).copied().take_while(|&b| b != 0).collect();
            (!path.is_empty())
                .then(|| PathBuf::from(format!("{}.name", String::from_utf8_lossy(&path))))
        };
        unix_of(&file.and_then(|a| std::fs::read(a).ok()).unwrap_or_default())
    }

    /// A listening SCTP socket whose port is published goes into the list of published ports.
    fn publish_sctp(&self) -> Result<(), i64> {
        let real = port_of(&self.name_host()?);
        let guest = crate::ports::from_real(real, false);
        let Some(port) = crate::ports::published_sctp(guest) else {
            return Ok(());
        };
        let real = if crate::hostfs::remote() {
            // As for TCP, what comes from outside the AppContainer needs a socket made there.
            let mut at = loopback(0);
            let ip: IpAddr = port.ip.parse().unwrap_or(Ipv4Addr::UNSPECIFIED.into());
            if !crate::ports::set_address(&mut at, ip) {
                return Ok(());
            }
            self.open_outer(&at)?;
            let Some(outer) = self.outer() else {
                return Ok(());
            };
            port_of(&name_of(outer)?)
        } else {
            real
        };
        sctp::publish(self.ino, port.host, real)
    }

    fn listen_unlisted(&self, queue: i32) -> Result<(), i64> {
        if let Some(done) = self.sctp_listen(queue) {
            return done;
        }
        let _space = self.port_space();
        if self.kind == SOCK_DGRAM {
            return Err(-EOPNOTSUPP);
        }
        if self.map_ports() && self.protocol != sctp::IPPROTO_SCTP {
            binds::listen(&crate::ports::bind_namespace(), self.ino)?;
        }
        // SAFETY: open socket.
        if unsafe { ws::listen(self.s(), queue.max(1)) } != 0 {
            return Err(error());
        }
        self.lead_to_listener();
        let at = lock(&self.outer_at).take();
        if let Some(at) = at {
            self.open_outer(&at)?;
        }
        // The AF_UNIX twin is found by the guest port, which TCP may use as well.
        if self.protocol == sctp::IPPROTO_SCTP {
            self.sctp_register(port_of(&self.name_host()?), 0);
            self.publish_sctp()?;
        } else {
            self.listen_beside(queue.max(1));
            if self.domain == AF_UNIX {
                scm_rights::listening();
            }
        }
        self.listening.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn accept_unlisted(&self) -> Result<(Self, Address), i64> {
        if self.kind == SOCK_DGRAM {
            return Err(-EOPNOTSUPP);
        }
        if !self.listening.load(Ordering::Relaxed) {
            return Err(-EINVAL);
        }
        let mut unix = false;
        let (s, h) = self.blocking(false, 0, || {
            let mut taken = accepting::accept(self.s());
            if matches!(taken, Err(e) if e == -EAGAIN)
                && let Some(o) = self.outer()
            {
                taken = accepting::accept(o);
            }
            let twin = self.twin.load(Ordering::Acquire) as ws::SOCKET;
            if matches!(taken, Err(e) if e == -EAGAIN) && twin != 0 {
                taken = accepting::accept(twin);
                unix = taken.is_ok();
            }
            taken
        })?;
        let new = Self::from(s, self.domain, self.kind, self.protocol);
        // As Linux, where the accepted socket inherits them.
        for key in [(1, 2), (1, 15)] {
            if let Some(v) = lock(&self.stored).get(&key).cloned() {
                lock(&new.stored).insert(key, v);
            }
        }
        if unix {
            let from = self.accepted_beside(&new)?;
            return Ok((new, from));
        }
        if self.domain != AF_UNIX
            && let Some((from, to)) = self.seen(&h)
        {
            *lock(&new.pair) = from.clone();
            if let Some(to) = to {
                *lock(&new.local) = to;
            }
            return Ok((new, from));
        }
        let from = self.origin(h);
        if self.domain == AF_UNIX {
            // Introduction of whoever connected (see `connect`).
            if let Some(b) = new.introduction::<24>() {
                let n =
                    |i: usize| u64::from_le_bytes(b[8 * i..8 * i + 8].try_into().expect("8 bytes"));
                if n(0) == u64::from_le_bytes(*b"elfoUNIX") {
                    scm_rights::assume(n(2), 1);
                    new.link_channel(n(2), 1);
                }
            }
        }
        if self.domain == AF_UNIX {
            *lock(&new.local) = lock(&self.local).clone();
            *lock(&new.pair) = from.get(2..).unwrap_or_default().to_vec();
        }
        Ok((new, from))
    }

    /// Reads the introduction of an accepted local connection; `None` if the peer left without
    /// sending it. The connection is already taken, so no signal ends this wait: a server that
    /// gets one (`SIGCHLD`) would otherwise drop the client.
    fn introduction<const N: usize>(&self) -> Option<[u8; N]> {
        let mut b = [0u8; N];
        let mut done = 0;
        while done < b.len() {
            if crate::threads::run_blocking(|| self.probe(ws::POLLRDNORM, 10)) == 0 {
                continue;
            }
            match self.receive(&mut b[done..], 0) {
                Ok((0, _)) => return None,
                Ok((n, _)) => done += n,
                Err(e) if e == -EAGAIN => {}
                Err(_) => return None,
            }
        }
        Some(b)
    }

    /// The guest's destination, with the unspecified address replaced by the loopback, as Linux
    /// does for `0.0.0.0`, `::` and `::ffff:0.0.0.0`. Winsock refuses to reach them.
    fn specified<'a>(&self, end: &'a [u8]) -> Cow<'a, [u8]> {
        // Where the address is, and the loopback that takes its place.
        let (at, loopback): (usize, &[u8]) = match (self.domain, family(end), end.get(8..24)) {
            (AF_INET, AF_INET, _) if end.get(4..8) == Some(&[0; 4]) => (4, &[127, 0, 0, 1]),
            (AF_INET6, AF_INET6, Some(a)) if a == [0; 16] => {
                (8, const { &Ipv6Addr::LOCALHOST.octets() })
            }
            (AF_INET6, AF_INET6, Some(a))
                if a[..12] == [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff] && a[12..] == [0; 4] =>
            {
                (20, &[127, 0, 0, 1])
            }
            _ => return Cow::Borrowed(end),
        };
        let mut new = end.to_vec();
        new[at..at + loopback.len()].copy_from_slice(loopback);
        Cow::Owned(new)
    }

    fn connect_unlisted(&self, end: &[u8]) -> Result<(), i64> {
        if self.is_icmp() {
            return self.icmp_connect(end);
        }
        if let Some(done) = self.sctp_connect(end) {
            return done;
        }
        let _space = self.port_space();
        // AF_UNSPEC dissolves the association of a datagram.
        if self.kind == SOCK_DGRAM && family(end) == 0 {
            let zero = vec![0u8; if self.domain == AF_INET6 { 28 } else { 16 }];
            // SAFETY: zeroed address.
            unsafe { ws::connect(self.s(), zero.as_ptr().cast(), zero.len() as i32) };
            if self.outer_connected.swap(false, Ordering::Relaxed)
                && let Some(o) = self.outer()
            {
                // SAFETY: as above.
                unsafe { ws::connect(o, zero.as_ptr().cast(), zero.len() as i32) };
            }
            lock(&self.pair).clear();
            self.machine_connected.store(0, Ordering::Release);
            if self.domain != AF_UNIX {
                lock(&self.local).clear();
            }
            return Ok(());
        }
        let (mut h, route) = self.destination(end)?;
        // Outside an AppContainer, a published SCTP port of another container is just there.
        if let Some(real) = self.published_at(end, route)?
            && !crate::hostfs::remote()
        {
            h[2..4].copy_from_slice(&real.to_be_bytes());
        }
        self.name_machine(end, &h, route)?;
        if let Some(to) = self.machine_at(end, route)? {
            return self.connect_machine(end, &h, &to, route);
        }
        self.machine_connected.store(0, Ordering::Release);
        if route == Route::Dns && self.kind == SOCK_DGRAM {
            // Nothing is connected on the host: the queries go on from here.
            self.ensure_bound()?;
            self.name_ends(end, route);
            return Ok(());
        }
        if route == Route::Dns && self.kind == SOCK_STREAM {
            return self.connect_dns(end);
        }
        if self.over_unix.load(Ordering::Relaxed) {
            return Err(-EISCONN);
        }
        if self.protocol != sctp::IPPROTO_SCTP && self.connect_beside(end) {
            if !self.without_wait.load(Ordering::Relaxed) {
                return Ok(());
            }
            self.connection.outcome().error.store(0, Ordering::SeqCst);
            self.connection.outcome().state.store(2, Ordering::SeqCst);
            return Err(-EINPROGRESS);
        }
        if self.kind == SOCK_DGRAM {
            if self.domain == AF_UNIX {
                self.ensure_port()?;
            }
            report_icmp(self.s(), true);
        }
        self.record_source(route)?;
        if self.protocol == sctp::IPPROTO_SCTP && self.kind == SOCK_STREAM {
            self.ensure_bound()?;
            self.sctp_register(self.port(), port_of(&h));
        }
        let without_wait = self.without_wait.load(Ordering::Relaxed);
        if self.kind != SOCK_DGRAM && (!without_wait || self.domain == AF_UNIX) {
            self.connect_blocking(&h)?;
        } else if self.kind != SOCK_DGRAM {
            let r = self.connect_in_progress(&h);
            self.name_ends(end, route);
            return r;
        } else {
            let outer = self
                .outer()
                .filter(|_| lock(&self.outer_peers).contains(&h));
            self.outer_connected
                .store(outer.is_some(), Ordering::Relaxed);
            let s = outer.unwrap_or(self.s());
            // SAFETY: sockaddr of the given size.
            let r = unsafe { ws::connect(s, h.as_ptr().cast(), h.len() as i32) };
            if r != 0 {
                let mut e = error();
                if e == -EAGAIN {
                    e = -EINPROGRESS;
                    // On Linux AF_UNIX the connect is never "in progress".
                    if self.domain == AF_UNIX {
                        e = self
                            .wait_connection()
                            .map_or_else(|e| e, |()| self.error_pending());
                    }
                }
                if e != 0 {
                    return Err(e);
                }
            }
        }
        self.name_ends(end, route);
        if self.domain == AF_UNIX {
            *lock(&self.pair) = end[2..].to_vec();
            // A server outside the container is not a guest: it gets no greeting.
            if self.kind != SOCK_DGRAM && !served_at(&h) {
                let c = scm_rights::new_channel()?;
                let mut b = *b"elfoUNIX";
                let mut m = Vec::new();
                for x in [u64::from_le_bytes(b), u64::from(tree::root()), c] {
                    b = x.to_le_bytes();
                    m.extend_from_slice(&b);
                }
                if let Some(root) = scm_rights::root_of(self.peer_host_pid()) {
                    scm_rights::expect_peer(c, root);
                }
                self.send_to(&m, None)?;
                self.link_channel(c, 0);
            }
        }
        Ok(())
    }

    /// The guest's destination as a host `sockaddr`, when it is a program of the machine that
    /// only the parent can reach.
    fn machine_at(&self, end: &[u8], route: Route) -> Result<Option<Vec<u8>>, i64> {
        if !matches!(self.domain, AF_INET | AF_INET6)
            || !matches!(self.kind, SOCK_STREAM | SOCK_DGRAM)
            || !crate::hostfs::remote()
        {
            return Ok(None);
        }
        let mut to = to_host(end, self.domain)?;
        if self.protocol == sctp::IPPROTO_SCTP {
            let Some(real) = self.published_at(end, route)? else {
                return Ok(None);
            };
            to[2..4].copy_from_slice(&real.to_be_bytes());
            return Ok(Some(to));
        }
        let udp = self.kind == SOCK_DGRAM;
        Ok(crate::ports::to_machine(&to, route, udp).then_some(to))
    }

    /// Where an SCTP destination that is a published port of the machine is really served.
    fn published_at(&self, end: &[u8], route: Route) -> Result<Option<u16>, i64> {
        if self.protocol != sctp::IPPROTO_SCTP {
            return Ok(None);
        }
        let to = to_host(end, self.domain)?;
        Ok(crate::ports::to_machine(&to, route, false)
            .then(|| sctp::published(port_of(&to)))
            .flatten())
    }

    /// The socket `connect` chose among those to programs of the machine.
    fn machine_connected(&self) -> Option<ws::SOCKET> {
        let m = self.machine_connected.load(Ordering::Acquire);
        (m != 0).then_some(m as ws::SOCKET)
    }

    fn machine_to(&self, h: &[u8]) -> Option<ws::SOCKET> {
        lock(&self.machines)
            .iter()
            .find(|m| m.to == h)
            .and_then(|m| m.socket)
    }

    /// Records the way to `h`; the oldest of too many gives way.
    fn add_machine(&self, end: &[u8], h: &[u8], socket: Option<ws::SOCKET>) -> Result<(), i64> {
        let (ip, port) = crate::ports::address_of(&to_host(end, self.domain)?).ok_or(-EINVAL)?;
        let mut machines = lock(&self.machines);
        if machines.len() >= MACHINES
            && let Some(old) = machines.remove(0).socket
        {
            // SAFETY: it belonged to this socket alone.
            unsafe { ws::closesocket(old) };
        }
        machines.push(Machine {
            to: h.to_vec(),
            name: guest_address(self.domain, ip, port),
            socket,
        });
        Ok(())
    }

    /// Outside an AppContainer the socket reaches the machine by itself, but what answers
    /// must still carry the name the datagram was sent to.
    fn name_machine(&self, end: &[u8], h: &[u8], route: Route) -> Result<(), i64> {
        if self.kind == SOCK_DGRAM
            && matches!(self.domain, AF_INET | AF_INET6)
            && !crate::hostfs::remote()
            && crate::ports::to_machine(&to_host(end, self.domain)?, route, true)
            && !lock(&self.machines).iter().any(|m| m.to == h)
        {
            self.add_machine(end, h, None)?;
        }
        Ok(())
    }

    /// Makes `h`, the destination as rewritten for this process, lead to the program of the
    /// machine at `to`; returns the socket that does.
    fn open_machine(&self, end: &[u8], h: &[u8], to: &[u8]) -> Result<ws::SOCKET, i64> {
        if let Some(socket) = self.machine_to(h) {
            return Ok(socket);
        }
        let new = crate::hostfs::socket_to_machine(to, true)
            .map_err(|e| connect_error(e.raw_os_error().unwrap_or(0)))?
            as ws::SOCKET;
        let mut nb = 1u32;
        // SAFETY: FIONBIO argument.
        unsafe { ws::ioctlsocket(new, ws::FIONBIO, &mut nb) };
        report_icmp(new, true);
        self.add_machine(end, h, Some(new))?;
        Ok(new)
    }

    fn connect_machine(&self, end: &[u8], h: &[u8], to: &[u8], route: Route) -> Result<(), i64> {
        if self.kind == SOCK_DGRAM {
            self.ensure_bound()?;
            let socket = self.open_machine(end, h, to)?;
            self.machine_connected.store(socket, Ordering::Release);
            self.name_ends(end, route);
            *lock(&self.pair) = end.to_vec();
            return Ok(());
        }
        match self.connection.outcome().state.load(Ordering::SeqCst) {
            1 => return Err(-EALREADY),
            2 => return self.connect_in_progress(h),
            _ => {}
        }
        if !lock(&self.pair).is_empty() {
            return Err(-EISCONN);
        }
        let done = crate::threads::run_blocking(|| crate::hostfs::socket_to_machine(to, false));
        let e = match done {
            Ok(s) => {
                self.connection.adopt(s as ws::SOCKET);
                0
            }
            Err(e) => connect_error(e.raw_os_error().unwrap_or(0)),
        };
        let without_wait = self.without_wait.load(Ordering::Relaxed);
        if without_wait {
            self.connection.outcome().error.store(e, Ordering::SeqCst);
            self.connection.outcome().state.store(2, Ordering::SeqCst);
        } else if e != 0 {
            return Err(e);
        }
        self.name_ends(end, route);
        *lock(&self.pair) = end.to_vec();
        if without_wait {
            return Err(-EINPROGRESS);
        }
        Ok(())
    }

    /// Non-blocking `connect`: Winsock cannot connect without blocking in a fork child, so
    /// the connection runs on a thread and `poll`/`SO_ERROR` look at the result, as on Linux.
    fn connect_in_progress(&self, h: &[u8]) -> Result<(), i64> {
        match self.connection.outcome().state.load(Ordering::SeqCst) {
            1 => return Err(-EALREADY),
            2 if self.connection.outcome().error.load(Ordering::SeqCst) != 0 => {
                self.connection.outcome().state.store(0, Ordering::SeqCst);
                return Err(self.connection.outcome().error.swap(0, Ordering::SeqCst));
            }
            2 => return Err(-EISCONN),
            _ => {}
        }
        self.connection.outcome().state.store(1, Ordering::SeqCst);
        // On the loopback the answer is immediate: no thread, and `poll` finds it right away.
        if on_loopback(h) {
            let e = self.connect_here(h);
            self.connection.outcome().error.store(e, Ordering::SeqCst);
            self.connection.outcome().state.store(2, Ordering::SeqCst);
            return Err(-EINPROGRESS);
        }
        let (family, h) = (self.replaceable(), h.to_vec());
        self.connection.share_outcome();
        self.connection.outcome().state.store(1, Ordering::SeqCst);
        let this = Arc::clone(&self.connection);
        this.connecting.fetch_add(1, Ordering::SeqCst);
        std::thread::spawn(move || {
            let e = connect_error(host_connect(&this, family, &h));
            this.connecting.fetch_sub(1, Ordering::SeqCst);
            this.outcome().error.store(e, Ordering::SeqCst);
            this.outcome().state.store(2, Ordering::SeqCst);
        });
        Err(-EINPROGRESS)
    }

    /// Reading or writing while the background `connect` runs is "try again"; after it failed,
    /// the first call reports why, as on Linux.
    fn unfinished_connect(&self) -> Result<(), i64> {
        match self.connection.outcome().state.load(Ordering::SeqCst) {
            1 => Err(-EAGAIN),
            2 => match self.connection.outcome().error.swap(0, Ordering::SeqCst) {
                0 => Ok(()),
                e => {
                    self.connection.outcome().state.store(0, Ordering::SeqCst);
                    Err(e)
                }
            },
            _ => Ok(()),
        }
    }

    fn wait_connection(&self) -> Result<(), i64> {
        let deadline = self.deadline_tx.load(Ordering::Relaxed);
        self.wait(
            true,
            (deadline != 0).then(|| Duration::from_micros(deadline)),
        )
        // The connect in progress does not restart.
        .map_err(|e| if e == -ERESTART { -EINTR } else { e })
    }

    /// A connect that ends at once (TCP on the loopback), on the calling thread.
    fn connect_here(&self, h: &[u8]) -> i64 {
        let family = self.replaceable();
        connect_error(crate::threads::run_blocking(|| {
            host_connect(&self.connection, family, h)
        }))
    }

    /// Blocking guest socket connect. Winsock's non-blocking connect leaves the
    /// process in a state that knocks down the first connect of a fork child; so the
    /// connection is made blocking, on a thread, while the caller stays alert to signals.
    fn connect_blocking(&self, h: &[u8]) -> Result<(), i64> {
        if self.domain != AF_UNIX && on_loopback(h) {
            return match self.connect_here(h) {
                0 => Ok(()),
                e => Err(e),
            };
        }
        let (family, h) = (self.replaceable(), h.to_vec());
        let this = Arc::clone(&self.connection);
        let (tx, rx) = std::sync::mpsc::channel();
        this.connecting.fetch_add(1, Ordering::SeqCst);
        std::thread::spawn(move || {
            let e = connect_error(host_connect(&this, family, &h));
            this.connecting.fetch_sub(1, Ordering::SeqCst);
            let _ = tx.send(e);
        });
        let deadline = self.deadline_tx.load(Ordering::Relaxed);
        let start = Instant::now();
        loop {
            // Outside the gate: a fork by another thread does not wait for the connect.
            let answer = crate::threads::run_blocking(|| rx.recv_timeout(Duration::from_millis(5)));
            match answer {
                Ok(0) => return Ok(()),
                Ok(e) => return Err(e),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err(-ECONNABORTED),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
            // A local connect is immediate on Linux and signals do not cut it: reporting EINTR
            // for one that then succeeds would leave it without the introduction. Only a
            // connect really stuck gives way.
            if signals::delivery()
                && (self.domain != AF_UNIX || start.elapsed() >= Duration::from_secs(1))
            {
                return Err(-EINTR);
            }
            if deadline != 0 && start.elapsed() >= Duration::from_micros(deadline) {
                return Err(-EINPROGRESS);
            }
        }
    }

    /// An AF_UNIX datagram without bind needs a port to receive a reply.
    fn ensure_port(&self) -> Result<(), i64> {
        if self.name_host().is_err() {
            self.link_host(&loopback(0))?;
        }
        self.register_port()
    }

    fn send_to(&self, data: &[u8], destination: Option<&[u8]>) -> Result<usize, i64> {
        let n = data.len().min(i32::MAX as usize) as i32;
        let mut fail = 0;
        // A connected socket takes no address.
        let machine = match destination {
            Some(h) => self.machine_to(h),
            None => self.machine_connected(),
        };
        let destination = destination.filter(|_| machine.is_none());
        let mut host = || {
            let outer = self.outer().filter(|_| match destination {
                Some(h) => lock(&self.outer_peers).contains(h),
                None => self.outer_connected.load(Ordering::Relaxed),
            });
            let out = machine.or(outer).unwrap_or(self.s());
            // SAFETY: valid slice and address.
            let r = unsafe {
                match destination {
                    Some(h) => {
                        ws::sendto(out, data.as_ptr(), n, 0, h.as_ptr().cast(), h.len() as i32)
                    }
                    None => ws::send(out, data.as_ptr(), n, 0),
                }
            };
            if r < 0 {
                // SAFETY: no preconditions.
                fail = unsafe { ws::WSAGetLastError() };
            }
            r as isize
        };
        let r = match self.channel() {
            Some((c, side)) if self.kind != SOCK_DGRAM => scm_rights::send(c, side, host),
            _ if self.kind == SOCK_DGRAM && self.domain == AF_UNIX => {
                let to = match destination {
                    Some(h) => port_of(h),
                    None => self.name_pair_host().map_or(0, |h| port_of(&h)),
                };
                scm_rights::send_datagram(self.port(), to, data, host)
            }
            _ => host(),
        };
        if r >= 0 {
            // Windows AF_UNIX accepts the first send to a peer that has already closed; an
            // empty send right after reports the broken connection. Linux answers EPIPE on the first.
            if self.domain == AF_UNIX && self.kind != SOCK_DGRAM {
                // A full buffer makes this probe answer "try again": the peer is there.
                // SAFETY: zero-byte send; the error is read right after it.
                let broken = unsafe {
                    ws::send(self.s(), data.as_ptr(), 0, 0) < 0
                        && ws::WSAGetLastError() != ws::WSAEWOULDBLOCK
                };
                if broken {
                    if let Some((c, side)) = self.channel() {
                        scm_rights::not_sent(c, side, r as usize);
                    }
                    return Err(-EPIPE);
                }
            }
            return Ok(r as usize);
        }
        // Writing to a peer that has already closed is EPIPE on Linux; on TCP, the RST still shows up once
        // as ECONNRESET.
        Err(match translate(fail) {
            e if e == -ECONNABORTED => -EPIPE,
            // A stream that never connected: Linux says broken pipe on write.
            e if e == -ENOTCONN && self.kind == SOCK_STREAM => -EPIPE,
            e if e == -ECONNRESET
                && (self.domain == AF_UNIX || self.over_unix.load(Ordering::Relaxed)) =>
            {
                -EPIPE
            }
            // Windows AF_UNIX may answer "try again" to a peer that has already closed.
            e if e == -EAGAIN
                && self.kind != SOCK_DGRAM
                && self.probe(ws::POLLWRNORM, 0) & ws::POLLHUP != 0 =>
            {
                -EPIPE
            }
            e => e,
        })
    }

    /// Stream: sends everything (or what fits, without blocking).
    fn send_everything(&self, data: &[u8], flags: u32) -> Result<usize, i64> {
        let mut done = 0;
        loop {
            let sent = self.blocking(true, flags, || {
                self.unfinished_connect()?;
                self.send_to(&data[done..], None)
            });
            match sent {
                Ok(n) => done += n,
                Err(e) if done == 0 => return Err(e),
                Err(_) => return Ok(done),
            }
            if done >= data.len() {
                return Ok(done);
            }
        }
    }

    fn send_uncounted(
        &self,
        data: &[u8],
        flags: u32,
        destination: Option<&[u8]>,
    ) -> Result<usize, i64> {
        if self.domain == AF_NETLINK {
            let mut pid = self.pid_nl.load(Ordering::Relaxed);
            if pid == 0 {
                pid = tree::my();
                self.pid_nl.store(pid, Ordering::Relaxed);
            }
            lock(&self.queue_nl).extend(if self.protocol == netlink::NETLINK_SOCK_DIAG {
                netlink::diag(data, pid)
            } else {
                netlink::reply(data, pid)
            });
            return Ok(data.len());
        }
        if self.is_icmp() {
            return self.icmp_send(data, destination);
        }
        if self.protocol == sctp::IPPROTO_SCTP {
            let _space = self.port_space();
            return self.sctp_send(data, flags, destination);
        }
        match self.kind {
            SOCK_STREAM => self.send_everything(data, flags),
            SOCK_SEQPACKET => {
                if data.len() >= MAX_DATAGRAM * 16 {
                    return Err(-EMSGSIZE);
                }
                let mut m = (data.len() as u32).to_le_bytes().to_vec();
                m.extend_from_slice(data);
                self.send_everything(&m, flags)?;
                Ok(data.len())
            }
            _ => {
                let to = destination.map(|d| self.destination(d)).transpose()?;
                if let (Some(end), Some((h, route))) = (destination, &to) {
                    if let Some(at) = self.machine_at(end, *route)? {
                        self.ensure_bound()?;
                        self.open_machine(end, h, &at)?;
                    } else {
                        self.name_machine(end, h, *route)?;
                    }
                }
                let dns = match &to {
                    Some((_, route)) => *route == Route::Dns,
                    None => self.connected_to_dns(),
                };
                if dns {
                    return self.ask_dns(data);
                }
                if let Some((_, route)) = &to {
                    self.record_source(*route)?;
                }
                let h = to.map(|(h, _)| h);
                if self.domain == AF_UNIX {
                    self.ensure_port()?;
                }
                self.blocking(true, flags, || self.send_to(data, h.as_deref()))
            }
        }
    }

    /// A host read: (bytes, source address).
    fn receive(&self, buf: &mut [u8], flags: i32) -> Result<(usize, Vec<u8>), i64> {
        let mut h = vec![0u8; 128];
        let mut hn = h.len() as i32;
        let n = buf.len().min(i32::MAX as usize) as i32;
        let mut fail = 0;
        let mut host = |n: i32| {
            // SAFETY: buffers of the given sizes.
            let r = unsafe {
                if self.kind == SOCK_DGRAM {
                    let first = self
                        .machine_connected()
                        .or_else(|| {
                            self.outer()
                                .filter(|_| self.outer_connected.load(Ordering::Relaxed))
                        })
                        .unwrap_or(self.s());
                    let mut r = ws::recvfrom(
                        first,
                        buf.as_mut_ptr(),
                        n,
                        flags,
                        h.as_mut_ptr().cast(),
                        &mut hn,
                    );
                    if r < 0
                        && ws::WSAGetLastError() == ws::WSAEWOULDBLOCK
                        && let Some(o) = self.outer()
                    {
                        hn = h.len() as i32;
                        r = ws::recvfrom(
                            o,
                            buf.as_mut_ptr(),
                            n,
                            flags,
                            h.as_mut_ptr().cast(),
                            &mut hn,
                        );
                        if r >= 0 {
                            lock(&self.outer_peers).insert(h[..hn as usize].to_vec());
                        }
                    }
                    // Then whichever program of the machine has answered.
                    if r < 0 && ws::WSAGetLastError() == ws::WSAEWOULDBLOCK {
                        for socket in lock(&self.machines).iter().filter_map(|m| m.socket) {
                            hn = h.len() as i32;
                            r = ws::recvfrom(
                                socket,
                                buf.as_mut_ptr(),
                                n,
                                flags,
                                h.as_mut_ptr().cast(),
                                &mut hn,
                            );
                            if r >= 0 || ws::WSAGetLastError() != ws::WSAEWOULDBLOCK {
                                break;
                            }
                        }
                    }
                    r
                } else {
                    hn = 0;
                    ws::recv(self.s(), buf.as_mut_ptr(), n, flags)
                }
            };
            if r < 0 {
                // SAFETY: no preconditions.
                fail = unsafe { ws::WSAGetLastError() };
            }
            r as isize
        };
        let r = match self.channel() {
            Some((c, side)) if self.kind != SOCK_DGRAM => {
                let peeking = flags & ws::MSG_PEEK != 0;
                scm_rights::receive(c, side, n as usize, peeking, |t| host(t as i32))
            }
            _ => host(n),
        };
        if r < 0 {
            return match translate(fail) {
                // After shutdown(SHUT_RD), Linux returns end of file.
                e if e == -EPIPE => Ok((0, Vec::new())),
                // The host repeats it at every read, Linux says it once.
                e if (e == -ECONNRESET || e == -ECONNABORTED)
                    && let Some((c, side)) = self.connected_channel() =>
                {
                    match scm_rights::tell(c, side) {
                        true => Err(-ECONNRESET),
                        false => Ok((0, Vec::new())),
                    }
                }
                e => Err(e),
            };
        }
        if r == 0 && n > 0 && self.take_reset(true) {
            return Err(-ECONNRESET);
        }
        h.truncate(hn as usize);
        if self.kind == SOCK_DGRAM && self.domain == AF_UNIX {
            scm_rights::arrived_datagram(
                flags & ws::MSG_PEEK != 0,
                self.port(),
                port_of(&h),
                &buf[..(r as usize).min(buf.len())],
            );
        }
        Ok((r as usize, h))
    }

    fn exact(&self, buf: &mut [u8], flags: u32) -> Result<bool, i64> {
        let mut done = 0;
        while done < buf.len() {
            // The message has already started: the rest is on its way.
            let flags = if done == 0 { flags } else { 0 };
            let (n, _) = self.blocking(false, flags, || self.receive(&mut buf[done..], 0))?;
            if n == 0 {
                return Ok(false);
            }
            done += n;
        }
        Ok(true)
    }

    fn recv_uncounted(&self, buf: &mut [u8], flags: u32) -> Result<(usize, usize, Address), i64> {
        if self.domain == AF_NETLINK {
            return self.receive_netlink(buf, flags);
        }
        let peek = if flags & MSG_PEEK != 0 {
            ws::MSG_PEEK
        } else {
            0
        };
        if self.is_icmp() {
            return self.icmp_recv(buf, flags);
        }
        if self.protocol == sctp::IPPROTO_SCTP {
            return self.sctp_recv(buf, flags, peek != 0);
        }
        match self.kind {
            SOCK_STREAM => {
                if buf.is_empty() {
                    return Ok((0, 0, Vec::new()));
                }
                let mut done = 0;
                loop {
                    let got = self.blocking(false, flags, || {
                        self.unfinished_connect()?;
                        self.receive(&mut buf[done..], peek)
                    });
                    match got {
                        Ok((0, _)) => break,
                        Ok((n, _)) => done += n,
                        Err(e) if done == 0 => return Err(e),
                        Err(_) => break,
                    }
                    // A read does not cross a descriptor delivery.
                    if flags & MSG_WAITALL == 0
                        || peek != 0
                        || done == buf.len()
                        || scm_rights::reached()
                        || self
                            .channel()
                            .is_some_and(|(c, side)| scm_rights::another_sender(c, side))
                    {
                        break;
                    }
                }
                Ok((done, done, Vec::new()))
            }
            SOCK_SEQPACKET => {
                // Unlike a stream, before the messages that wait.
                if self.take_reset(false) {
                    return Err(-ECONNRESET);
                }
                let mut retained = lock(&self.retained);
                let msg = match retained.take() {
                    Some((m, who)) => {
                        scm_rights::came_from(who);
                        m
                    }
                    None => {
                        let mut t = [0u8; 4];
                        if !self.exact(&mut t, flags)? {
                            return Ok((0, 0, Vec::new()));
                        }
                        let mut m = vec![0u8; u32::from_le_bytes(t) as usize];
                        // Said before the message leaves the host: a process killed in between
                        // still holds it unread for its peer.
                        if peek != 0
                            && let Some((c, side)) = self.connected_channel()
                        {
                            scm_rights::peeked(c, side, true);
                        }
                        self.exact(&mut m, 0)?;
                        m
                    }
                };
                let n = msg.len().min(buf.len());
                buf[..n].copy_from_slice(&msg[..n]);
                let total = msg.len();
                if let Some((c, side)) = self.connected_channel() {
                    scm_rights::peeked(c, side, peek != 0);
                }
                if peek != 0 {
                    *retained = Some((msg, scm_rights::found_sender()));
                }
                Ok((n, total, Vec::new()))
            }
            _ => {
                let mut everything = vec![0u8; MAX_DATAGRAM];
                let (total, h) =
                    self.blocking(false, flags, || self.receive(&mut everything, peek))?;
                let n = total.min(buf.len());
                buf[..n].copy_from_slice(&everything[..n]);
                Ok((n, total, self.origin(h)))
            }
        }
    }

    fn receive_netlink(&self, buf: &mut [u8], flags: u32) -> Result<(usize, usize, Address), i64> {
        loop {
            {
                let mut queue = lock(&self.queue_nl);
                if let Some(m) = queue.front() {
                    let (n, total) = (m.len().min(buf.len()), m.len());
                    buf[..n].copy_from_slice(&m[..n]);
                    if flags & MSG_PEEK == 0 {
                        queue.pop_front();
                    }
                    return Ok((n, total, netlink::address(0)));
                }
            }
            if flags & MSG_DONTWAIT != 0 || self.without_wait.load(Ordering::Relaxed) {
                return Err(-EAGAIN);
            }
            if signals::delivery() {
                return Err(-ERESTART);
            }
            crate::threads::run_blocking(|| std::thread::sleep(Duration::from_millis(1)));
        }
    }

    pub fn shutdown(&self, como: u64) -> Result<(), i64> {
        if como > 2 {
            return Err(-EINVAL);
        }
        // Before the other end sees it.
        if let Some((c, side)) = self.connected_channel() {
            scm_rights::shut(c, side, como as u32);
        }
        // SAFETY: SD_RECEIVE, SD_SEND and SD_BOTH have the Linux values.
        if unsafe { ws::shutdown(self.s(), como as i32) } != 0 {
            return Err(error());
        }
        if como != 0 {
            self.shut_write.store(true, Ordering::Relaxed);
            if self.kind == SOCK_STREAM && !table::unread(self.s()).1 {
                self.closed_first.store(true, Ordering::Relaxed);
            }
        }
        // SHUT_RD or SHUT_RDWR.
        if como != 1 {
            self.shut_read.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    pub fn name(&self) -> Result<Address, i64> {
        if let Some(listener) = self.sctp_listener() {
            return listener.name();
        }
        if self.is_icmp() {
            return Ok(self.icmp_name());
        }
        if self.domain == AF_NETLINK {
            return Ok(netlink::address(self.pid_nl.load(Ordering::Relaxed)));
        }
        if self.domain == AF_UNIX {
            return Ok(unix_of(&lock(&self.local)));
        }
        {
            // Set when what the guest sees is not what the host has.
            let local = lock(&self.local);
            if !local.is_empty() {
                return Ok(local.clone());
            }
        }
        match self.name_host() {
            Ok(h) => Ok(from_host(h, self.kind == SOCK_DGRAM)),
            // No bind: Linux returns the zeroed address.
            Err(e) if e == -EINVAL => {
                let mut z = vec![0u8; if self.domain == AF_INET6 { 28 } else { 16 }];
                z[..2].copy_from_slice(&self.domain.to_le_bytes());
                Ok(z)
            }
            Err(e) => Err(e),
        }
    }

    fn name_pair_host(&self) -> Result<Vec<u8>, i64> {
        let mut h = vec![0u8; 128];
        let mut n = h.len() as i32;
        // SAFETY: buffer of `n` bytes.
        if unsafe { ws::getpeername(self.s(), h.as_mut_ptr().cast(), &mut n) } != 0 {
            return Err(error());
        }
        h.truncate(n as usize);
        Ok(h)
    }

    pub fn name_pair(&self) -> Result<Address, i64> {
        if self.connected_to_dns() || self.is_icmp() && !lock(&self.pair).is_empty() {
            return Ok(lock(&self.pair).clone());
        }
        let h = self.name_pair_host()?;
        if self.domain == AF_UNIX {
            return Ok(unix_of(&lock(&self.pair)));
        }
        {
            let pair = lock(&self.pair);
            if !pair.is_empty() {
                return Ok(pair.clone());
            }
        }
        Ok(from_host(h, self.kind == SOCK_DGRAM))
    }

    pub fn is_icmp(&self) -> bool {
        matches!(self.protocol, icmp::IPPROTO_ICMP | icmp::IPPROTO_ICMPV6)
            && matches!(self.domain, AF_INET | AF_INET6)
    }

    /// The cmsg with the time to live of the datagram just read, if asked for: level, type
    /// and value.
    pub fn ttl_cmsg(&self) -> Option<(u32, u32, u32)> {
        let ttl = self.is_icmp().then(icmp::received_ttl).flatten()?;
        let stored = lock(&self.stored);
        let on = |key| stored.get(&key).is_some_and(|v| v.iter().any(|&b| b != 0));
        if self.domain == AF_INET6 {
            // IPV6_RECVHOPLIMIT asks, IPV6_HOPLIMIT answers; the older option of RFC 2292
            // answers with its own number.
            if on((41, 51)) {
                Some((41, 52, u32::from(ttl)))
            } else {
                on((41, 8)).then_some((41, 8, u32::from(ttl)))
            }
        } else {
            // IP_RECVTTL asks, IP_TTL answers.
            on((0, 12)).then_some((0, 2, u32::from(ttl)))
        }
    }

    /// Whether a read gets the credentials of who sent it (`SO_PASSCRED`), and which:
    /// pid, uid and gid.
    pub fn sender_credentials(&self) -> Option<[u32; 3]> {
        if self.domain != AF_UNIX {
            return None;
        }
        match self.channel() {
            Some((c, side)) => {
                scm_rights::asks_senders(c, side).then(|| scm_rights::sender().ucred())
            }
            None => self.stored_on(1, 16).then(|| [self.pair_pid(), 0, 0]),
        }
    }

    /// Pid of the other side of an AF_UNIX stream (SO_PEERCRED): 0 if it is in a container
    /// whose processes this one does not see.
    pub fn pair_pid(&self) -> u32 {
        match self.peer_host_pid() {
            0 => tree::my(),
            pid => tree::virt(pid),
        }
    }

    fn peer_host_pid(&self) -> u32 {
        let (mut pid, mut n) = (0u32, 0u32);
        // SAFETY: SIO_AF_UNIX_GETPEERPID returns a ULONG.
        let r = unsafe {
            ws::WSAIoctl(
                self.s(),
                ws::SIO_AF_UNIX_GETPEERPID,
                std::ptr::null(),
                0,
                (&raw mut pid).cast(),
                4,
                &mut n,
                std::ptr::null_mut(),
                None,
            )
        };
        if r == 0 { pid } else { 0 }
    }

    fn name_of_peer_host(&self) -> Option<Vec<u8>> {
        let mut h = vec![0u8; 16];
        let mut n = h.len() as i32;
        // SAFETY: the buffer and its length.
        let r = unsafe { ws::getpeername(self.s(), h.as_mut_ptr().cast(), &mut n) };
        (r == 0).then_some(h)
    }

    /// The container that receives what is sent now (to `destination`, if it names one).
    pub fn peer_root(&self, destination: Option<&[u8]>) -> u32 {
        let root = match (self.kind, self.channel()) {
            (SOCK_DGRAM, _) => match destination {
                Some(d) => self.destination(d).ok().map(|(h, _)| port_of(&h)),
                None => self.name_of_peer_host().map(|h| port_of(&h)),
            }
            .and_then(scm_rights::port_root),
            (_, Some((c, side))) => Some(scm_rights::peer_root(c, side)),
            _ => None,
        };
        root.filter(|&r| r != 0).unwrap_or_else(tree::root)
    }

    /// Bytes a read delivers without waiting (FIONREAD).
    pub fn available(&self) -> Result<u32, i64> {
        if self.domain == AF_NETLINK {
            return Ok(lock(&self.queue_nl).front().map_or(0, |m| m.len() as u32));
        }
        if let Some((m, _)) = lock(&self.retained).as_ref() {
            return Ok(m.len() as u32);
        }
        let mut n = 0u32;
        // SAFETY: output u_long.
        if unsafe { ws::ioctlsocket(self.s(), ws::FIONREAD, &mut n) } != 0 {
            return Err(error());
        }
        Ok(n)
    }

    pub fn setsockopt(&self, level: u32, name: u32, value: &[u8]) -> Result<(), i64> {
        // SOL_NETLINK (groups, extended ACKs...): accepted, with no events to deliver.
        if self.domain == AF_NETLINK && level == 270 {
            return Ok(());
        }
        if self.protocol == sctp::IPPROTO_SCTP && level == sctp::IPPROTO_SCTP {
            return self.sctp_setsockopt(name, value);
        }
        // Filters, time to live and the like: what an ICMP socket is told stays in the loader.
        if self.is_icmp() && !matches!((level, name), (1, 20 | 21)) {
            lock(&self.stored).insert((level, name), value.to_vec());
            return Ok(());
        }
        let whole = || {
            value
                .get(..4)
                .map(|b| i32::from_le_bytes(b.try_into().expect("4 bytes")))
                .ok_or(-EINVAL)
        };
        match (level, name) {
            // SO_RCVTIMEO and SO_SNDTIMEO: struct timeval.
            (1, 20 | 21) => {
                let v = value.get(..16).ok_or(-EINVAL)?;
                let s = u64::from_le_bytes(v[..8].try_into().expect("8 bytes"));
                let us = u64::from_le_bytes(v[8..].try_into().expect("8 bytes"));
                let target = if name == 20 {
                    &self.deadline_rx
                } else {
                    &self.deadline_tx
                };
                target.store(
                    s.saturating_mul(1_000_000).saturating_add(us),
                    Ordering::Relaxed,
                );
                return Ok(());
            }
            // SO_LINGER: two ints on Linux, two shorts on Windows.
            (1, 13) => {
                let v = value.get(..8).ok_or(-EINVAL)?;
                let l = [v[0], v[1], v[4], v[5]];
                return self.host_option(ws::SOL_SOCKET, ws::SO_LINGER, &l);
            }
            _ => {}
        }
        if so_stored(level, name) {
            lock(&self.stored).insert((level, name), value.to_vec());
            if matches!((level, name), (1, 2 | 15))
                && self.map_ports()
                && self.held.load(Ordering::Relaxed) != 0
            {
                binds::options(
                    &crate::ports::bind_namespace(),
                    self.ino,
                    self.stored_on(1, 2),
                    self.stored_on(1, 15),
                );
            }
            // SO_PASSCRED: the end is what asks, whoever else has it open.
            if (level, name) == (1, 16)
                && let Some((c, side)) = self.channel()
            {
                scm_rights::ask_senders(c, side, self.stored_on(1, 16));
            }
            return Ok(());
        }
        let (n, o) = option(level, name).ok_or(-ENOPROTOOPT)?;
        // The Linux size is an int; multicast options take the whole struct.
        let direct = matches!((level, name), (0, 35 | 36 | 32));
        let v = if direct {
            value.to_vec()
        } else if value.len() >= 4 {
            whole()?.to_le_bytes().to_vec()
        } else {
            u32::from(*value.first().ok_or(-EINVAL)?)
                .to_le_bytes()
                .to_vec()
        };
        self.host_option(n, o, &v)
    }

    pub fn getsockopt(&self, level: u32, name: u32) -> Result<Vec<u8>, i64> {
        let int = |v: u32| Ok(v.to_le_bytes().to_vec());
        if self.protocol == sctp::IPPROTO_SCTP && level == sctp::IPPROTO_SCTP {
            return self.sctp_getsockopt(name, &[]);
        }
        match (level, name) {
            (1, 3) => return int(self.kind),
            (1, 4) => {
                if self.connection.outcome().state.load(Ordering::SeqCst) == 2 {
                    let e = self.connection.outcome().error.swap(0, Ordering::SeqCst);
                    if e != 0 {
                        self.connection.outcome().state.store(0, Ordering::SeqCst);
                        return int((-e) as u32);
                    }
                }
                return int((-self.error_pending()) as u32);
            }
            (1, 30) => return int(u32::from(self.listening.load(Ordering::Relaxed))),
            (1, 38) => return int(self.protocol),
            (1, 39) => return int(u32::from(self.domain)),
            (1, 16) if let Some((c, side)) = self.channel() => {
                return int(u32::from(scm_rights::asks_senders(c, side)));
            }
            // SO_PEERCRED: pid, uid, gid.
            (1, 17) if self.domain == AF_UNIX => {
                let (uid, gid) = self
                    .channel()
                    .and_then(|(c, side)| scm_rights::peer_creds(c, side))
                    .unwrap_or_else(|| (crate::cred::euid(), crate::cred::egid()));
                let mut v = self.pair_pid().to_le_bytes().to_vec();
                v.extend(uid.to_le_bytes());
                v.extend(gid.to_le_bytes());
                return Ok(v);
            }
            (1, 20 | 21) => {
                let us = if name == 20 {
                    &self.deadline_rx
                } else {
                    &self.deadline_tx
                }
                .load(Ordering::Relaxed);
                let mut v = (us / 1_000_000).to_le_bytes().to_vec();
                v.extend_from_slice(&(us % 1_000_000).to_le_bytes());
                return Ok(v);
            }
            _ => {}
        }
        if let Some(v) = self
            .is_icmp()
            .then(|| lock(&self.stored).get(&(level, name)).cloned())
            .flatten()
        {
            return Ok(v);
        }
        if so_stored(level, name) {
            return Ok(lock(&self.stored)
                .get(&(level, name))
                .cloned()
                .unwrap_or_else(|| vec![0; 4]));
        }
        let (n, o) = option(level, name).ok_or(-ENOPROTOOPT)?;
        if self.over_unix.load(Ordering::Relaxed) {
            return Ok(self.option_beside(n, o));
        }
        let mut v = [0u8; 16];
        let mut len = 16;
        // SAFETY: buffer of `len` bytes.
        if unsafe { ws::getsockopt(self.s(), n, o, v.as_mut_ptr(), &mut len) } != 0 {
            return Err(error());
        }
        let mut v = v[..len as usize].to_vec();
        // Windows boolean options come with one byte.
        v.resize(v.len().max(4), 0);
        Ok(v)
    }
}

/// Port of a host sockaddr_in.
fn name_of(s: ws::SOCKET) -> Result<Vec<u8>, i64> {
    let mut h = vec![0u8; 128];
    let mut n = h.len() as i32;
    // SAFETY: buffer of `n` bytes.
    if unsafe { ws::getsockname(s, h.as_mut_ptr().cast(), &mut n) } != 0 {
        return Err(error());
    }
    h.truncate(n as usize);
    Ok(h)
}

fn port_of(h: &[u8]) -> u16 {
    h.get(2..4).map_or(0, |p| u16::from_be_bytes([p[0], p[1]]))
}

/// Exclusive file that vanishes when the last handle closes, even if the process dies.
fn take_ownership(path: &std::path::Path) -> Result<std::fs::File, i64> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(path)
        .map_err(|_| -EADDRINUSE)
}

/// Linux options with no effect on Windows (port reuse, cork, priority...).
fn so_stored(level: u32, name: u32) -> bool {
    matches!(
        (level, name),
        (1, 2 | 12 | 15 | 16 | 18 | 25 | 36) | (6, 3 | 9 | 12 | 18) | (0, 8 | 11) | (41, 49 | 67)
    )
}

/// Linux (level, option) to Winsock.
fn option(level: u32, name: u32) -> Option<(i32, i32)> {
    let (n, o) = match (level, name) {
        (1, 6) => (ws::SOL_SOCKET, ws::SO_BROADCAST),
        (1, 7) => (ws::SOL_SOCKET, ws::SO_SNDBUF),
        (1, 8) => (ws::SOL_SOCKET, ws::SO_RCVBUF),
        (1, 9) => (ws::SOL_SOCKET, ws::SO_KEEPALIVE),
        (1, 10) => (ws::SOL_SOCKET, ws::SO_OOBINLINE),
        (0, 1) => (ws::IPPROTO_IP, ws::IP_TOS),
        (0, 2) => (ws::IPPROTO_IP, ws::IP_TTL),
        (0, 32) => (ws::IPPROTO_IP, ws::IP_MULTICAST_IF),
        (0, 33) => (ws::IPPROTO_IP, ws::IP_MULTICAST_TTL),
        (0, 34) => (ws::IPPROTO_IP, ws::IP_MULTICAST_LOOP),
        (0, 35) => (ws::IPPROTO_IP, ws::IP_ADD_MEMBERSHIP),
        (0, 36) => (ws::IPPROTO_IP, ws::IP_DROP_MEMBERSHIP),
        (6, 1) => (ws::IPPROTO_TCP, ws::TCP_NODELAY),
        (6, 4) => (ws::IPPROTO_TCP, ws::TCP_KEEPIDLE),
        (6, 5) => (ws::IPPROTO_TCP, ws::TCP_KEEPINTVL),
        (6, 6) => (ws::IPPROTO_TCP, ws::TCP_KEEPCNT),
        (41, 16) => (ws::IPPROTO_IPV6, ws::IPV6_UNICAST_HOPS),
        (41, 26) => (ws::IPPROTO_IPV6, ws::IPV6_V6ONLY),
        _ => return None,
    };
    Some((n, o))
}

/// The AFD events that answer "can it be read" and "can it be written".
fn asked(read: bool, write: bool) -> u32 {
    // The end of the connection is always asked for, as `WSAPoll` does.
    let mut events = afd::DISCONNECT | afd::ABORT | afd::CONNECT_FAIL | afd::LOCAL_CLOSE;
    if read {
        events |= afd::RECEIVE | afd::ACCEPT;
    }
    if write {
        events |= afd::SEND;
    }
    events
}

/// The same answers `WSAPoll` gives for these events.
fn answers(seen: u32, read: bool, write: bool) -> i16 {
    let failed = seen & (afd::ABORT | afd::CONNECT_FAIL) != 0;
    let mut r = 0;
    if read && seen & (afd::RECEIVE | afd::ACCEPT) != 0 {
        r |= ws::POLLRDNORM;
    }
    if write && (seen & afd::SEND != 0 || failed) {
        r |= ws::POLLWRNORM;
    }
    if failed {
        r |= ws::POLLERR | ws::POLLHUP;
    }
    if seen & afd::DISCONNECT != 0 {
        r |= ws::POLLHUP;
    }
    if seen & afd::LOCAL_CLOSE != 0 {
        r |= ws::POLLNVAL;
    }
    r
}
