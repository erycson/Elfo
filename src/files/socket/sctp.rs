//! SCTP, which Windows lacks, over TCP on the loopback: every message goes after a header with
//! its size, stream and payload protocol, so boundaries and `sctp_sndrcvinfo` arrive as sent.
//!
//! A one-to-one socket (`SOCK_STREAM`) is one such connection. A one-to-many socket
//! (`SOCK_SEQPACKET`) keeps a listener and a connection per association; a thread copies what
//! they receive, with the peer's address, into the connection the guest reads and polls.
//!
//! A forked child shares such a socket. The connections of the associations are listed in
//! memory that both see, with a handle for each process: whoever makes one gives it to the
//! others, and each message is read by one of them.

use super::multihoming::{self, Link};
use super::{Address, SOCK_SEQPACKET, SOCK_STREAM, Socket, guest_address, lock, port_of};
use crate::sys::errno::*;
use std::cell::Cell;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::os::windows::io::IntoRawSocket;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Networking::WinSock as ws;
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThreadId, OpenProcess, OpenThread, PROCESS_DUP_HANDLE,
    THREAD_QUERY_LIMITED_INFORMATION,
};

pub const IPPROTO_SCTP: u32 = 132;
const SOL_SCTP: u32 = 132;

// Socket options of <linux/sctp.h>.
const INITMSG: u32 = 2;
const NODELAY: u32 = 3;
const SET_PEER_PRIMARY_ADDR: u32 = 5;
const PRIMARY_ADDR: u32 = 6;
const PEER_ADDR_PARAMS: u32 = 9;
const EVENTS: u32 = 11;
const STATUS: u32 = 14;
const GET_PEER_ADDR_INFO: u32 = 15;
const RECVRCVINFO: u32 = 32;
const BINDX_ADD: u32 = 100;
const BINDX_REM: u32 = 101;
const GET_PEER_ADDRS: u32 = 108;
const GET_LOCAL_ADDRS: u32 = 109;
const CONNECTX: u32 = 110;
const EVENT: u32 = 127;

pub const MSG_EOR: u32 = 0x80;
pub const MSG_NOTIFICATION: u32 = 0x8000;
/// `sinfo_flags`.
const ABORT: u16 = 4;
const EOF: u16 = 0x200;

const ASSOC_CHANGE: u16 = 0x8001;
const PEER_ADDR_CHANGE: u16 = 0x8002;
const COMM_UP: u16 = 0;
const SHUTDOWN_COMP: u16 = 3;

/// The header of a message: length, stream, flags, payload protocol.
const HEADER: usize = 12;
const NOTIFICATION: u16 = 0x8000;
const LIMIT: usize = 1 << 20;

/// What `sendmsg` says about a message.
#[derive(Clone, Copy, Default)]
pub struct Sending {
    pub stream: u16,
    pub flags: u16,
    pub ppid: u32,
    pub assoc: u32,
}

/// What `recvmsg` tells about the last read.
#[derive(Clone, Copy)]
pub struct Received {
    /// The read reached the end of the message.
    pub end: bool,
    pub notification: bool,
    pub stream: u16,
    pub flags: u16,
    pub ppid: u32,
    pub assoc: u32,
    /// `sctp_data_io_event`: an `SCTP_SNDRCV` control message.
    pub sndrcv: bool,
    /// `SCTP_RECVRCVINFO`: an `SCTP_RCVINFO` one.
    pub rcvinfo: bool,
}

thread_local! {
    static SENDING: Cell<Sending> = const { Cell::new(Sending { stream: 0, flags: 0, ppid: 0, assoc: 0 }) };
    static RECEIVED: Cell<Option<Received>> = const { Cell::new(None) };
}

/// For the next `send` of this thread.
pub fn sending(info: Sending) {
    SENDING.with(|s| s.set(info));
}

/// Of the last `recv` of this thread, once.
pub fn received() -> Option<Received> {
    RECEIVED.with(Cell::take)
}

struct Message {
    data: Vec<u8>,
    at: usize,
    stream: u16,
    flags: u16,
    ppid: u32,
    assoc: u32,
    from: Address,
}

#[derive(Default)]
pub(super) struct State {
    /// A message not yet read to the end.
    pending: Mutex<Option<Message>>,
    hub: OnceLock<Arc<Hub>>,
    /// The addresses `bind` and `sctp_bindx` were given.
    bound: Mutex<Vec<Address>>,
    /// The real ports of a one-to-one connection, this end's and the peer's.
    ends: Mutex<Option<(u16, u16)>>,
    /// The association of a one-to-one socket.
    connection: Mutex<Option<Arc<Connection>>>,
}

/// A one-to-one association as the thread that watches its addresses sees it.
pub(super) struct Connection {
    link: Link,
    /// The socket, 0 once closed. Held while a message is written.
    wire: Mutex<ws::SOCKET>,
}

/// The connections of the process, and the process whose thread watches them.
static WATCHED: Mutex<Vec<Weak<Connection>>> = Mutex::new(Vec::new());
static WATCHER: AtomicU32 = AtomicU32::new(0);

/// How often the addresses of the associations are looked at.
const WATCH: std::time::Duration = std::time::Duration::from_millis(200);

fn watch(connection: &Arc<Connection>) {
    let mut watched = lock(&WATCHED);
    watched.retain(|c| c.strong_count() > 0);
    watched.push(Arc::downgrade(connection));
    let me = std::process::id();
    if WATCHER.swap(me, Ordering::SeqCst) == me {
        return;
    }
    std::thread::spawn(|| {
        loop {
            std::thread::sleep(WATCH);
            let all: Vec<Arc<Connection>> =
                lock(&WATCHED).iter().filter_map(Weak::upgrade).collect();
            for c in all {
                // A connection a message is being written to waits for the next look.
                let Ok(wire) = c.wire.try_lock() else {
                    continue;
                };
                for change in c.link.changes() {
                    let mut message = header(change.len(), 0, NOTIFICATION, 0);
                    message.extend_from_slice(&change);
                    send_whole(*wire, &message);
                }
            }
        }
    });
}

