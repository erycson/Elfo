//! Socket syscalls: they read and write the guest's structures.

use super::errno::*;
use crate::files::netlink::AF_NETLINK;
use crate::files::socket::{
    AF_UNIX, MSG_TRUNC, SOCK_DGRAM, SOCK_SEQPACKET, SOCK_STREAM, Socket, sctp,
};
use crate::{files, mem};
use std::sync::Arc;
use std::sync::atomic::Ordering;

const SOCK_NONBLOCK: u64 = 0o4000;
const SOCK_CLOEXEC: u64 = 0o2000000;
const MAX_ADDRESS: u64 = 128;
const UIO_MAXIOV: u64 = 1024;
const NETLINK_KOBJECT_UEVENT: u32 = 15;
const MAX_MESSAGE: u64 = 1 << 24;
const SOL_SOCKET: u32 = 1;
const SCM_RIGHTS: u32 = 1;
const SCM_CREDENTIALS: u32 = 2;
const MSG_CTRUNC: u32 = 0x8;
const MSG_CMSG_CLOEXEC: u64 = 0x4000_0000;
const SCM_MAX_FD: usize = 253;
const MSG_WAITFORONE: u64 = 0x10000;

fn ret<T>(r: Result<T, i64>, ok: impl FnOnce(T) -> i64) -> i64 {
    r.map_or_else(|e| e, ok)
}

fn get(fd: u64) -> Result<Arc<Socket>, i64> {
    match files::socket(fd) {
        Some(s) => Ok(s),
        None if files::getfl(fd).is_ok() => Err(-ENOTSOCK),
        None => Err(-EBADF),
    }
}

/// # Safety
/// `ptr` points to `len` bytes of the guest.
unsafe fn bytes<'a>(ptr: u64, len: u64) -> &'a mut [u8] {
    if len == 0 {
        return &mut [];
    }
    // SAFETY: guaranteed by the caller.
    unsafe { mem::slice_mut(ptr, len as usize) }
}

fn read_address(ptr: u64, len: u64) -> Result<Vec<u8>, i64> {
    if len as u32 as u64 > MAX_ADDRESS {
        return Err(-EINVAL);
    }
    if ptr == 0 {
        return Err(-EFAULT);
    }
    // SAFETY: guest sockaddr with `len` bytes.
    Ok(unsafe { bytes(ptr, len as u32 as u64) }.to_vec())
}

/// Writes the address respecting the space in `*plen`, which receives the real size.
fn write_address(end: &[u8], ptr: u64, plen: u64) {
    if ptr == 0 || plen == 0 {
        return;
    }
    // SAFETY: guest socklen_t and buffer.
    unsafe {
        let fits = (mem::read(plen, 4) as usize).min(end.len());
        bytes(ptr, fits as u64).copy_from_slice(&end[..fits]);
        mem::write(plen, 4, end.len() as u64);
    }
}

fn install(s: Socket, flags: u64) -> i64 {
    s.without_wait
        .store(flags & SOCK_NONBLOCK != 0, Ordering::Relaxed);
    files::install_socket(Arc::new(s), flags & SOCK_CLOEXEC != 0)
}

pub fn socket(domain: u64, kind: u64, protocol: u64) -> i64 {
    let flags = kind & (SOCK_NONBLOCK | SOCK_CLOEXEC);
    let kind_only = (kind & !(SOCK_NONBLOCK | SOCK_CLOEXEC)) as u32;
    let s = if domain as u16 == AF_NETLINK && protocol as u32 == NETLINK_KOBJECT_UEVENT {
        // The udev monitor: a container may open it and hears nothing on it. It is a netlink
        // socket that nothing is ever queued on.
        Socket::new(AF_NETLINK, kind_only, 0).map(|mut s| {
            s.protocol = NETLINK_KOBJECT_UEVENT;
            s
        })
    } else {
        Socket::new(domain as u16, kind_only, protocol as u32)
    };
    ret(s, |s| install(s, flags))
}

