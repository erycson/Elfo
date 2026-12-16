//! `ping`: ICMP datagram sockets and raw ICMP sockets.
//!
//! Echo requests to the container's own networks are answered here (their addresses exist only
//! inside the loader); the others go through Windows' ICMP functions, which need no
//! administrator. The replies are queued on a loopback datagram socket, so that waiting for
//! them is waiting for a socket.

use super::*;
use crate::ports::Route;
use std::cell::Cell;
use std::net::{Ipv4Addr, Ipv6Addr, UdpSocket};
use std::sync::atomic::{AtomicU16, Ordering::Relaxed};
use windows_sys::Win32::NetworkManagement::IpHelper as ip;

pub const IPPROTO_ICMP: u32 = 1;
pub const IPPROTO_ICMPV6: u32 = 58;
/// How long an answer from beyond the machine is waited for.
const TIMEOUT_MS: u32 = 10_000;
/// Source address, then the time to live.
const HEADER: usize = 17;

/// The identifier of a datagram socket: what a port is to UDP.
#[derive(Default)]
pub struct State {
    ident: AtomicU16,
}

impl State {
    fn ident(&self) -> u16 {
        static NEXT: AtomicU16 = AtomicU16::new(1);
        let mine = self.ident.load(Relaxed);
        if mine != 0 {
            return mine;
        }
        let new = (std::process::id() as u16).wrapping_shl(6) ^ NEXT.fetch_add(1, Relaxed);
        let new = new.max(1);
        let _ = self.ident.compare_exchange(0, new, Relaxed, Relaxed);
        self.ident.load(Relaxed)
    }
}

thread_local! {
    static TTL: Cell<Option<u8>> = const { Cell::new(None) };
}

/// The time to live of the reply this thread has just read.
pub fn received_ttl() -> Option<u8> {
    TTL.take()
}

pub fn is_icmp(domain: u16, kind: u32, protocol: u32) -> bool {
    matches!(kind, SOCK_DGRAM | SOCK_RAW)
        && matches!(
            (domain, protocol),
            (AF_INET, IPPROTO_ICMP) | (AF_INET6, IPPROTO_ICMPV6)
        )
}

fn checksum(data: &[u8]) -> [u8; 2] {
    let mut sum: u32 = data
        .chunks(2)
        .map(|c| u32::from(u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])))
        .sum();
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    (!(sum as u16)).to_be_bytes()
}

/// An IPv4 header in front of `payload`, as a raw socket reads it.
fn with_ip_header(from: Ipv4Addr, to: Ipv4Addr, ttl: u8, payload: &[u8]) -> Vec<u8> {
    let total = (20 + payload.len()) as u16;
    let mut m = vec![0x45, 0];
    m.extend_from_slice(&total.to_be_bytes());
    m.extend_from_slice(&[0, 0, 0x40, 0, ttl, IPPROTO_ICMP as u8, 0, 0]);
    m.extend_from_slice(&from.octets());
    m.extend_from_slice(&to.octets());
    let sum = checksum(&m);
    m[10..12].copy_from_slice(&sum);
    m.extend_from_slice(payload);
    m
}

/// What one request brings back.
struct Reply {
    from: IpAddr,
    ttl: u8,
    /// Type and code; `None` is the echo reply.
    error: Option<(u8, u8)>,
}