/// All of `data` to the open socket `s`, or nothing more after an error.
fn send_whole(s: ws::SOCKET, data: &[u8]) {
    let mut done = 0;
    while s != 0 && done < data.len() {
        let rest = &data[done..];
        // SAFETY: buffer of the given length.
        let n = unsafe { ws::send(s, rest.as_ptr(), rest.len() as i32, 0) };
        if n >= 0 {
            done += n as usize;
            continue;
        }
        // SAFETY: no preconditions.
        if unsafe { ws::WSAGetLastError() } != ws::WSAEWOULDBLOCK {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// `struct sctp_paddr_change` from the message of the wire, for a socket of `domain` whose
/// peer is on `port`.
fn path_change(wire: &[u8], domain: u16, port: u16, assoc: u32) -> Vec<u8> {
    let Some(wire) = wire.get(..20) else {
        return Vec::new();
    };
    let octets: [u8; 16] = wire[..16].try_into().expect("16 bytes");
    let ip = Ipv6Addr::from(octets).to_canonical();
    let mut n = PEER_ADDR_CHANGE.to_le_bytes().to_vec();
    n.extend_from_slice(&0u16.to_le_bytes());
    n.extend_from_slice(&148u32.to_le_bytes());
    n.extend_from_slice(&storage(&guest_address(domain, ip, port)));
    // `spc_state` and `spc_error`.
    n.extend_from_slice(&wire[16..]);
    n.extend_from_slice(&0u32.to_le_bytes());
    n.extend_from_slice(&assoc.to_le_bytes());
    n
}

/// The `struct sockaddr`s packed one after the other in `value`.
fn sockaddrs(mut value: &[u8]) -> Result<Vec<&[u8]>, i64> {
    let mut all = Vec::new();
    while !value.is_empty() {
        let length = match value.get(..2) {
            Some([2, 0]) => 16,
            Some([10, 0]) => 28,
            _ => return Err(-EINVAL),
        };
        all.push(value.get(..length).ok_or(-EINVAL)?);
        value = &value[length..];
    }
    if all.is_empty() {
        return Err(-EINVAL);
    }
    Ok(all)
}

impl Drop for State {
    fn drop(&mut self) {
        if let Some(h) = self.hub.get() {
            h.closed.store(true, Ordering::Relaxed);
            if let Some(place) = h.my_place() {
                h.shared.sharers[place].store(0, Ordering::SeqCst);
            }
            lock(&h.associations).clear();
        }
    }
}

/// The published SCTP ports of the running containers: no Windows program speaks SCTP, so
/// there is no listener for them on the machine, only this list, which a container connecting
/// to the machine reads to reach the one that serves the port.
struct Publication {
    /// The listening socket; the entry ends with it. 0 for a free one.
    ino: AtomicU64,
    /// The published port in the low half, the one it really listens on in the high half.
    ports: AtomicU32,
}

const PUBLICATIONS: usize = 1024;

fn publications() -> Option<&'static [Publication]> {
    static VIEW: OnceLock<usize> = OnceLock::new();
    let view = *VIEW.get_or_init(|| {
        let name: Vec<u16> = "Local\\elfo-sctp-published\0".encode_utf16().collect();
        let size = (PUBLICATIONS * std::mem::size_of::<Publication>()) as u32;
        // SAFETY: a named section of that size; its handle keeps the name while this process
        // runs, and the view lasts as long.
        unsafe {
            let h = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                size,
                name.as_ptr(),
            );
            if h.is_null() {
                return 0;
            }
            MapViewOfFile(h, FILE_MAP_ALL_ACCESS, 0, 0, 0).Value as usize
        }
    });
    // SAFETY: the view holds that many entries of atomics.
    (view != 0)
        .then(|| unsafe { std::slice::from_raw_parts(view as *const Publication, PUBLICATIONS) })
}

/// The port where published port `port` is really served.
pub(super) fn published(port: u16) -> Option<u16> {
    publications()?.iter().find_map(|p| {
        let ino = p.ino.load(Ordering::SeqCst);
        let ports = p.ports.load(Ordering::SeqCst);
        (ino != 0 && ports as u16 == port && super::table::alive(ino))
            .then_some((ports >> 16) as u16)
    })
}

/// Lists the socket `ino` as the server of published port `port`, unless another one is.
pub(super) fn publish(ino: u64, port: u16, real: u16) -> Result<(), i64> {
    let Some(all) = publications() else {
        return Ok(());
    };
    if published(port).is_some() {
        return Err(-EADDRINUSE);
    }
    for p in all {
        let old = p.ino.load(Ordering::SeqCst);
        if (old == 0 || !super::table::alive(old))
            && p.ino
                .compare_exchange(old, ino, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            p.ports
                .store(u32::from(real) << 16 | u32::from(port), Ordering::SeqCst);
            return Ok(());
        }
    }
    Err(-ENOBUFS)
}

/// Processes that may share a one-to-many socket, and its associations.
const SHARERS: usize = 16;
const ASSOCIATIONS: usize = 1024;

/// A lock in shared memory: the thread that holds it, 0 for none.
struct Spin(AtomicU32);

struct Held<'a>(&'a Spin);

impl Spin {
    fn lock(&self) -> Held<'_> {
        // SAFETY: no preconditions.
        let me = unsafe { GetCurrentThreadId() };
        let mut tries = 0u32;
        while let Err(owner) = self
            .0
            .compare_exchange(0, me, Ordering::Acquire, Ordering::Relaxed)
        {
            tries += 1;
            // A process that was killed leaves its locks taken.
            if tries.is_multiple_of(1000) && !alive(owner) {
                let _ = self
                    .0
                    .compare_exchange(owner, 0, Ordering::Relaxed, Ordering::Relaxed);
            }
            std::thread::sleep(std::time::Duration::from_millis(u64::from(tries > 100)));
        }
        Held(self)
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.0.store(0, Ordering::Release);
    }
}

fn alive(thread: u32) -> bool {
    // SAFETY: the handle is closed here.
    unsafe {
        let h = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, thread);
        !h.is_null() && CloseHandle(h) != 0
    }
}

#[repr(C)]
struct Record {
    /// The association's number, 0 for a free record.
    id: AtomicU32,
    reading: Spin,
    writing: Spin,
    length: AtomicU32,
    peer: [AtomicU8; 28],
    /// The socket, as each sharer knows it.
    handles: [AtomicU64; SHARERS],
}