pub fn socketpair(domain: u64, kind: u64, protocol: u64, output: u64) -> i64 {
    let flags = kind & (SOCK_NONBLOCK | SOCK_CLOEXEC);
    let kind = (kind & !flags) as u32;
    if domain as u16 != AF_UNIX {
        return -EOPNOTSUPP;
    }
    if protocol != 0 || !matches!(kind, SOCK_STREAM | SOCK_DGRAM | SOCK_SEQPACKET) {
        return -EPROTONOSUPPORT;
    }
    if output == 0 {
        return -EFAULT;
    }
    let (a, b) = match Socket::pair(kind) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let x = install(a, flags);
    if x < 0 {
        return x;
    }
    let y = install(b, flags);
    if y < 0 {
        files::close(x as u64);
        return y;
    }
    // SAFETY: guest int[2].
    unsafe {
        mem::write(output, 4, x as u64);
        mem::write(output + 4, 4, y as u64);
    }
    0
}

pub fn bind(fd: u64, end: u64, len: u64) -> i64 {
    ret(
        get(fd).and_then(|s| s.bind(&read_address(end, len)?)),
        |()| 0,
    )
}

pub fn connect(fd: u64, end: u64, len: u64) -> i64 {
    ret(
        get(fd).and_then(|s| s.connect(&read_address(end, len)?)),
        |()| 0,
    )
}

pub fn listen(fd: u64, queue: u64) -> i64 {
    ret(get(fd).and_then(|s| s.listen(queue as i32)), |()| 0)
}

pub fn accept(fd: u64, end: u64, plen: u64, flags: u64) -> i64 {
    if flags & !(SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
        return -EINVAL;
    }
    ret(get(fd).and_then(|s| s.accept()), |(new, from)| {
        write_address(&from, end, plen);
        install(new, flags)
    })
}

pub fn shutdown(fd: u64, como: u64) -> i64 {
    ret(get(fd).and_then(|s| s.shutdown(como)), |()| 0)
}

pub fn getsockname(fd: u64, end: u64, plen: u64) -> i64 {
    ret(get(fd).and_then(|s| s.name()), |e| {
        write_address(&e, end, plen);
        0
    })
}

pub fn getpeername(fd: u64, end: u64, plen: u64) -> i64 {
    ret(get(fd).and_then(|s| s.name_pair()), |e| {
        write_address(&e, end, plen);
        0
    })
}

pub fn sendto(fd: u64, buf: u64, len: u64, flags: u64, end: u64, elen: u64) -> i64 {
    let r = get(fd).and_then(|s| {
        let destination = (end != 0).then(|| read_address(end, elen)).transpose()?;
        if len != 0 && buf == 0 {
            return Err(-EFAULT);
        }
        // SAFETY: guest buffer.
        let data = unsafe { bytes(buf, len.min(MAX_MESSAGE)) };
        s.send(data, flags as u32, destination.as_deref())
    });
    ret(r, |n| n as i64)
}

pub fn recvfrom(fd: u64, buf: u64, len: u64, flags: u64, end: u64, plen: u64) -> i64 {
    let r = get(fd).and_then(|s| {
        if len != 0 && buf == 0 {
            return Err(-EFAULT);
        }
        // SAFETY: guest buffer.
        let destination = unsafe { bytes(buf, len.min(MAX_MESSAGE)) };
        let r = s.recv(destination, flags as u32);
        files::discard_received();
        r
    });
    ret(r, |(n, total, from)| {
        if !from.is_empty() {
            write_address(&from, end, plen);
        } else if plen != 0 {
            // SAFETY: guest socklen_t.
            unsafe { mem::write(plen, 4, 0) };
        }
        if flags as u32 & MSG_TRUNC != 0 {
            total as i64
        } else {
            n as i64
        }
    })
}

