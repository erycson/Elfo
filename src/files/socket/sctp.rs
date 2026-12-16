//! SCTP, which Windows lacks, over TCP on the loopback: every message goes after a header with
//! its size, stream and payload protocol, so boundaries and `sctp_sndrcvinfo` arrive as sent.
//!
//! A one-to-one socket (`SOCK_STREAM`) is one such connection. A one-to-many socket
//! (`SOCK_SEQPACKET`) keeps a listener and a connection per association; threads copy what each
//! one receives, with the peer's address, into the connection the guest reads and polls.

use super::{Address, SOCK_SEQPACKET, SOCK_STREAM, Socket, lock};
use crate::sys::errno::*;
use std::cell::Cell;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::os::windows::io::IntoRawSocket;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use windows_sys::Win32::Networking::WinSock as ws;

pub const IPPROTO_SCTP: u32 = 132;
const SOL_SCTP: u32 = 132;

// Socket options of <linux/sctp.h>.
const NODELAY: u32 = 3;
const EVENTS: u32 = 11;
const RECVRCVINFO: u32 = 32;
const BINDX_ADD: u32 = 100;
const BINDX_REM: u32 = 101;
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
}

impl Drop for State {
    fn drop(&mut self) {
        if let Some(h) = self.hub.get() {
            h.closed.store(true, Ordering::Relaxed);
            lock(&h.associations).clear();
        }
    }
}

struct Association {
    socket: Socket,
    id: u32,
    peer: Address,
    writing: Mutex<()>,
}

struct Hub {
    listener: Socket,
    inbox: Mutex<TcpStream>,
    associations: Mutex<Vec<Arc<Association>>>,
    /// `connect` on the one-to-many socket: where messages without an address go.
    connected: Mutex<Option<Address>>,
    next: AtomicU32,
    /// `sctp_association_event`.
    notify: AtomicBool,
    closed: AtomicBool,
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
        let _ = me.sctp.hub.set(Arc::new(Hub {
            listener,
            inbox: Mutex::new(write),
            associations: Mutex::new(Vec::new()),
            connected: Mutex::new(None),
            next: AtomicU32::new(1),
            notify: AtomicBool::new(false),
            closed: AtomicBool::new(false),
        }));
        Ok(me)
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
            std::thread::spawn(move || accept(&hub));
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
        let _writing = lock(&association.writing);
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
                    h.notify.store(on, Ordering::Relaxed);
                }
            }
            _ => {}
        }
        lock(&self.stored).insert((SOL_SCTP, name), value.to_vec());
        Ok(())
    }

    pub(super) fn sctp_getsockopt(&self, name: u32) -> Result<Vec<u8>, i64> {
        lock(&self.stored)
            .get(&(SOL_SCTP, name))
            .cloned()
            .ok_or(-ENOPROTOOPT)
    }
}

/// The association with the peer at `end`, made now if there is none.
fn associate(hub: &Arc<Hub>, end: &[u8]) -> Result<Arc<Association>, i64> {
    let wanted = named(end);
    if let Some(a) = lock(&hub.associations)
        .iter()
        .find(|a| named(&a.peer) == wanted)
    {
        return Ok(a.clone());
    }
    let socket = Socket::new(hub.listener.domain, SOCK_STREAM, IPPROTO_SCTP)?;
    socket.connect(end)?;
    Ok(start(hub, socket, end.to_vec()))
}

/// Records the association and starts the thread that reads it.
fn start(hub: &Arc<Hub>, socket: Socket, peer: Address) -> Arc<Association> {
    let association = Arc::new(Association {
        socket,
        id: hub.next.fetch_add(1, Ordering::Relaxed),
        peer,
        writing: Mutex::new(()),
    });
    lock(&hub.associations).push(association.clone());
    notify(hub, &association, COMM_UP);
    let (hub, a) = (hub.clone(), association.clone());
    std::thread::spawn(move || read(&hub, &a));
    association
}

/// Puts a message of an association in the connection the guest reads.
fn deliver(hub: &Hub, a: &Association, stream: u16, flags: u16, ppid: u32, data: &[u8]) {
    let mut inside = a.id.to_le_bytes().to_vec();
    inside.extend_from_slice(&(a.peer.len() as u16).to_le_bytes());
    inside.extend_from_slice(&a.peer);
    inside.extend_from_slice(data);
    let mut message = header(inside.len(), stream, flags, ppid);
    message.extend_from_slice(&inside);
    let _ = lock(&hub.inbox).write_all(&message);
}

/// `struct sctp_assoc_change`.
fn notify(hub: &Hub, a: &Association, state: u16) {
    if !hub.notify.load(Ordering::Relaxed) {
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

fn read(hub: &Arc<Hub>, a: &Association) {
    while !hub.closed.load(Ordering::Relaxed) {
        if a.socket.probe(ws::POLLRDNORM, 50) == 0 {
            continue;
        }
        match a.socket.read_message(0) {
            Ok(Some(m)) => deliver(hub, a, m.stream, m.flags, m.ppid, &m.data),
            Err(e) if e == -EAGAIN => {}
            _ => {
                notify(hub, a, SHUTDOWN_COMP);
                break;
            }
        }
    }
    lock(&hub.associations).retain(|x| x.id != a.id);
}

fn accept(hub: &Arc<Hub>) {
    while !hub.closed.load(Ordering::Relaxed) {
        if hub.listener.probe(ws::POLLRDNORM, 50) == 0 {
            continue;
        }
        if let Ok((socket, peer)) = hub.listener.accept() {
            start(hub, socket, peer);
        }
    }
}