/// Puts `reply` to `request` on the socket that waits at `port`.
fn deliver(port: u16, raw: bool, own: IpAddr, request: &[u8], reply: &Reply) {
    let six = reply.from.is_ipv6();
    let mut icmp = match reply.error {
        None => {
            let mut m = request.to_vec();
            m[0] = if six { 129 } else { 0 };
            m
        }
        // An error quotes the start of what caused it; only raw sockets are told here.
        Some(_) if !raw => return,
        Some((kind, code)) => {
            let mut m = vec![kind, code, 0, 0, 0, 0, 0, 0];
            if let (IpAddr::V4(own), IpAddr::V4(to)) = (own, reply.from) {
                m.extend(with_ip_header(own, to, 1, &request[..8]));
            } else {
                m.extend_from_slice(request);
            }
            m
        }
    };
    icmp[2..4].fill(0);
    // The kernel checks ICMPv6's sum itself, over addresses the program does not see.
    let sum = checksum(&icmp);
    icmp[2..4].copy_from_slice(&sum);
    let body = match (raw, reply.from, own) {
        (true, IpAddr::V4(from), IpAddr::V4(own)) => with_ip_header(from, own, reply.ttl, &icmp),
        _ => icmp,
    };
    let mut frame = match reply.from {
        IpAddr::V4(a) => a.to_ipv6_mapped().octets(),
        IpAddr::V6(a) => a.octets(),
    }
    .to_vec();
    frame.push(reply.ttl);
    frame.extend(body);
    if let Ok(s) = UdpSocket::bind("127.0.0.1:0") {
        let _ = s.send_to(&frame, ("127.0.0.1", port));
    }
}

/// An echo request as `echo` takes it over the wire: time to live, address family, address,
/// data.
fn request_of(to: IpAddr, data: &[u8], ttl: u8) -> Vec<u8> {
    let mut m = vec![ttl];
    match to {
        IpAddr::V4(a) => {
            m.push(4);
            m.extend_from_slice(&a.octets());
        }
        IpAddr::V6(a) => {
            m.push(6);
            m.extend_from_slice(&a.octets());
        }
    }
    m.extend_from_slice(data);
    m
}

/// The reply as the wire carries it: whether there is one, address, time to live, type and
/// code of the error.
fn answer_of(reply: Option<Reply>) -> Vec<u8> {
    let Some(r) = reply else { return Vec::new() };
    let mut m = match r.from {
        IpAddr::V4(a) => a.to_ipv6_mapped().octets(),
        IpAddr::V6(a) => a.octets(),
    }
    .to_vec();
    m.push(r.ttl);
    if let Some((kind, code)) = r.error {
        m.extend([kind, code]);
    }
    m
}

fn reply_of(answer: &[u8]) -> Option<Reply> {
    let from = Ipv6Addr::from(<[u8; 16]>::try_from(answer.get(..16)?).ok()?);
    Some(Reply {
        from: from.to_ipv4_mapped().map_or(IpAddr::V6(from), IpAddr::V4),
        ttl: *answer.get(16)?,
        error: answer.get(17..19).map(|e| (e[0], e[1])),
    })
}

/// The broker's side of `echo` for a guest in an AppContainer.
pub fn echo_here(request: &[u8]) -> Vec<u8> {
    let (Some(&ttl), Some(&family)) = (request.first(), request.get(1)) else {
        return Vec::new();
    };
    let rest = &request[2..];
    let to = match family {
        4 => rest
            .first_chunk::<4>()
            .map(|a| (IpAddr::V4((*a).into()), &rest[4..])),
        _ => rest
            .first_chunk::<16>()
            .map(|a| (IpAddr::V6((*a).into()), &rest[16..])),
    };
    answer_of(to.and_then(|(to, data)| send_echo(to, data, ttl)))
}

/// One echo request and what comes back, from wherever Windows lets it be sent.
fn echo(to: IpAddr, data: &[u8], ttl: u8) -> Option<Reply> {
    if crate::hostfs::remote() {
        let answer = crate::hostfs::echo(&request_of(to, data, ttl)).ok()?;
        return reply_of(&answer);
    }
    send_echo(to, data, ttl)
}

