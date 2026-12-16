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

use super::{Address, SOCK_SEQPACKET, SOCK_STREAM, Socket, lock};
use crate::sys::errno::*;
use std::cell::Cell;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::os::windows::io::IntoRawSocket;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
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
    /// The address `bind` was given.
    bound: Mutex<Address>,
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
        });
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
            info.flags & !(EOF | ABORT),
            info.ppid,
        );
        message.extend_from_slice(data);
        let Some(hub) = self.sctp.hub.get() else {
            // Only the start may answer "try again".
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

    pub(super) fn sctp_recv(
        &self,
        buf: &mut [u8],
        flags: u32,
        peek: bool,
    ) -> Result<(usize, usize, Address), i64> {
        let mut pending = lock(&self.sctp.pending);
        let mut message = match pending.take() {
            Some(m) => m,
            None => {
                let Some(mut m) = self.read_message(flags)? else {
                    return Ok((0, 0, Vec::new()));
                };
                if self.sctp.hub.get().is_some() {
                    // Association and peer go before the data.
                    let length = usize::from(half(&m.data, 4));
                    m.assoc = word(&m.data, 0);
                    m.from = m.data[6..6 + length].to_vec();
                    m.data.drain(..6 + length);
                } else {
                    m.from = self.name_pair().unwrap_or_default();
                }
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
        // A list of addresses, of which the first is used.
        let first = || {
            let length = match value.get(..2) {
                Some([2, 0]) => 16,
                Some([10, 0]) => 28,
                _ => return Err(-EINVAL),
            };
            value.get(..length).ok_or(-EINVAL)
        };
        match name {
            // Needs ASCONF, which Linux has off.
            SET_PEER_PRIMARY_ADDR => return Err(-EPERM),
            PRIMARY_ADDR => {
                let id = value.get(..4).ok_or(-EINVAL)?;
                let asked = value.get(4..).ok_or(-EINVAL)?;
                let (peer, _) =
                    self.ends_of(u32::from_le_bytes(id.try_into().expect("4 bytes")))?;
                if ip_of(asked) != ip_of(&peer) {
                    return Err(-EINVAL);
                }
                return Ok(());
            }
            NODELAY => {
                let on = u32::from(value.first().is_some_and(|&b| b != 0));
                if self.sctp.hub.get().is_none() {
                    self.host_option(ws::IPPROTO_TCP, ws::TCP_NODELAY, &on.to_le_bytes())?;
                }
            }
            BINDX_ADD => {
                let bound = self.name().is_ok_and(|a| a.get(2..4) != Some(&[0, 0]));
                return if bound { Ok(()) } else { self.bind(first()?) };
            }
            BINDX_REM => return Ok(()),
            CONNECTX => return self.connect(first()?),
            EVENT => {
                let v = value.get(..7).ok_or(-EINVAL)?;
                if half(v, 4) == ASSOC_CHANGE {
                    let mut events = lock(&self.stored)
                        .get(&(SOL_SCTP, EVENTS))
                        .cloned()
                        .unwrap_or_default();
                    events.resize(events.len().max(2), 0);
                    events[1] = v[6];
                    return self.sctp_setsockopt(EVENTS, &events);
                }
                return Ok(());
            }
            EVENTS => {
                if let Some(h) = self.sctp.hub.get() {
                    let on = value.get(1).is_some_and(|&b| b != 0);
                    h.shared.notify.store(on, Ordering::Relaxed);
                }
            }
            _ => {}
        }
        lock(&self.stored).insert((SOL_SCTP, name), value.to_vec());
        Ok(())
    }

    /// `bind` of an SCTP socket, for the local addresses of its associations.
    pub(super) fn sctp_bound(&self, end: &[u8]) {
        *lock(&self.sctp.bound) = end.to_vec();
    }

    /// An accepted socket has what its listener was bound to.
    pub(super) fn sctp_inherit(&self, listener: &Self) {
        let bound = lock(&listener.sctp.bound).clone();
        *lock(&self.sctp.bound) = bound;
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

    /// The local addresses, of an association (`peer`) or of the endpoint: the one bound, or
    /// for the wildcard those of the interfaces.
    fn local_addresses(&self, peer: Option<&[u8]>) -> Result<Vec<Address>, i64> {
        let listener = self.sctp_listener();
        let endpoint = listener.map_or(self, |l| l);
        let name = endpoint.name()?;
        let port = [name[2], name[3]];
        let bound = lock(&endpoint.sctp.bound).clone();
        let specific = bound
            .get(2..)
            .and_then(|_| ip_of(&bound))
            .filter(|ip| !ip.is_unspecified());
        let v6 = endpoint.domain == super::AF_INET6;
        let address = |ip: IpAddr| -> Address {
            let ip = match ip {
                IpAddr::V4(a) if v6 => IpAddr::V6(a.to_ipv6_mapped()),
                other => other,
            };
            let mut a = vec![0u8; if v6 { 28 } else { 16 }];
            a[..2].copy_from_slice(&endpoint.domain.to_le_bytes());
            a[2..4].copy_from_slice(&port);
            match ip {
                IpAddr::V4(ip) => a[4..8].copy_from_slice(&ip.octets()),
                IpAddr::V6(ip) => a[8..24].copy_from_slice(&ip.octets()),
            }
            a
        };
        if let Some(ip) = specific {
            return Ok(vec![address(ip)]);
        }
        let mut all = Vec::new();
        // A peer on the loopback is reached from every address, the loopback's too.
        let loopback = peer.is_none()
            || peer.and_then(ip_of).is_some_and(|ip| match ip {
                IpAddr::V6(a) => a
                    .to_ipv4_mapped()
                    .map_or(a.is_loopback(), |a| a.is_loopback()),
                IpAddr::V4(a) => a.is_loopback(),
            });
        if loopback {
            all.push(address(Ipv4Addr::LOCALHOST.into()));
        }
        for nic in crate::ports::nics() {
            if let Some(c) = nic.v4 {
                all.push(address(c.addr));
            }
            if v6 && let Some(c) = nic.v6 {
                all.push(address(c.addr));
            }
        }
        if v6 && loopback {
            all.push(address(Ipv6Addr::LOCALHOST.into()));
        }
        Ok(all)
    }

    /// `struct sctp_paddrinfo` of the peer of association `id`.
    fn peer_information(&self, id: u32, peer: &[u8]) -> Vec<u8> {
        let mut v = id.to_le_bytes().to_vec();
        v.extend_from_slice(&storage(peer));
        // SCTP_ACTIVE, the initial congestion window, no round trip measured, the initial
        // retransmission timeout of Linux and the MTU.
        for field in [2, 4380, 0, 3000, self.path_mtu()] {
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
                    vec![self.ends_of(id)?.0]
                } else if id == 0 && (self.sctp.hub.get().is_some() || self.name_pair().is_err()) {
                    self.local_addresses(None)?
                } else {
                    let (peer, _) = self.ends_of(id)?;
                    self.local_addresses(Some(&peer))?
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
                let (peer, _) = self.ends_of(id)?;
                let mut v = id.to_le_bytes().to_vec();
                v.extend_from_slice(&storage(&peer));
                Ok(v)
            }
            GET_PEER_ADDR_INFO => {
                let (peer, _) = self.ends_of(id)?;
                let asked = input.get(4..).ok_or(-EINVAL)?;
                if ip_of(asked) != ip_of(&peer) || asked.get(2..4) != peer.get(2..4) {
                    return Err(-EINVAL);
                }
                Ok(self.peer_information(id, &peer))
            }
            STATUS => {
                let (peer, _) = self.ends_of(id)?;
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
    if let Some(a) = lock(&hub.associations)
        .iter()
        .find(|a| named(&a.peer) == wanted)
    {
        return Ok(a.clone());
    }
    let socket = Socket::new(hub.listener.domain, SOCK_STREAM, IPPROTO_SCTP)?;
    socket.connect(end)?;
    hub.record(socket, end.to_vec())
}

/// Puts a message of an association in the connection the guest reads.
fn deliver(hub: &Hub, a: &Association, stream: u16, flags: u16, ppid: u32, data: &[u8]) {
    let mut inside = a.id.to_le_bytes().to_vec();
    inside.extend_from_slice(&(a.peer.len() as u16).to_le_bytes());
    inside.extend_from_slice(&a.peer);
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
        Ok(Some(m)) => deliver(hub, a, m.stream, m.flags, m.ppid, &m.data),
        Err(e) if e == -EAGAIN => {}
        _ => {
            if hub.forget(a) {
                notify(hub, a, SHUTDOWN_COMP);
            }
        }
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
    while !hub.closed.load(Ordering::Relaxed) {
        hub.adopt();
        let associations = lock(&hub.associations).clone();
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