/// Blocks (base, size) of an iovec vector.
fn blocks(iov: u64, cnt: u64) -> Result<Vec<(u64, u64)>, i64> {
    if cnt > UIO_MAXIOV {
        return Err(-EMSGSIZE);
    }
    if cnt != 0 && iov == 0 {
        return Err(-EFAULT);
    }
    let v: Vec<(u64, u64)> = (0..cnt)
        // SAFETY: guest iovec vector with `cnt` entries.
        .map(|i| unsafe { (mem::read(iov + 16 * i, 8), mem::read(iov + 16 * i + 8, 8)) })
        .collect();
    if v.iter().map(|b| b.1).fold(0, u64::saturating_add) > MAX_MESSAGE {
        return Err(-EMSGSIZE);
    }
    Ok(v)
}

pub fn join(v: &[(u64, u64)]) -> Vec<u8> {
    let mut data = Vec::new();
    for &(base, len) in v {
        // SAFETY: guest block.
        data.extend_from_slice(unsafe { bytes(base, len) });
    }
    data
}

pub fn spread(v: &[(u64, u64)], mut data: &[u8]) {
    for &(base, len) in v {
        let n = data.len().min(len as usize);
        // SAFETY: writable guest block.
        unsafe { bytes(base, n as u64) }.copy_from_slice(&data[..n]);
        data = &data[n..];
    }
}

/// writev on a socket: a single message.
pub fn writev(s: &Socket, iov: u64, cnt: u64) -> i64 {
    ret(
        blocks(iov, cnt).and_then(|v| s.send(&join(&v), 0, None)),
        |n| n as i64,
    )
}

/// readv on a socket: a single message, spread across the blocks.
pub fn readv(s: &Socket, iov: u64, cnt: u64) -> i64 {
    let r = blocks(iov, cnt).and_then(|v| {
        let mut data = vec![0u8; v.iter().map(|b| b.1 as usize).sum()];
        let (n, _, _) = s.recv(&mut data, 0)?;
        files::discard_received();
        spread(&v, &data[..n]);
        Ok(n)
    });
    ret(r, |n| n as i64)
}

/// Fields of struct msghdr.
fn fields(msg: u64) -> Result<[u64; 6], i64> {
    if msg == 0 {
        return Err(-EFAULT);
    }
    // SAFETY: guest 56-byte struct msghdr.
    Ok(unsafe {
        [
            mem::read(msg, 8),
            mem::read(msg + 8, 4),
            mem::read(msg + 16, 8),
            mem::read(msg + 24, 8),
            mem::read(msg + 32, 8),
            mem::read(msg + 40, 8),
        ]
    })
}

/// Whether this process may send `[pid, uid, gid]` as its credentials: its own pid, and ids it
/// has, unless it holds the capability over each.
fn may_sign([pid, uid, gid]: [u32; 3]) -> bool {
    const CAP_SETGID: usize = 6;
    const CAP_SETUID: usize = 7;
    const CAP_SYS_ADMIN: usize = 21;
    let ids = crate::cred::ids();
    (pid == crate::tree::my() || crate::caps::has(CAP_SYS_ADMIN))
        && (ids[..3].contains(&uid) || crate::caps::has(CAP_SETUID))
        && (ids[3..].contains(&gid) || crate::caps::has(CAP_SETGID))
}

/// The descriptors of the `SCM_RIGHTS` control messages, and the credentials of
/// `SCM_CREDENTIALS`.
fn descriptors(control: u64, len: u64) -> Result<(Vec<u64>, Option<[u32; 3]>), i64> {
    let mut fds = Vec::new();
    let mut signature = None;
    let mut p = 0;
    while control != 0 && p + 16 <= len {
        // SAFETY: struct cmsghdr inside the guest's control buffer.
        let (n, level, kind) = unsafe {
            (
                mem::read(control + p, 8),
                mem::read(control + p + 8, 4) as u32,
                mem::read(control + p + 12, 4) as u32,
            )
        };
        if n < 16 || n > len - p {
            return Err(-EINVAL);
        }
        if level == SOL_SOCKET && kind == SCM_RIGHTS {
            for i in 0..(n - 16) / 4 {
                // SAFETY: inside the cmsg.
                fds.push(unsafe { mem::read(control + p + 16 + 4 * i, 4) });
            }
        }
        if level == SOL_SOCKET && kind == SCM_CREDENTIALS {
            if n != 28 {
                return Err(-EINVAL);
            }
            // SAFETY: struct ucred, inside the cmsg.
            let who = [0, 4, 8].map(|at| unsafe { mem::read(control + p + 16 + at, 4) as u32 });
            if !may_sign(who) {
                return Err(-EPERM);
            }
            signature = Some(who);
        }
        p += n.next_multiple_of(8);
    }
    if fds.len() > SCM_MAX_FD {
        return Err(-EINVAL);
    }
    Ok((fds, signature))
}