#[repr(C)]
struct Shared {
    /// Guards the records and the sharers.
    table: Spin,
    /// Guards a message being written to the connection the guest reads.
    inbox: Spin,
    listening: AtomicBool,
    /// `sctp_association_event`.
    notify: AtomicBool,
    /// `sctp_address_event`.
    addresses: AtomicBool,
    next: AtomicU32,
    sharers: [AtomicU32; SHARERS],
    records: [Record; ASSOCIATIONS],
}

/// Memory for `Shared`, which a fork keeps sharing.
fn share() -> Result<&'static Shared, i64> {
    let size = std::mem::size_of::<Shared>() as u32;
    // SAFETY: an anonymous section of that size, viewed until the process ends.
    unsafe {
        let h = CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            PAGE_READWRITE,
            0,
            size,
            std::ptr::null(),
        );
        if h.is_null() {
            return Err(-ENOBUFS);
        }
        let view = MapViewOfFile(h, FILE_MAP_ALL_ACCESS, 0, 0, 0);
        CloseHandle(h);
        // All zeros is an empty `Shared`.
        view.Value.cast::<Shared>().as_ref().ok_or(-ENOBUFS)
    }
}

/// A copy of the socket `h` for the process `to`.
fn give(h: ws::SOCKET, to: HANDLE) -> Option<u64> {
    let mut new: HANDLE = std::ptr::null_mut();
    // SAFETY: a socket of this process and a process opened for this.
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            h as HANDLE,
            to,
            &mut new,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    };
    (ok != 0).then_some(new as u64)
}

struct Association {
    socket: Socket,
    id: u32,
    record: usize,
    peer: Address,
    link: OnceLock<Link>,
}

impl Association {
    fn link(&self) -> &Link {
        self.link.get_or_init(|| self.socket.new_link(&self.peer))
    }

    /// The address of the peer that data comes from.
    fn source(&self, domain: u16) -> Address {
        guest_address(domain, self.link().active(), peer_port(&self.peer))
    }
}

fn peer_port(peer: &[u8]) -> u16 {
    peer.get(2..4)
        .map_or(0, |p| u16::from_be_bytes([p[0], p[1]]))
}

pub struct Hub {
    listener: Socket,
    /// The end this process writes the guest's messages to.
    inbox: TcpStream,
    shared: &'static Shared,
    /// This process's associations.
    associations: Mutex<Vec<Arc<Association>>>,
    /// `connect` on the one-to-many socket: where messages without an address go.
    connected: Mutex<Option<Address>>,
    closed: AtomicBool,
}

impl Hub {
    fn my_place(&self) -> Option<usize> {
        let me = std::process::id();
        self.shared
            .sharers
            .iter()
            .position(|s| s.load(Ordering::SeqCst) == me)
    }

    /// Takes the associations that other processes made.
    fn adopt(&self) {
        let Some(me) = self.my_place() else { return };
        let _table = self.shared.table.lock();
        let mut mine = lock(&self.associations);
        mine.retain(|a| self.shared.records[a.record].id.load(Ordering::SeqCst) == a.id);
        for (i, r) in self.shared.records.iter().enumerate() {
            let id = r.id.load(Ordering::SeqCst);
            let handle = r.handles[me].load(Ordering::SeqCst);
            if id == 0 || handle == 0 || mine.iter().any(|a| a.id == id) {
                continue;
            }
            let length = (r.length.load(Ordering::SeqCst) as usize).min(r.peer.len());
            mine.push(Arc::new(Association {
                socket: Socket::from(
                    handle as ws::SOCKET,
                    self.listener.domain,
                    SOCK_STREAM,
                    IPPROTO_SCTP,
                ),
                id,
                record: i,
                peer: r.peer[..length]
                    .iter()
                    .map(|b| b.load(Ordering::SeqCst))
                    .collect(),
                link: OnceLock::new(),
            }));
        }
    }

    /// Lists a new association and gives its socket to the other processes.
    fn record(&self, socket: Socket, peer: Address) -> Result<Arc<Association>, i64> {
        let me = self.my_place().ok_or(-ENOBUFS)?;
        let table = self.shared.table.lock();
        let (i, r) = self
            .shared
            .records
            .iter()
            .enumerate()
            .find(|(_, r)| r.id.load(Ordering::SeqCst) == 0)
            .ok_or(-ENOBUFS)?;
        let id = self.shared.next.fetch_add(1, Ordering::SeqCst) + 1;
        r.length
            .store(peer.len().min(r.peer.len()) as u32, Ordering::SeqCst);
        for (to, &b) in r.peer.iter().zip(&peer) {
            to.store(b, Ordering::SeqCst);
        }
        for (place, sharer) in self.shared.sharers.iter().enumerate() {
            let pid = sharer.load(Ordering::SeqCst);
            let handle = if place == me {
                Some(socket.s() as u64)
            } else if pid == 0 {
                None
            } else {
                // SAFETY: the handle is closed here.
                unsafe {
                    let p = OpenProcess(PROCESS_DUP_HANDLE, 0, pid);
                    let h = (!p.is_null()).then(|| give(socket.s(), p)).flatten();
                    if p.is_null() {
                        // It ended.
                        sharer.store(0, Ordering::SeqCst);
                    } else {
                        CloseHandle(p);
                    }
                    h
                }
            };
            r.handles[place].store(handle.unwrap_or(0), Ordering::SeqCst);
        }
        let association = Arc::new(Association {
            socket,
            id,
            record: i,
            peer,
            link: OnceLock::new(),
        });
        multihoming::set_wants(
            association.socket.ino,
            self.shared.addresses.load(Ordering::SeqCst),
        );
        association.link();
        r.id.store(id, Ordering::SeqCst);
        lock(&self.associations).push(association.clone());
        drop(table);
        notify(self, &association, COMM_UP);
        Ok(association)
    }

    /// Ends an association for every process; false if another one already did.
    fn forget(&self, a: &Association) -> bool {
        let _table = self.shared.table.lock();
        let first = self.shared.records[a.record]
            .id
            .compare_exchange(a.id, 0, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok();
        lock(&self.associations).retain(|x| x.id != a.id);
        first
    }

    /// Holds the table so that a fork sees it whole.
    pub fn before_fork(&self) -> impl Drop + '_ {
        self.shared.table.lock()
    }