/// Sends one echo request through Windows and waits for what comes back.
fn send_echo(to: IpAddr, data: &[u8], ttl: u8) -> Option<Reply> {
    let options = ip::IP_OPTION_INFORMATION {
        Ttl: ttl,
        // SAFETY: the other fields are plain numbers and a null pointer.
        ..unsafe { std::mem::zeroed() }
    };
    let mut buffer = vec![0u64; (data.len() + 1024).div_ceil(8)];
    let size = (buffer.len() * 8) as u32;
    let length = data.len().min(65_000) as u16;
    let (status, from, ttl) = match to {
        IpAddr::V4(to) => {
            // SAFETY: valid buffers of the sizes given; the handle is closed here.
            unsafe {
                let h = ip::IcmpCreateFile();
                let n = ip::IcmpSendEcho2(
                    h,
                    std::ptr::null_mut(),
                    None,
                    std::ptr::null(),
                    u32::from_le_bytes(to.octets()),
                    data.as_ptr().cast(),
                    length,
                    &options,
                    buffer.as_mut_ptr().cast(),
                    size,
                    TIMEOUT_MS,
                );
                ip::IcmpCloseHandle(h);
                if n == 0 {
                    return None;
                }
                let r = &*buffer.as_ptr().cast::<ip::ICMP_ECHO_REPLY>();
                let from = Ipv4Addr::from(r.Address.to_le_bytes());
                (r.Status, IpAddr::V4(from), r.Options.Ttl)
            }
        }
        IpAddr::V6(to) => {
            // SAFETY: as above; a zeroed sockaddr is the unspecified address.
            unsafe {
                let h = ip::Icmp6CreateFile();
                let mut source: ws::SOCKADDR_IN6 = std::mem::zeroed();
                source.sin6_family = ws::AF_INET6;
                let mut destination = source;
                destination.sin6_addr.u.Byte = to.octets();
                let n = ip::Icmp6SendEcho2(
                    h,
                    std::ptr::null_mut(),
                    None,
                    std::ptr::null(),
                    &source,
                    &destination,
                    data.as_ptr().cast(),
                    length,
                    &options,
                    buffer.as_mut_ptr().cast(),
                    size,
                    TIMEOUT_MS,
                );
                ip::IcmpCloseHandle(h);
                if n == 0 {
                    return None;
                }
                let r = &*buffer.as_ptr().cast::<ip::ICMPV6_ECHO_REPLY_LH>();
                let address = r.Address.sin6_addr;
                let status = r.Status;
                let mut bytes = [0u8; 16];
                for (to, word) in bytes.chunks_mut(2).zip(address) {
                    to.copy_from_slice(&word.to_ne_bytes());
                }
                // The reply does not say its hop limit.
                (status, IpAddr::V6(Ipv6Addr::from(bytes)), 64)
            }
        }
    };
    let six = from.is_ipv6();
    let error = match status {
        ip::IP_SUCCESS => None,
        ip::IP_TTL_EXPIRED_TRANSIT => Some((if six { 3 } else { 11 }, 0)),
        ip::IP_DEST_NET_UNREACHABLE => Some((if six { 1 } else { 3 }, 0)),
        ip::IP_DEST_HOST_UNREACHABLE => Some((if six { 1 } else { 3 }, if six { 3 } else { 1 })),
        ip::IP_DEST_PORT_UNREACHABLE => Some((if six { 1 } else { 3 }, if six { 4 } else { 3 })),
        _ => return None,
    };
    Some(Reply { from, ttl, error })
}

impl Socket {
    fn is_raw(&self) -> bool {
        self.kind == SOCK_RAW
    }

    /// The loopback socket that stands for this one in the host: the replies arrive on it.
    pub(super) fn icmp_socket(domain: u16, kind: u32, protocol: u32) -> Result<Self, i64> {
        if kind == SOCK_RAW && !crate::caps::has(13) {
            return Err(-EPERM);
        }
        let s = raw(i32::from(ws::AF_INET), ws::SOCK_DGRAM)?;
        let made = Self::from(s, domain, kind, protocol);
        made.link_host(&loopback(0))?;
        Ok(made)
    }

    /// `bind`: a datagram socket's port is its identifier.
    pub(super) fn icmp_bind(&self, end: &[u8]) -> Result<(), i64> {
        let port = end
            .get(2..4)
            .map_or(0, |p| u16::from_be_bytes([p[0], p[1]]));
        if port != 0 {
            self.icmp.ident.store(port, Relaxed);
        }
        *lock(&self.local) = end.to_vec();
        Ok(())
    }

    pub(super) fn icmp_connect(&self, end: &[u8]) -> Result<(), i64> {
        let mut h = to_host(end, self.domain)?;
        crate::ports::route(&mut h, true).or_else(|e| match e {
            e if e == -EHOSTUNREACH => Ok(Route::Outside),
            e => Err(e),
        })?;
        *lock(&self.pair) = end.to_vec();
        Ok(())
    }