/// `sctp_sndrcvinfo` or `sctp_sndinfo` of a message being sent.
fn sending(control: u64, len: u64) -> sctp::Sending {
    let mut info = sctp::Sending::default();
    let mut p = 0;
    while control != 0 && p + 16 <= len {
        // SAFETY: struct cmsghdr inside the guest's control buffer.
        let (n, level, kind) = unsafe {
            (
                mem::read(control + p, 8),
                mem::read(control + p + 8, 4) as u32,
                mem::read(control + p + 12, 4) as u32,
            )
        };
        if n < 16 || n > len - p {
            break;
        }
        // SAFETY: the offsets are inside the cmsg, checked against its length.
        let field = |at: u64, size: usize| unsafe { mem::read(control + p + 16 + at, size) };
        match (level, kind) {
            (sctp::IPPROTO_SCTP, 1) if n >= 48 => {
                info = sctp::Sending {
                    stream: field(0, 2) as u16,
                    flags: field(4, 2) as u16,
                    ppid: field(8, 4) as u32,
                    assoc: field(28, 4) as u32,
                };
            }
            (sctp::IPPROTO_SCTP, 2) if n >= 32 => {
                info = sctp::Sending {
                    stream: field(0, 2) as u16,
                    flags: field(2, 2) as u16,
                    ppid: field(4, 4) as u32,
                    assoc: field(12, 4) as u32,
                };
            }
            _ => {}
        }
        p += n.next_multiple_of(8);
    }
    info
}

/// The control messages that go with an SCTP read.
fn write_sctp(r: &sctp::Received, control: u64, len: u64) -> (u64, u64) {
    let (mut used, mut mark) = (0, 0);
    if r.notification {
        return (used, mark);
    }
    let stream = u32::from(r.stream);
    let flags = u32::from(r.flags);
    let sndrcv = [stream, flags, r.ppid, 0, 0, 0, 0, r.assoc];
    let rcvinfo = [stream, flags, r.ppid, 0, 0, 0, r.assoc];
    for (wanted, kind, words) in [(r.sndrcv, 1u32, &sndrcv[..]), (r.rcvinfo, 3, &rcvinfo[..])] {
        if !wanted {
            continue;
        }
        let n = 16 + 4 * words.len() as u64;
        if control == 0 || used + n > len {
            mark = u64::from(MSG_CTRUNC);
            continue;
        }
        // SAFETY: fits in the guest's `len` bytes.
        unsafe {
            let p = control + used;
            mem::write(p, 8, n);
            mem::write(p + 8, 4, u64::from(sctp::IPPROTO_SCTP));
            mem::write(p + 12, 4, u64::from(kind));
            for (i, &d) in words.iter().enumerate() {
                mem::write(p + 16 + 4 * i as u64, 4, u64::from(d));
            }
        }
        used = (used + n.next_multiple_of(8)).min(len);
    }
    (used, mark)
}

