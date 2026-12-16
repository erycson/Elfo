//! XDR (RFC 4506) and ONC RPC over TCP (RFC 5531), as NFS speaks them.

use crate::sys::errno::{EACCES, EIO};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, UdpSocket};
use std::time::Duration;

/// Bytes being encoded.
#[derive(Default)]
pub struct Out(pub Vec<u8>);

impl Out {
    pub fn u32(&mut self, v: u32) -> &mut Out {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn u64(&mut self, v: u64) -> &mut Out {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn flag(&mut self, v: bool) -> &mut Out {
        self.u32(u32::from(v))
    }

    /// Fixed-length opaque data, padded to four bytes.
    pub fn fixed(&mut self, b: &[u8]) -> &mut Out {
        self.0.extend_from_slice(b);
        self.0.resize(self.0.len().next_multiple_of(4), 0);
        self
    }

    /// Variable-length opaque data (and strings).
    pub fn bytes(&mut self, b: &[u8]) -> &mut Out {
        self.u32(b.len() as u32);
        self.fixed(b)
    }
}

/// Bytes being decoded. A short message is an I/O error.
pub struct In<'a>(pub &'a [u8]);

impl<'a> In<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], i64> {
        let padded = n.next_multiple_of(4);
        if padded > self.0.len() {
            return Err(-EIO);
        }
        let (head, rest) = self.0.split_at(padded);
        self.0 = rest;
        Ok(&head[..n])
    }

    pub fn u32(&mut self) -> Result<u32, i64> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn u64(&mut self) -> Result<u64, i64> {
        Ok(u64::from(self.u32()?) << 32 | u64::from(self.u32()?))
    }

    pub fn flag(&mut self) -> Result<bool, i64> {
        Ok(self.u32()? != 0)
    }

    pub fn fixed(&mut self, n: usize) -> Result<&'a [u8], i64> {
        self.take(n)
    }

    pub fn bytes(&mut self) -> Result<&'a [u8], i64> {
        let n = self.u32()? as usize;
        self.take(n)
    }
}

/// The user a request is made as (`AUTH_SYS`).
#[derive(Clone, Copy, Default, Debug)]
pub struct Cred {
    pub uid: u32,
    pub gid: u32,
}

/// Longest reply accepted: a read of the largest size asked for, and its attributes.
const MAX_REPLY: usize = 4 << 20;

/// A connection to one RPC service.
pub struct Rpc {
    to: SocketAddr,
    udp: bool,
    socket: Option<UdpSocket>,
    stream: Option<TcpStream>,
    xid: u32,
    /// Retry until the server answers (a `hard` mount).
    pub persist: bool,
    /// `RPCSEC_GSS` instead of `AUTH_SYS`.
    pub security: Option<Box<crate::nfs::krb5::rpcsec::Security>>,
}

/// Connects from a reserved port when one is free: servers require it by default.
fn connect(to: SocketAddr) -> std::io::Result<TcpStream> {
    for port in (665..1024).rev().step_by(7) {
        let from = any(to, port);
        match crate::nfs::bind::connect(from, to) {
            Ok(s) => return Ok(s),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {}
            Err(e) => return Err(e),
        }
    }
    TcpStream::connect_timeout(&to, Duration::from_secs(10))
}

/// The unspecified address of the family of `to`, at `port`.
fn any(to: SocketAddr, port: u16) -> SocketAddr {
    match to {
        SocketAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, port).into(),
        SocketAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, port).into(),
    }
}

/// A datagram socket to `to`, from a reserved port when one is free.
fn datagrams(to: SocketAddr) -> std::io::Result<UdpSocket> {
    let s = (665..1024)
        .rev()
        .step_by(7)
        .find_map(|port| UdpSocket::bind(any(to, port)).ok())
        .map_or_else(|| UdpSocket::bind(any(to, 0)), Ok)?;
    s.connect(to)?;
    Ok(s)
}