    /// Gives the child `process` its own copy of every association.
    pub fn to_child(&self, process: HANDLE, pid: u32) {
        let Some(place) = self.shared.sharers.iter().position(|s| {
            s.compare_exchange(0, pid, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        }) else {
            return;
        };
        for a in lock(&self.associations).iter() {
            let r = &self.shared.records[a.record];
            if r.id.load(Ordering::SeqCst) == a.id {
                let h = give(a.socket.s(), process).unwrap_or(0);
                r.handles[place].store(h, Ordering::SeqCst);
            }
        }
    }

    /// In the forked child: the thread is gone, and the sockets are the copies given to it.
    pub fn in_child(self: &Arc<Hub>) {
        // SAFETY: the child has one thread; a lock the parent's thread held is abandoned.
        unsafe {
            if self.associations.try_lock().is_err() {
                std::ptr::write(
                    (&raw const self.associations).cast_mut(),
                    Mutex::new(Vec::new()),
                );
            }
        }
        lock(&self.associations).clear();
        let hub = self.clone();
        std::thread::spawn(move || pump(&hub));
    }
}

/// The part of a `sockaddr` that names a peer: port and address.
fn named(a: &[u8]) -> Vec<u8> {
    match a.len() {
        24.. => [&a[2..4], &a[8..24]].concat(),
        8.. => a[2..8].to_vec(),
        _ => a.to_vec(),
    }
}

fn header(length: usize, stream: u16, flags: u16, ppid: u32) -> Vec<u8> {
    let mut m = (length as u32).to_le_bytes().to_vec();
    m.extend_from_slice(&stream.to_le_bytes());
    m.extend_from_slice(&flags.to_le_bytes());
    m.extend_from_slice(&ppid.to_le_bytes());
    m
}

fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("4 bytes"))
}