/// Writes the control of a received message: returns the size used and `MSG_CTRUNC`, if it fits
/// less than what came.
fn write_control(s: &Socket, control: u64, len: u64, flags: u64) -> (u64, u64) {
    let (mut used, mut mark) = (0, 0);
    let put = |kind: u32, data: &[u32], used: &mut u64| {
        let n = 16 + 4 * data.len() as u64;
        // SAFETY: fits in `len` (checked by the caller).
        unsafe {
            let p = control + *used;
            mem::write(p, 8, n);
            mem::write(p + 8, 4, u64::from(SOL_SOCKET));
            mem::write(p + 12, 4, u64::from(kind));
            for (i, &d) in data.iter().enumerate() {
                mem::write(p + 16 + 4 * i as u64, 4, u64::from(d));
            }
        }
        *used = (*used + n.next_multiple_of(8)).min(len);
    };
    let space = if control == 0 { 0 } else { len };
    if let Some(who) = s.sender_credentials() {
        if space >= 28 {
            put(SCM_CREDENTIALS, &who, &mut used);
        } else {
            mark = u64::from(MSG_CTRUNC);
        }
    }
    if let Some((level, kind, ttl)) = s.ttl_cmsg() {
        if space >= used + 24 {
            // SAFETY: fits in `len`, checked above.
            unsafe {
                let p = control + used;
                mem::write(p, 8, 20);
                mem::write(p + 8, 4, u64::from(level));
                mem::write(p + 12, 4, u64::from(kind));
                mem::write(p + 16, 4, u64::from(ttl));
            }
            used += 24;
        } else {
            mark = u64::from(MSG_CTRUNC);
        }
    }
    let fit = space.saturating_sub(used).saturating_sub(16) / 4;
    let (fds, cut) = files::install_received(fit as usize, flags & MSG_CMSG_CLOEXEC != 0);
    if !fds.is_empty() {
        let fds: Vec<u32> = fds.iter().map(|&f| f as u32).collect();
        put(SCM_RIGHTS, &fds, &mut used);
    }
    if cut {
        mark = u64::from(MSG_CTRUNC);
    }
    (used, mark)
}

fn send_msg(s: &Socket, msg: u64, flags: u64) -> Result<usize, i64> {
    let [name, nlen, iov, cnt, control, clen] = fields(msg)?;
    let (fds, signature) = if s.domain == AF_UNIX {
        descriptors(control, clen)?
    } else {
        Default::default()
    };
    let destination = (name != 0 && nlen != 0)
        .then(|| read_address(name, nlen))
        .transpose()?;
    let data = join(&blocks(iov, cnt)?);
    if s.protocol == sctp::IPPROTO_SCTP {
        sctp::sending(sending(control, clen));
    }
    if !fds.is_empty() {
        // On a stream the descriptors are attached to one byte; with no data, nothing goes.
        if s.kind == SOCK_STREAM && data.is_empty() {
            return Ok(0);
        }
        files::attach_descriptors(&fds, s.peer_root(destination.as_deref()))?;
    }
    files::scm_rights::sign(signature);
    let r = s.send(&data, flags as u32, destination.as_deref());
    files::scm_rights::sign(None);
    files::scm_rights::leftover();
    r
}

fn receive_msg(s: &Socket, msg: u64, flags: u64) -> Result<(usize, usize), i64> {
    let [name, _, iov, cnt, control, clen] = fields(msg)?;
    let v = blocks(iov, cnt)?;
    let mut data = vec![0u8; v.iter().map(|b| b.1 as usize).sum()];
    files::scm_rights::came_from(None);
    let (n, total, from) = s.recv(&mut data, flags as u32)?;
    spread(&v, &data[..n]);
    if name != 0 {
        if from.is_empty() {
            // SAFETY: msg_namelen.
            unsafe { mem::write(msg + 8, 4, 0) };
        } else {
            write_address(&from, name, msg + 8);
        }
    }
    let mut mark = if total > n { u64::from(MSG_TRUNC) } else { 0 };
    let (used, cut) = match sctp::received().filter(|_| s.protocol == sctp::IPPROTO_SCTP) {
        Some(r) => {
            if r.end {
                mark |= u64::from(sctp::MSG_EOR);
            }
            if r.notification {
                mark |= u64::from(sctp::MSG_NOTIFICATION);
            }
            write_sctp(&r, control, clen)
        }
        None => write_control(s, control, clen, flags),
    };
    // SAFETY: msg_controllen and msg_flags.
    unsafe {
        mem::write(msg + 40, 8, used);
        mem::write(msg + 48, 4, mark | cut);
    }
    Ok((n, total))
}