impl Rpc {
    pub fn new(to: SocketAddr, udp: bool) -> Rpc {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.subsec_nanos());
        Rpc {
            to,
            udp,
            socket: None,
            stream: None,
            xid: seed ^ std::process::id() << 16,
            persist: false,
            security: None,
        }
    }

    /// Calls `procedure` and returns what follows the reply header.
    pub fn call(
        &mut self,
        program: u32,
        version: u32,
        procedure: u32,
        cred: Cred,
        args: &[u8],
    ) -> Result<Vec<u8>, i64> {
        if let Some(mut security) = self.security.take() {
            let result = security.call(self, (program, version, procedure), cred, args);
            self.security = Some(security);
            return result;
        }
        let reply = self.transmit(&mut |xid| {
            let mut m = Out::default();
            m.u32(0).u32(xid).u32(0).u32(2);
            m.u32(program).u32(version).u32(procedure);
            let mut auth = Out::default();
            auth.u32(0).bytes(b"elfo").u32(cred.uid).u32(cred.gid);
            auth.u32(1).u32(cred.gid);
            m.u32(1).bytes(&auth.0);
            m.u32(0).u32(0);
            m.0.extend_from_slice(args);
            m.0
        })?;
        body(&reply)
    }

    /// Sends the call that `message` builds for a transaction, with four bytes in front for the
    /// record mark, and returns the reply. A broken connection is made again once, or until the
    /// server answers when the mount is hard.
    pub fn transmit(&mut self, message: &mut dyn FnMut(u32) -> Vec<u8>) -> Result<Vec<u8>, i64> {
        self.xid = self.xid.wrapping_add(1);
        let mut tries = 0;
        loop {
            let mut m = message(self.xid);
            let mark = 0x8000_0000 | (m.len() as u32 - 4);
            m[..4].copy_from_slice(&mark.to_be_bytes());
            match self.exchange(&m) {
                Ok(reply) => return Ok(reply),
                Err(_) => (self.stream, self.socket) = (None, None),
            }
            tries += 1;
            if tries > 1 {
                if !self.persist {
                    return Err(-EIO);
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }

    /// A fork child leaves the parent's connection alone and makes its own.
    pub fn abandon(&mut self) {
        std::mem::forget(self.stream.take());
        std::mem::forget(self.socket.take());
    }

    /// A call in a datagram, sent again while no answer comes.
    fn datagram(&mut self, message: &[u8]) -> std::io::Result<Vec<u8>> {
        if self.socket.is_none() {
            self.socket = Some(datagrams(self.to)?);
        }
        let s = self.socket.as_ref().expect("opened above");
        let mut reply = vec![0; 1 << 16];
        for wait in [1100, 2200, 4400] {
            // The record mark is only for streams.
            s.send(&message[4..])?;
            s.set_read_timeout(Some(Duration::from_millis(wait)))?;
            loop {
                match s.recv(&mut reply) {
                    Ok(n) if reply[..n].get(..4) == Some(&self.xid.to_be_bytes()[..]) => {
                        reply.truncate(n);
                        return Ok(reply);
                    }
                    Ok(_) => {}
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                        ) =>
                    {
                        break;
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        Err(std::io::ErrorKind::TimedOut.into())
    }

    fn exchange(&mut self, message: &[u8]) -> std::io::Result<Vec<u8>> {
        if self.udp {
            return self.datagram(message);
        }
        if self.stream.is_none() {
            let s = connect(self.to)?;
            s.set_read_timeout(Some(Duration::from_secs(60)))?;
            s.set_nodelay(true)?;
            self.stream = Some(s);
        }
        let s = self.stream.as_mut().expect("connected above");
        s.write_all(message)?;
        loop {
            let mut reply = Vec::new();
            loop {
                let mut mark = [0; 4];
                s.read_exact(&mut mark)?;
                let mark = u32::from_be_bytes(mark);
                let n = (mark & 0x7FFF_FFFF) as usize;
                if reply.len() + n > MAX_REPLY {
                    return Err(std::io::ErrorKind::InvalidData.into());
                }
                let at = reply.len();
                reply.resize(at + n, 0);
                s.read_exact(&mut reply[at..])?;
                if mark & 0x8000_0000 != 0 {
                    break;
                }
            }
            // A late answer to an earlier call is dropped.
            if reply.get(..4) == Some(&self.xid.to_be_bytes()[..]) {
                return Ok(reply);
            }
        }
    }
}

/// The results of an accepted call.
fn body(reply: &[u8]) -> Result<Vec<u8>, i64> {
    let mut r = In(reply);
    let (_xid, kind, status) = (r.u32()?, r.u32()?, r.u32()?);
    if kind != 1 || status != 0 {
        return Err(-EACCES);
    }
    let _flavor = r.u32()?;
    let _verifier = r.bytes()?;
    if r.u32()? != 0 {
        return Err(-EIO);
    }
    Ok(r.0.to_vec())
}