    pub(super) fn icmp_name(&self) -> Address {
        let port = if self.is_raw() {
            self.protocol as u16
        } else {
            self.icmp.ident()
        };
        let bound = lock(&self.local).clone();
        let ip = bound.get(..).filter(|b| !b.is_empty()).map(split);
        let ip = match (ip, self.domain) {
            (Some((a, _)), AF_INET6) => IpAddr::V6(a.into()),
            (Some((a, _)), _) => IpAddr::V4([a[0], a[1], a[2], a[3]].into()),
            (None, AF_INET6) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            (None, _) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        };
        guest_address(self.domain, ip, port)
    }

    fn icmp_ttl(&self) -> u8 {
        let option = if self.domain == AF_INET6 {
            (41, 16)
        } else {
            (0, 2)
        };
        lock(&self.stored)
            .get(&option)
            .and_then(|v| v.first().copied())
            .filter(|&t| t != 0 && t != 255)
            .unwrap_or(64)
    }

    pub(super) fn icmp_send(&self, data: &[u8], destination: Option<&[u8]>) -> Result<usize, i64> {
        let end = match destination {
            Some(d) => d.to_vec(),
            None => lock(&self.pair).clone(),
        };
        if end.is_empty() {
            return Err(-EDESTADDRREQ);
        }
        let request = if self.domain == AF_INET6 { 128 } else { 8 };
        let raw = self.is_raw();
        // A datagram socket only asks for echoes; anything else from a raw one goes nowhere.
        if data.len() < 8 || data[0] != request {
            return match raw {
                true => Ok(data.len()),
                false => Err(-EINVAL),
            };
        }
        let mut packet = data.to_vec();
        if !raw {
            packet[4..6].copy_from_slice(&self.icmp.ident().to_be_bytes());
        }
        let mut h = to_host(&end, self.domain)?;
        let (to, _) = crate::ports::address_of(&h).ok_or(-EINVAL)?;
        let route = crate::ports::route(&mut h, true);
        let port = port_of(&self.name_host()?);
        let own = if to.is_loopback() {
            to
        } else {
            crate::ports::own_address(to).unwrap_or(match to {
                IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
            })
        };
        let n = data.len();
        match route {
            Ok(Route::Outside) => {
                let ttl = self.icmp_ttl();
                std::thread::spawn(move || {
                    if let Some(reply) = echo(to, &packet[8..], ttl) {
                        deliver(port, raw, own, &packet, &reply);
                    }
                });
            }
            Ok(_) => {
                let reply = Reply {
                    from: to,
                    ttl: 64,
                    error: None,
                };
                deliver(port, raw, own, &packet, &reply);
            }
            // Nobody has that address: the container's own stack says so.
            Err(e) if e == -EHOSTUNREACH => {
                let kind = if to.is_ipv6() { (1, 3) } else { (3, 1) };
                let reply = Reply {
                    from: own,
                    ttl: 64,
                    error: Some(kind),
                };
                deliver(port, raw, own, &packet, &reply);
            }
            Err(e) => return Err(e),
        }
        Ok(n)
    }

    pub(super) fn icmp_recv(
        &self,
        buf: &mut [u8],
        flags: u32,
    ) -> Result<(usize, usize, Address), i64> {
        let peek = if flags & MSG_PEEK != 0 {
            ws::MSG_PEEK
        } else {
            0
        };
        let mut frame = vec![0u8; MAX_DATAGRAM];
        let (total, _) = self.blocking(false, flags, || self.receive(&mut frame, peek))?;
        if total < HEADER {
            return Err(-EAGAIN);
        }
        let from = Ipv6Addr::from(<[u8; 16]>::try_from(&frame[..16]).expect("16 bytes"));
        let from = from.to_ipv4_mapped().map_or(IpAddr::V6(from), IpAddr::V4);
        TTL.set(Some(frame[16]));
        let body = &frame[HEADER..total];
        let n = body.len().min(buf.len());
        buf[..n].copy_from_slice(&body[..n]);
        Ok((n, body.len(), guest_address(self.domain, from, 0)))
    }
}