pub fn sendmsg(fd: u64, msg: u64, flags: u64) -> i64 {
    ret(get(fd).and_then(|s| send_msg(&s, msg, flags)), |n| n as i64)
}

pub fn recvmsg(fd: u64, msg: u64, flags: u64) -> i64 {
    ret(
        get(fd).and_then(|s| receive_msg(&s, msg, flags)),
        |(n, total)| {
            if flags as u32 & MSG_TRUNC != 0 {
                total as i64
            } else {
                n as i64
            }
        },
    )
}

/// sendmmsg: struct mmsghdr is 64 bytes (msghdr + msg_len).
pub fn sendmmsg(fd: u64, vector: u64, n: u64, flags: u64) -> i64 {
    let s = match get(fd) {
        Ok(s) => s,
        Err(e) => return e,
    };
    for i in 0..n.min(UIO_MAXIOV) {
        let msg = vector + 64 * i;
        match send_msg(&s, msg, flags) {
            // SAFETY: msg_len.
            Ok(k) => unsafe { mem::write(msg + 56, 4, k as u64) },
            Err(e) => return if i == 0 { e } else { i as i64 },
        }
    }
    n.min(UIO_MAXIOV) as i64
}

/// recvmmsg. The deadline follows the socket's SO_RCVTIMEO.
pub fn recvmmsg(fd: u64, vector: u64, n: u64, flags: u64) -> i64 {
    let s = match get(fd) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let mut current = flags;
    for i in 0..n.min(UIO_MAXIOV) {
        let msg = vector + 64 * i;
        match receive_msg(&s, msg, current) {
            // SAFETY: msg_len.
            Ok((k, _)) => unsafe { mem::write(msg + 56, 4, k as u64) },
            Err(e) => return if i == 0 { e } else { i as i64 },
        }
        if flags & MSG_WAITFORONE != 0 {
            current |= u64::from(crate::files::socket::MSG_DONTWAIT);
        }
    }
    n.min(UIO_MAXIOV) as i64
}

pub fn setsockopt(fd: u64, level: u64, name: u64, value: u64, len: u64) -> i64 {
    let r = get(fd).and_then(|s| {
        if len > 1024 {
            return Err(-EINVAL);
        }
        if len != 0 && value == 0 {
            return Err(-EFAULT);
        }
        // SO_ATTACH_FILTER and SO_DETACH_FILTER of the udev monitor: there is nothing to filter.
        if s.protocol == NETLINK_KOBJECT_UEVENT
            && s.domain == AF_NETLINK
            && level == u64::from(SOL_SOCKET)
            && matches!(name, 26 | 27)
        {
            return Ok(());
        }
        // SAFETY: guest value.
        s.setsockopt(level as u32, name as u32, unsafe { bytes(value, len) })
    });
    ret(r, |()| 0)
}

pub fn getsockopt(fd: u64, level: u64, name: u64, value: u64, plen: u64) -> i64 {
    let r = get(fd).and_then(|s| {
        // The options of SCTP read the buffer: it names the association and the address.
        if level == 132 && s.is_sctp() && value != 0 && plen != 0 {
            // SAFETY: guest socklen_t and buffer.
            let input = unsafe { bytes(value, mem::read(plen, 4).min(4096)) };
            s.sctp_getsockopt(name as u32, input)
        } else {
            s.getsockopt(level as u32, name as u32)
        }
    });
    ret(r, |v| {
        if value == 0 || plen == 0 {
            return -EFAULT;
        }
        // SAFETY: guest socklen_t and buffer.
        unsafe {
            let fits = (mem::read(plen, 4) as usize).min(v.len());
            bytes(value, fits as u64).copy_from_slice(&v[..fits]);
            mem::write(plen, 4, fits as u64);
        }
        0
    })
}