fn half(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

impl Socket {
    /// Makes this new socket a one-to-many one: what the guest reads is one end of a connection
    /// of this process, fed by the associations.
    pub(super) fn one_to_many(self) -> Result<Socket, i64> {
        let pair = || -> std::io::Result<(TcpStream, TcpStream)> {
            let l = TcpListener::bind("127.0.0.1:0")?;
            let write = TcpStream::connect(l.local_addr()?)?;
            let (read, _) = l.accept()?;
            read.set_nonblocking(true)?;
            Ok((read, write))
        };
        let (read, write) = pair().map_err(|_| -ENOBUFS)?;
        let listener = Socket::new(self.domain, SOCK_STREAM, IPPROTO_SCTP)?;
        let me = Socket::from(
            read.into_raw_socket() as ws::SOCKET,
            self.domain,
            SOCK_SEQPACKET,
            IPPROTO_SCTP,
        );
        let shared = share()?;
        shared.sharers[0].store(std::process::id(), Ordering::SeqCst);
        let hub = Arc::new(Hub {
            listener,
            inbox: write,
            shared,
            associations: Mutex::new(Vec::new()),
            connected: Mutex::new(None),
            closed: AtomicBool::new(false),
        });
        let _ = me.sctp.hub.set(hub.clone());
        std::thread::spawn(move || pump(&hub));
        Ok(me)
    }

    /// The addresses of this end: those bound, or for the wildcard those of the interfaces,
    /// the loopback's among them.
    fn own_ips(&self) -> Vec<IpAddr> {
        let specific: Vec<IpAddr> = lock(&self.sctp.bound)
            .iter()
            .filter_map(|b| ip_of(b))
            .filter(|ip| !ip.is_unspecified())
            .collect();
        if !specific.is_empty() {
            return specific;
        }
        let v6 = self.domain == super::AF_INET6;
        let mut all = vec![IpAddr::from(Ipv4Addr::LOCALHOST)];
        for nic in crate::ports::nics() {
            all.extend(nic.v4.map(|c| c.addr));
            all.extend(nic.v6.filter(|_| v6).map(|c| c.addr));
        }
        if v6 {
            all.push(Ipv6Addr::LOCALHOST.into());
        }
        all
    }

    /// Lists this end's addresses for the peer, under its real ports.
    pub(super) fn sctp_register(&self, local: u16, remote: u16) {
        if remote != 0 {
            *lock(&self.sctp.ends) = Some((local, remote));
        }
        // The list holds while the socket is known to be open.
        self.hold();
        let wants = self.wants(EVENTS, 2);
        multihoming::list(self.ino, local, remote, &self.own_ips(), wants);
    }

    /// What this end of a connection knows of the addresses, with `peer` as the guest knows it.
    fn new_link(&self, peer: &[u8]) -> Link {
        let (local, remote) = lock(&self.sctp.ends).unwrap_or_else(|| {
            let port = |h: Result<Vec<u8>, i64>| h.map_or(0, |h| port_of(&h));
            (port(self.name_host()), port(self.name_pair_host()))
        });
        let ip = ip_of(peer).map_or(Ipv4Addr::UNSPECIFIED.into(), |a| a.to_canonical());
        Link::new(self.ino, local, remote, ip)
    }

    /// The association of a connected one-to-one socket, watched from the first call on.
    pub(super) fn sctp_link(&self) -> Option<Arc<Connection>> {
        if self.sctp.hub.get().is_some() {
            return None;
        }
        let mut connection = lock(&self.sctp.connection);
        if connection.is_none() {
            let peer = self.name_pair().ok()?;
            let new = Arc::new(Connection {
                link: self.new_link(&peer),
                wire: Mutex::new(self.s()),
            });
            watch(&new);
            *connection = Some(new);
        }
        connection.clone()
    }

    /// The socket is about to be closed.
    pub(super) fn sctp_closing(&self) {
        if let Some(c) = lock(&self.sctp.connection).as_ref() {
            *lock(&c.wire) = 0;
        }
    }

    pub fn sctp_hub(&self) -> Option<&Arc<Hub>> {
        self.sctp.hub.get()
    }

    /// A message is waiting to be read further: the socket is readable.
    pub(super) fn sctp_pending(&self) -> bool {
        lock(&self.sctp.pending).is_some()
    }

    /// The calls a one-to-many socket passes to its listener.
    pub(super) fn sctp_listener(&self) -> Option<&Socket> {
        self.sctp.hub.get().map(|h| &h.listener)
    }

    pub(super) fn sctp_listen(&self, queue: i32) -> Option<Result<(), i64>> {
        let hub = self.sctp.hub.get()?.clone();
        Some(hub.listener.listen(queue).map(|()| {
            hub.listener.without_wait.store(true, Ordering::Relaxed);
            hub.shared.listening.store(true, Ordering::SeqCst);
        }))
    }

    pub(super) fn sctp_connect(&self, end: &[u8]) -> Option<Result<(), i64>> {
        let hub = self.sctp.hub.get()?;
        Some(associate(hub, end).map(|_| *lock(&hub.connected) = Some(end.to_vec())))
    }

    /// Writes every byte, whatever the socket's mode: half a message cannot be taken back.
    fn write_whole(&self, data: &[u8]) -> Result<(), i64> {
        let mut done = 0;
        while done < data.len() {
            match self.send_to(&data[done..], None) {
                Ok(n) => done += n,
                Err(e) if e == -EAGAIN => {
                    self.probe(ws::POLLWRNORM, 10);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    pub(super) fn sctp_send(
        &self,
        data: &[u8],
        flags: u32,
        destination: Option<&[u8]>,
    ) -> Result<usize, i64> {
        let info = SENDING.with(Cell::take);
        if data.len() > LIMIT {
            return Err(-EMSGSIZE);
        }
        let mut message = header(
            data.len(),
            info.stream,
            info.flags & !(EOF | ABORT | NOTIFICATION),
            info.ppid,
        );
        message.extend_from_slice(data);
        let Some(hub) = self.sctp.hub.get() else {
            // Only the start may answer "try again".
            // Nothing else goes between the parts of a message.
            let connection = self.sctp_link();
            let _wire = connection.as_ref().map(|c| lock(&c.wire));
            let first = self.blocking(true, flags, || {
                self.unfinished_connect()?;
                self.send_to(&message, None)
            })?;
            self.write_whole(&message[first..])?;
            return Ok(data.len());
        };
        hub.adopt();
        let association = match destination {
            Some(end) => associate(hub, end)?,
            None => {
                let by_id = lock(&hub.associations)
                    .iter()
                    .find(|a| a.id == info.assoc)
                    .cloned();
                match by_id {
                    Some(a) => a,
                    None => {
                        let end = lock(&hub.connected).clone().ok_or(-ENOTCONN)?;
                        associate(hub, &end)?
                    }
                }
            }
        };
        let _writing = hub.shared.records[association.record].writing.lock();
        if info.flags & (EOF | ABORT) != 0 {
            association.socket.shutdown(1)?;
            return Ok(data.len());
        }
        association.socket.write_whole(&message)?;
        Ok(data.len())
    }

    /// Reads all of `buf`, after its first byte has arrived.
    fn read_rest(&self, buf: &mut [u8]) -> bool {
        let mut done = 0;
        while done < buf.len() {
            match self.receive(&mut buf[done..], 0) {
                Ok((0, _)) => return false,
                Ok((n, _)) => done += n,
                Err(e) if e == -EAGAIN => {
                    self.probe(ws::POLLRDNORM, 10);
                }
                Err(_) => return false,
            }
        }
        true
    }

    /// The next message from the connection; `None` at its end.
    fn read_message(&self, flags: u32) -> Result<Option<Message>, i64> {
        let mut head = [0u8; HEADER];
        let (first, _) = self.blocking(false, flags, || {
            self.unfinished_connect()?;
            self.receive(&mut head, 0)
        })?;
        if first == 0 || !self.read_rest(&mut head[first..]) {
            return Ok(None);
        }
        let mut data = vec![0u8; (word(&head, 0) as usize).min(LIMIT + 64)];
        if !self.read_rest(&mut data) {
            return Ok(None);
        }
        Ok(Some(Message {
            data,
            at: 0,
            stream: half(&head, 4),
            flags: half(&head, 6),
            ppid: word(&head, 8),
            assoc: 0,
            from: Vec::new(),
        }))
    }

    fn wants(&self, name: u32, byte: usize) -> bool {
        lock(&self.stored)
            .get(&(SOL_SCTP, name))
            .is_some_and(|v| v.get(byte).is_some_and(|&b| b != 0))
    }

    /// The next message of a one-to-one socket; changes of address nobody asked for are
    /// dropped.
    fn read_own(&self, flags: u32) -> Result<Option<Message>, i64> {
        loop {
            let Some(mut m) = self.read_message(flags)? else {
                return Ok(None);
            };
            m.from = self.name_pair().unwrap_or_default();
            if m.flags & NOTIFICATION == 0 {
                return Ok(Some(m));
            }
            if self.wants(EVENTS, 2) {
                // The peer may have seen the networks change before this container did.
                crate::files::etc::reload();
                m.data = path_change(&m.data, self.domain, peer_port(&m.from), 0);
                return Ok(Some(m));
            }
        }
    }

    pub(super) fn sctp_recv(
        &self,
        buf: &mut [u8],
        flags: u32,
        peek: bool,
    ) -> Result<(usize, usize, Address), i64> {
        let mut pending = lock(&self.sctp.pending);
        let mut message = match pending.take() {
            Some(m) => m,
            None if self.sctp.hub.get().is_some() => {
                let Some(mut m) = self.read_message(flags)? else {
                    return Ok((0, 0, Vec::new()));
                };
                // Association and peer go before the data.
                let length = usize::from(half(&m.data, 4));
                m.assoc = word(&m.data, 0);
                m.from = m.data[6..6 + length].to_vec();
                m.data.drain(..6 + length);
                m
            }
            None => {
                self.sctp_link();
                let Some(m) = self.read_own(flags)? else {
                    return Ok((0, 0, Vec::new()));
                };
                m
            }
        };
        let rest = &message.data[message.at..];
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        let end = n == rest.len();
        let from = message.from.clone();
        RECEIVED.with(|r| {
            r.set(Some(Received {
                end,
                notification: message.flags & NOTIFICATION != 0,
                stream: message.stream,
                flags: message.flags & !NOTIFICATION,
                ppid: message.ppid,
                assoc: message.assoc,
                sndrcv: self.wants(EVENTS, 0),
                rcvinfo: self.wants(RECVRCVINFO, 0),
            }));
        });
        if peek {
            *pending = Some(message);
        } else if !end {
            message.at += n;
            *pending = Some(message);
        }
        Ok((n, n, from))
    }

    /// The options of level `IPPROTO_SCTP`.
    pub(super) fn sctp_setsockopt(&self, name: u32, value: &[u8]) -> Result<(), i64> {
        match name {
            // Needs ASCONF, which Linux has off.
            SET_PEER_PRIMARY_ADDR => return Err(-EPERM),
            PRIMARY_ADDR => {
                let id = value.get(..4).ok_or(-EINVAL)?;
                let asked = value.get(4..).ok_or(-EINVAL)?;
                let id = u32::from_le_bytes(id.try_into().expect("4 bytes"));
                let ip = ip_of(asked).ok_or(-EINVAL)?.to_canonical();
                return if self.with_link(id, |link, _| link.set_primary(ip))? {
                    Ok(())
                } else {
                    Err(-EINVAL)
                };
            }
            NODELAY => {
                let on = u32::from(value.first().is_some_and(|&b| b != 0));
                if self.sctp.hub.get().is_none() {
                    self.host_option(ws::IPPROTO_TCP, ws::TCP_NODELAY, &on.to_le_bytes())?;
                }
            }
            BINDX_ADD | BINDX_REM => return self.bindx(&sockaddrs(value)?, name == BINDX_ADD),
            CONNECTX => return self.connectx(&sockaddrs(value)?),
            EVENT => {
                let v = value.get(..7).ok_or(-EINVAL)?;
                let kind = half(v, 4);
                if kind == ASSOC_CHANGE || kind == PEER_ADDR_CHANGE {
                    let mut events = lock(&self.stored)
                        .get(&(SOL_SCTP, EVENTS))
                        .cloned()
                        .unwrap_or_default();
                    events.resize(events.len().max(3), 0);
                    events[usize::from(kind - ASSOC_CHANGE) + 1] = v[6];
                    return self.sctp_setsockopt(EVENTS, &events);
                }
                return Ok(());
            }
            EVENTS => {
                let on = |at: usize| value.get(at).is_some_and(|&b| b != 0);
                if let Some(h) = self.sctp.hub.get() {
                    h.shared.notify.store(on(1), Ordering::Relaxed);
                    h.shared.addresses.store(on(2), Ordering::SeqCst);
                    h.adopt();
                    for a in lock(&h.associations).iter() {
                        multihoming::set_wants(a.socket.ino, on(2));
                    }
                } else {
                    multihoming::set_wants(self.ino, on(2));
                }
            }
            _ => {}
        }
        lock(&self.stored).insert((SOL_SCTP, name), value.to_vec());
        Ok(())
    }

    /// `bind` of an SCTP socket, for the local addresses of its associations.
    pub(super) fn sctp_bound(&self, end: &[u8]) {
        *lock(&self.sctp.bound) = vec![end.to_vec()];
    }

    /// An accepted socket has what its listener was bound to and subscribed to.
    pub(super) fn sctp_inherit(&self, listener: &Self) {
        let bound = lock(&listener.sctp.bound).clone();
        *lock(&self.sctp.bound) = bound;
        let events = lock(&listener.stored).get(&(SOL_SCTP, EVENTS)).cloned();
        if let Some(events) = events {
            lock(&self.stored).insert((SOL_SCTP, EVENTS), events);
        }
        let port = |h: Result<Vec<u8>, i64>| h.map_or(0, |h| port_of(&h));
        self.sctp_register(port(self.name_host()), port(self.name_pair_host()));
        self.sctp_link();
    }

    /// `sctp_bindx`: adds addresses to those the endpoint is bound to, or removes some.
    fn bindx(&self, addresses: &[&[u8]], add: bool) -> Result<(), i64> {
        let endpoint = self.sctp_listener().unwrap_or(self);
        let port = peer_port(&endpoint.name()?);
        let ip = |a: &[u8]| ip_of(a).map(|ip| ip.to_canonical());
        if port == 0 {
            if !add {
                return Err(-EINVAL);
            }
            // The other containers reach an address of an interface, not the loopback.
            let first = addresses
                .iter()
                .find(|a| ip(a).is_some_and(|ip| !ip.is_loopback()))
                .unwrap_or(&addresses[0]);
            self.bind(first)?;
        } else if addresses.iter().any(|a| ![0, port].contains(&peer_port(a))) {
            return Err(-EINVAL);
        }
        {
            let mut bound = lock(&endpoint.sctp.bound);
            if port == 0 {
                bound.clear();
            } else if bound
                .iter()
                .any(|b| ip(b).is_none_or(|ip| ip.is_unspecified()))
            {
                return Err(-EINVAL);
            }
            let has = |bound: &[Address], a: &[u8]| bound.iter().any(|b| ip(b) == ip(a));
            if add {
                for a in addresses {
                    if !has(&bound, a) {
                        bound.push(a.to_vec());
                    }
                }
            } else {
                let mut left = bound.clone();
                for a in addresses {
                    // The last one stays, whatever is asked to go.
                    if left.len() == 1 {
                        return Err(-EBUSY);
                    }
                    let at = left.iter().position(|b| ip(b) == ip(a));
                    left.remove(at.ok_or(-EADDRNOTAVAIL)?);
                }
                *bound = left;
            }
        }
        if endpoint.listening.load(Ordering::Relaxed) {
            endpoint.sctp_register(port_of(&endpoint.name_host()?), 0);
        }
        Ok(())
    }

    /// `sctp_connectx`: the first address that answers is the peer's.
    fn connectx(&self, addresses: &[&[u8]]) -> Result<(), i64> {
        let mut refused = -EINVAL;
        for a in addresses {
            match self.connect(a) {
                Err(e) if e == -ENETUNREACH || e == -EHOSTUNREACH => refused = e,
                done => return done,
            }
        }
        Err(refused)
    }

    /// What `of` finds in the association `id` (the only one of a one-to-one socket), with
    /// the peer as the guest knows it.
    fn with_link<T>(&self, id: u32, of: impl FnOnce(&Link, &[u8]) -> T) -> Result<T, i64> {
        let Some(hub) = self.sctp.hub.get() else {
            let peer = self.name_pair().map_err(|_| -EINVAL)?;
            let connection = self.sctp_link().ok_or(-EINVAL)?;
            return Ok(of(&connection.link, &peer));
        };
        hub.adopt();
        let found = lock(&hub.associations)
            .iter()
            .find(|a| a.id == id)
            .cloned()
            .ok_or(-EINVAL)?;
        Ok(of(found.link(), &found.peer))
    }

    /// The primary address of the peer.
    fn primary_of(&self, id: u32) -> Result<Address, i64> {
        self.with_link(id, |link, peer| {
            guest_address(self.domain, link.primary(), peer_port(peer))
        })
    }

    /// The peer and the local end of an association: the one of a one-to-one socket, or the
    /// one `id` names on a one-to-many socket.
    fn ends_of(&self, id: u32) -> Result<(Address, Address), i64> {
        let Some(hub) = self.sctp.hub.get() else {
            let peer = self.name_pair().map_err(|_| -EINVAL)?;
            return Ok((peer, self.name()?));
        };
        hub.adopt();
        let found = lock(&hub.associations)
            .iter()
            .find(|a| a.id == id)
            .cloned()
            .ok_or(-EINVAL)?;
        Ok((found.peer.clone(), found.socket.name()?))
    }

    /// The local addresses of an association or of the endpoint.
    fn local_addresses(&self) -> Result<Vec<Address>, i64> {
        let endpoint = self.sctp_listener().unwrap_or(self);
        let port = peer_port(&endpoint.name()?);
        Ok(endpoint
            .own_ips()
            .into_iter()
            .map(|ip| guest_address(endpoint.domain, ip, port))
            .collect())
    }

    /// `struct sctp_paddrinfo` of the peer of association `id`.
    fn peer_information(&self, id: u32, peer: &[u8]) -> Vec<u8> {
        // SCTP_ACTIVE or SCTP_INACTIVE.
        let up = ip_of(peer).is_some_and(|ip| multihoming::reached(ip.to_canonical()));
        let mut v = id.to_le_bytes().to_vec();
        v.extend_from_slice(&storage(peer));
        // The state, the initial congestion window, no round trip measured, the initial
        // retransmission timeout of Linux and the MTU.
        for field in [if up { 2 } else { 0 }, 4380, 0, 3000, self.path_mtu()] {
            v.extend_from_slice(&u32::to_le_bytes(field));
        }
        v
    }

    fn path_mtu(&self) -> u32 {
        crate::ports::nics().first().map_or(65536, |n| n.mtu)
    }

    pub fn is_sctp(&self) -> bool {
        self.protocol == IPPROTO_SCTP
    }

    /// `getsockopt` of level SCTP; `input` is what the caller's buffer holds, which names
    /// the association and, for some options, the peer address.
    pub fn sctp_getsockopt(&self, name: u32, input: &[u8]) -> Result<Vec<u8>, i64> {
        let id = input
            .get(..4)
            .map_or(0, |b| u32::from_le_bytes(b.try_into().expect("4 bytes")));
        let stored = || lock(&self.stored).get(&(SOL_SCTP, name)).cloned();
        match name {
            GET_PEER_ADDRS | GET_LOCAL_ADDRS => {
                let list = if name == GET_PEER_ADDRS {
                    self.with_link(id, |link, peer| {
                        let port = peer_port(peer);
                        link.peer
                            .iter()
                            .map(|&ip| guest_address(self.domain, ip, port))
                            .collect()
                    })?
                } else {
                    if id != 0 || self.sctp.hub.get().is_none() && self.name_pair().is_ok() {
                        self.ends_of(id)?;
                    }
                    self.local_addresses()?
                };
                let mut v = id.to_le_bytes().to_vec();
                v.extend_from_slice(&(list.len() as u32).to_le_bytes());
                for a in &list {
                    v.extend_from_slice(a);
                }
                if v.len() > input.len() {
                    return Err(-ENOMEM);
                }
                Ok(v)
            }
            PRIMARY_ADDR => {
                let peer = self.primary_of(id)?;
                let mut v = id.to_le_bytes().to_vec();
                v.extend_from_slice(&storage(&peer));
                Ok(v)
            }
            GET_PEER_ADDR_INFO => {
                let asked = input.get(4..).ok_or(-EINVAL)?;
                let ip = ip_of(asked).ok_or(-EINVAL)?.to_canonical();
                let peer = self.with_link(id, |link, peer| {
                    let port = peer_port(peer);
                    (link.peer.contains(&ip) && peer_port(asked) == port)
                        .then(|| guest_address(self.domain, ip, port))
                })?;
                Ok(self.peer_information(id, &peer.ok_or(-EINVAL)?))
            }
            STATUS => {
                let peer = self.primary_of(id)?;
                // `sinit_num_ostreams`, if the guest asked for a number of them.
                let streams = lock(&self.stored)
                    .get(&(SOL_SCTP, INITMSG))
                    .and_then(|v| v.get(..2).map(|b| half(b, 0)))
                    .filter(|&n| n != 0)
                    .unwrap_or(10);
                let mut v = id.to_le_bytes().to_vec();
                // SCTP_ESTABLISHED and the receive window Linux announces.
                v.extend_from_slice(&4u32.to_le_bytes());
                v.extend_from_slice(&106_496u32.to_le_bytes());
                for field in [0, 0, 10, streams] {
                    v.extend_from_slice(&u16::to_le_bytes(field));
                }
                // What a DATA chunk carries: the MTU less the IP, SCTP and chunk headers.
                v.extend_from_slice(&(self.path_mtu() - 48).to_le_bytes());
                v.extend_from_slice(&self.peer_information(id, &peer));
                Ok(v)
            }
            PEER_ADDR_PARAMS => stored().map_or_else(
                || {
                    // Linux's defaults.
                    let mut v = input.get(..132).ok_or(-EINVAL)?.to_vec();
                    v.extend_from_slice(&30_000u32.to_le_bytes());
                    v.extend_from_slice(&5u16.to_le_bytes());
                    v.extend_from_slice(&self.path_mtu().to_le_bytes());
                    v.extend_from_slice(&200u32.to_le_bytes());
                    // SPP_HB_ENABLE, SPP_PMTUD_ENABLE and SPP_SACKDELAY_ENABLE.
                    v.extend_from_slice(&(1u32 | 8 | 32).to_le_bytes());
                    v.resize(156, 0);
                    Ok(v)
                },
                Ok,
            ),
            _ => stored().ok_or(-ENOPROTOOPT),
        }
    }
}

/// An address as a `struct sockaddr_storage`.
fn storage(address: &[u8]) -> [u8; 128] {
    let mut s = [0u8; 128];
    let n = address.len().min(128);
    s[..n].copy_from_slice(&address[..n]);
    s
}

fn ip_of(address: &[u8]) -> Option<IpAddr> {
    match address.get(..2)? {
        [2, 0] => {
            let b: [u8; 4] = address.get(4..8)?.try_into().ok()?;
            Some(Ipv4Addr::from(b).into())
        }
        [10, 0] => {
            let b: [u8; 16] = address.get(8..24)?.try_into().ok()?;
            Some(Ipv6Addr::from(b).into())
        }
        _ => None,
    }
}

/// The association with the peer at `end`, made now if there is none.
fn associate(hub: &Hub, end: &[u8]) -> Result<Arc<Association>, i64> {
    let wanted = named(end);
    let ip = ip_of(end).map(|ip| ip.to_canonical());
    if let Some(a) = lock(&hub.associations).iter().find(|a| {
        named(&a.peer) == wanted
            || peer_port(&a.peer) == peer_port(end)
                && ip.is_some_and(|ip| a.link().peer.contains(&ip))
    }) {
        return Ok(a.clone());
    }
    let socket = Socket::new(hub.listener.domain, SOCK_STREAM, IPPROTO_SCTP)?;
    let bound = lock(&hub.listener.sctp.bound).clone();
    *lock(&socket.sctp.bound) = bound;
    socket.connect(end)?;
    hub.record(socket, end.to_vec())
}

/// Puts a message of an association in the connection the guest reads.
fn deliver(hub: &Hub, a: &Association, stream: u16, flags: u16, ppid: u32, data: &[u8]) {
    let mut inside = a.id.to_le_bytes().to_vec();
    let from = a.source(hub.listener.domain);
    inside.extend_from_slice(&(from.len() as u16).to_le_bytes());
    inside.extend_from_slice(&from);
    inside.extend_from_slice(data);
    let mut message = header(inside.len(), stream, flags, ppid);
    message.extend_from_slice(&inside);
    let _writing = hub.shared.inbox.lock();
    let mut done = 0;
    while done < message.len() && !hub.closed.load(Ordering::Relaxed) {
        // The other processes leave the socket non-blocking.
        match (&hub.inbox).write(&message[done..]) {
            Ok(n) => done += n,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            Err(_) => break,
        }
    }
}

/// `struct sctp_assoc_change`.
fn notify(hub: &Hub, a: &Association, state: u16) {
    if !hub.shared.notify.load(Ordering::Relaxed) {
        return;
    }
    let mut n = ASSOC_CHANGE.to_le_bytes().to_vec();
    n.extend_from_slice(&0u16.to_le_bytes());
    n.extend_from_slice(&20u32.to_le_bytes());
    for x in [state, 0, 10, 10] {
        n.extend_from_slice(&x.to_le_bytes());
    }
    n.extend_from_slice(&a.id.to_le_bytes());
    deliver(hub, a, 0, NOTIFICATION, 0, &n);
}

/// One message of `a`, unless another process has taken it.
fn read(hub: &Hub, a: &Association) {
    let _reading = hub.shared.records[a.record].reading.lock();
    if hub.shared.records[a.record].id.load(Ordering::SeqCst) != a.id
        || a.socket.probe(ws::POLLRDNORM, 0) == 0
    {
        return;
    }
    match a.socket.read_message(0) {
        Ok(Some(m)) if m.flags & NOTIFICATION == 0 => {
            deliver(hub, a, m.stream, m.flags, m.ppid, &m.data);
        }
        Ok(Some(m)) => {
            if hub.shared.addresses.load(Ordering::SeqCst) {
                crate::files::etc::reload();
                let port = peer_port(&a.peer);
                let n = path_change(&m.data, hub.listener.domain, port, a.id);
                deliver(hub, a, 0, NOTIFICATION, 0, &n);
            }
        }
        Err(e) if e == -EAGAIN => {}
        _ => {
            if hub.forget(a) {
                notify(hub, a, SHUTDOWN_COMP);
            }
        }
    }
}

/// Tells the peer of `a` which addresses of this end it lost or has again.
fn tell(hub: &Hub, a: &Association) {
    let changes = a.link().changes();
    if changes.is_empty() {
        return;
    }
    let _writing = hub.shared.records[a.record].writing.lock();
    for change in changes {
        let mut message = header(change.len(), 0, NOTIFICATION, 0);
        message.extend_from_slice(&change);
        send_whole(a.socket.s(), &message);
    }
}

fn accept(hub: &Hub) {
    if !hub.shared.listening.load(Ordering::SeqCst) || hub.listener.probe(ws::POLLRDNORM, 0) == 0 {
        return;
    }
    if let Ok((socket, peer)) = hub.listener.accept() {
        let _ = hub.record(socket, peer);
    }
}

/// Accepts and reads for this process while its socket is open.
fn pump(hub: &Arc<Hub>) {
    let mut looked = std::time::Instant::now();
    while !hub.closed.load(Ordering::Relaxed) {
        hub.adopt();
        let associations = lock(&hub.associations).clone();
        if looked.elapsed() >= WATCH {
            looked = std::time::Instant::now();
            for a in &associations {
                tell(hub, a);
            }
        }
        let mut watched: Vec<ws::WSAPOLLFD> = associations
            .iter()
            .map(|a| a.socket.s())
            .chain(
                hub.shared
                    .listening
                    .load(Ordering::SeqCst)
                    .then(|| hub.listener.s()),
            )
            .map(|fd| ws::WSAPOLLFD {
                fd,
                events: ws::POLLRDNORM,
                revents: 0,
            })
            .collect();
        if watched.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(20));
            continue;
        }
        // SAFETY: the array and its length.
        let ready = unsafe { ws::WSAPoll(watched.as_mut_ptr(), watched.len() as u32, 20) };
        // Closed while waiting: what has arrived is for who still has the socket.
        if ready <= 0 || hub.closed.load(Ordering::Relaxed) {
            continue;
        }
        for (a, w) in associations.iter().zip(&watched) {
            if w.revents != 0 {
                read(hub, a);
            }
        }
        accept(hub);
    }
}
