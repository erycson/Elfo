//! Network interfaces for the guest: `AF_NETLINK` (NETLINK_ROUTE) and the `SIOCGIF*` ioctls.
//!
//! The guest sees what Linux would show: `lo` with index 1 and the host's active adapters as
//! `eth0`, `eth1`... The Windows names and indices do not appear.

use std::ffi::c_void;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses,
    IP_ADAPTER_ADDRESSES_LH,
};

const IFF_UP: u32 = 0x1;
const IFF_BROADCAST: u32 = 0x2;
const IFF_LOOPBACK: u32 = 0x8;
const IFF_RUNNING: u32 = 0x40;
const IFF_MULTICAST: u32 = 0x1000;

pub const AF_NETLINK: u16 = 16;

#[derive(Clone)]
pub struct Interface {
    pub name: String,
    pub index: u32,
    pub mac: [u8; 6],
    pub mtu: u32,
    pub flags: u32,
    pub v4: Vec<([u8; 4], u8)>,
    pub v6: Vec<([u8; 16], u8)>,
}

fn mask(prefix: u8) -> [u8; 4] {
    (u32::MAX
        .checked_shl(32 - u32::from(prefix.min(32)))
        .unwrap_or(0))
    .to_be_bytes()
}

fn broadcast(a: [u8; 4], prefix: u8) -> [u8; 4] {
    let m = u32::from_be_bytes(mask(prefix));
    (u32::from_be_bytes(a) | !m).to_be_bytes()
}

/// The interfaces as Linux would number them: `lo` first, then the active adapters.
pub fn interfaces() -> Vec<Interface> {
    let mut v = vec![Interface {
        name: "lo".into(),
        index: 1,
        mac: [0; 6],
        mtu: 65536,
        flags: IFF_UP | IFF_LOOPBACK | IFF_RUNNING,
        v4: vec![([127, 0, 0, 1], 8)],
        v6: vec![([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1], 128)],
    }];
    // `--network none` leaves only the loopback.
    if crate::ports::isolated() {
        return v;
    }
    // A container has its own interfaces, one per network.
    let nics = crate::ports::nics();
    if !nics.is_empty() {
        for (n, nic) in (2..).zip(nics) {
            let v4 = nic.v4.and_then(|c| match c.addr {
                IpAddr::V4(a) => Some((a.octets(), c.prefix)),
                IpAddr::V6(_) => None,
            });
            let mut v6 = Vec::new();
            if let Some(c) = nic.v6
                && let IpAddr::V6(a) = c.addr
            {
                v6.push((a.octets(), c.prefix));
                v6.push((crate::ipam::link_local(nic.mac).octets(), 64));
            }
            v.push(Interface {
                name: nic.name,
                index: n,
                mac: nic.mac,
                mtu: nic.mtu,
                flags: IFF_UP | IFF_BROADCAST | IFF_RUNNING | IFF_MULTICAST,
                v4: v4.into_iter().collect(),
                v6,
            });
        }
        return v;
    }
    let mut size = 16384u32;
    let mut buf: Vec<u64> = Vec::new();
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    for _ in 0..4 {
        buf.resize(size as usize / 8 + 1, 0);
        // SAFETY: buffer of `size` bytes aligned to 8.
        let r = unsafe {
            GetAdaptersAddresses(
                0,
                flags,
                std::ptr::null::<c_void>(),
                buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>(),
                &mut size,
            )
        };
        if r == 0 {
            break;
        }
        if r != 111 {
            return v;
        }
    }
    let mut p = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    let mut n = 0;
    // SAFETY: linked list filled in by GetAdaptersAddresses inside `buf`.
    unsafe {
        while !p.is_null() {
            let a = &*p;
            p = a.Next;
            // 24 = software loopback, 131 = tunnel; 1 = operational.
            if a.OperStatus != 1 || a.IfType == 24 || a.IfType == 131 {
                continue;
            }
            let mut i = Interface {
                name: format!("eth{n}"),
                index: 2 + n,
                mac: [0; 6],
                mtu: a.Mtu.min(65536),
                flags: IFF_UP | IFF_BROADCAST | IFF_RUNNING | IFF_MULTICAST,
                v4: Vec::new(),
                v6: Vec::new(),
            };
            let m = (a.PhysicalAddressLength as usize).min(6);
            i.mac[..m].copy_from_slice(&a.PhysicalAddress[..m]);
            let mut u = a.FirstUnicastAddress;
            while !u.is_null() {
                let e = &*u;
                let sa = e.Address.lpSockaddr;
                if !sa.is_null() {
                    let f = u16::from_le_bytes([*sa.cast::<u8>(), *sa.cast::<u8>().add(1)]);
                    let b = std::slice::from_raw_parts(sa.cast::<u8>(), 28);
                    if f == 2 {
                        i.v4.push((b[4..8].try_into().expect("4 bytes"), e.OnLinkPrefixLength));
                    } else if f == 23 {
                        i.v6.push((b[8..24].try_into().expect("16 bytes"), e.OnLinkPrefixLength));
                    }
                }
                u = e.Next;
            }
            n += 1;
            v.push(i);
        }
    }
    v
}

/// An entry of the main routing table.
pub struct Route {
    pub interface: String,
    pub index: u32,
    pub destination: IpAddr,
    pub prefix: u8,
    /// Unspecified for the subnet of the interface itself.
    pub gateway: IpAddr,
}

impl Route {
    fn family(&self) -> u8 {
        if self.destination.is_ipv4() { 2 } else { 10 }
    }
}

/// The main routing table of a container: each subnet on its interface, and a default route
/// per family through the first network that reaches outside. None with the host's network.
pub fn routes() -> Vec<Route> {
    let mut out: Vec<Route> = Vec::new();
    let closed = crate::ports::is_closed();
    let zero4 = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
    let zero6 = IpAddr::V6(Ipv6Addr::UNSPECIFIED);
    let (mut default4, mut default6) = (false, false);
    for (index, n) in (2..).zip(crate::ports::nics()) {
        for (subnet, gateway, zero, done) in [
            (n.v4, n.gw4.map(IpAddr::V4), zero4, &mut default4),
            (n.v6, n.gw6.map(IpAddr::V6), zero6, &mut default6),
        ] {
            let Some(subnet) = subnet else { continue };
            let mut add = |destination, prefix, gateway| {
                out.push(Route {
                    interface: n.name.clone(),
                    index,
                    destination,
                    prefix,
                    gateway,
                });
            };
            if let Some(gateway) = gateway.filter(|_| !closed && !*done) {
                add(zero, 0, gateway);
                *done = true;
            }
            add(subnet.network(), subnet.prefix, zero);
        }
    }
    // As the kernel lists them: the default first.
    out.sort_by_key(|r| (r.family(), r.prefix != 0));
    out
}

// ----------------------------------------------------------------------------------------------
// Netlink

const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const RTM_NEWLINK: u16 = 16;
const RTM_GETLINK: u16 = 18;
const RTM_NEWADDR: u16 = 20;
const RTM_GETADDR: u16 = 22;
const RTM_NEWROUTE: u16 = 24;
const RTM_GETROUTE: u16 = 26;
const NLM_F_MULTI: u16 = 2;
const NLM_F_DUMP: u16 = 0x300;
/// Each reply datagram fits in the buffer programs usually use.
const MAX_RESPONSE: usize = 3800;

fn align(n: usize) -> usize {
    (n + 3) & !3
}

fn attribute(m: &mut Vec<u8>, kind: u16, data: &[u8]) {
    m.extend_from_slice(&((4 + data.len()) as u16).to_le_bytes());
    m.extend_from_slice(&kind.to_le_bytes());
    m.extend_from_slice(data);
    m.resize(align(m.len()), 0);
}

fn message(kind: u16, flags: u16, seq: u32, pid: u32, body: &[u8]) -> Vec<u8> {
    let mut m = ((16 + body.len()) as u32).to_le_bytes().to_vec();
    m.extend_from_slice(&kind.to_le_bytes());
    m.extend_from_slice(&flags.to_le_bytes());
    m.extend_from_slice(&seq.to_le_bytes());
    m.extend_from_slice(&pid.to_le_bytes());
    m.extend_from_slice(body);
    m.resize(align(m.len()), 0);
    m
}

fn name_c(s: &str) -> Vec<u8> {
    let mut v = s.as_bytes().to_vec();
    v.push(0);
    v
}

fn new_link(i: &Interface, seq: u32, pid: u32, flags: u16) -> Vec<u8> {
    let mut c = vec![0u8, 0];
    c.extend_from_slice(&(if i.index == 1 { 772u16 } else { 1 }).to_le_bytes());
    c.extend_from_slice(&(i.index as i32).to_le_bytes());
    c.extend_from_slice(&i.flags.to_le_bytes());
    c.extend_from_slice(&u32::MAX.to_le_bytes());
    attribute(&mut c, 3, &name_c(&i.name));
    attribute(&mut c, 4, &i.mtu.to_le_bytes());
    attribute(&mut c, 13, &1000u32.to_le_bytes());
    attribute(&mut c, 16, &[if i.index == 1 { 0 } else { 6 }]);
    attribute(&mut c, 1, &i.mac);
    attribute(&mut c, 2, &if i.index == 1 { [0; 6] } else { [0xff; 6] });
    message(RTM_NEWLINK, flags, seq, pid, &c)
}

fn new_address(i: &Interface, family: u8, end: &[u8], prefix: u8, seq: u32, pid: u32) -> Vec<u8> {
    // Host, link or universe.
    let scope = if i.index == 1 {
        254u8
    } else if family == 10 && end.starts_with(&[0xfe, 0x80]) {
        253
    } else {
        0
    };
    // IFA_F_PERMANENT: not an address that was leased.
    let mut c = vec![family, prefix, 0x80, scope];
    c.extend_from_slice(&i.index.to_le_bytes());
    attribute(&mut c, 1, end);
    attribute(&mut c, 2, end);
    attribute(&mut c, 3, &name_c(&i.name));
    if family == 2 && i.index != 1 {
        let a: [u8; 4] = end.try_into().expect("4 bytes");
        attribute(&mut c, 4, &broadcast(a, prefix));
    }
    message(RTM_NEWADDR, NLM_F_MULTI, seq, pid, &c)
}

fn new_route(r: &Route, seq: u32, pid: u32) -> Vec<u8> {
    let bytes = |a: IpAddr| match a {
        IpAddr::V4(a) => a.octets().to_vec(),
        IpAddr::V6(a) => a.octets().to_vec(),
    };
    let direct = r.gateway.is_unspecified();
    // Main table; set at boot (3) or by the kernel (2); link or universe scope; unicast.
    let (protocol, scope) = if direct { (2u8, 253u8) } else { (3, 0) };
    let mut c = vec![
        r.family(),
        r.prefix,
        0,
        0,
        254,
        protocol,
        scope,
        1,
        0,
        0,
        0,
        0,
    ];
    attribute(&mut c, 15, &254u32.to_le_bytes());
    if r.prefix != 0 {
        attribute(&mut c, 1, &bytes(r.destination));
    }
    if !direct {
        attribute(&mut c, 5, &bytes(r.gateway));
    }
    attribute(&mut c, 4, &r.index.to_le_bytes());
    message(RTM_NEWROUTE, NLM_F_MULTI, seq, pid, &c)
}

/// Packs messages into datagrams that fit in the reader's buffer.
fn pack(msgs: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let mut output: Vec<Vec<u8>> = Vec::new();
    for m in msgs {
        match output.last_mut() {
            Some(u) if u.len() + m.len() <= MAX_RESPONSE => u.extend_from_slice(&m),
            _ => output.push(m),
        }
    }
    output
}

fn error(seq: u32, pid: u32, e: i32, request: &[u8]) -> Vec<u8> {
    let mut c = (-e).to_le_bytes().to_vec();
    c.extend_from_slice(&request[..16.min(request.len())]);
    message(NLMSG_ERROR, 0, seq, pid, &c)
}

fn find_attribute(mut a: &[u8], kind: u16) -> Option<&[u8]> {
    while a.len() >= 4 {
        let len = u16::from_le_bytes([a[0], a[1]]) as usize;
        if len < 4 || len > a.len() {
            return None;
        }
        if u16::from_le_bytes([a[2], a[3]]) & 0x3fff == kind {
            return Some(&a[4..len]);
        }
        a = &a[align(len).min(a.len())..];
    }
    None
}

pub const NETLINK_SOCK_DIAG: u32 = 4;
const SOCK_DIAG_BY_FAMILY: u16 = 20;
const AF_UNIX_DIAG: u8 = 1;
const UNIX_DIAG_NAME: u16 = 0;
const UNIX_DIAG_RQLEN: u16 = 4;

/// Answers a `sock_diag` dump (`ss`): the sockets of one family and protocol.
pub fn diag(request: &[u8], pid: u32) -> Vec<Vec<u8>> {
    if request.len() < 24 {
        return Vec::new();
    }
    let kind = u16::from_le_bytes([request[4], request[5]]);
    let seq = u32::from_le_bytes(request[8..12].try_into().expect("4 bytes"));
    let (family, protocol) = (request[16], request[17]);
    if kind != SOCK_DIAG_BY_FAMILY || !matches!(family, 1 | 2 | 10) {
        return vec![error(seq, pid, 95, &request[..16])];
    }
    let states = u32::from_le_bytes(request[20..24].try_into().expect("4 bytes"));
    let mut r: Vec<Vec<u8>> = Vec::new();
    for e in super::socket::table::entries() {
        if e.family != u16::from(family) || states & 1 << e.state == 0 {
            continue;
        }
        let mut body = Vec::new();
        if family == AF_UNIX_DIAG {
            body.extend_from_slice(&[family, e.kind, e.state, 0]);
            body.extend_from_slice(&(e.ino as u32).to_le_bytes());
            body.extend_from_slice(&[0xff; 8]);
            if !e.path.is_empty() {
                attribute(&mut body, UNIX_DIAG_NAME, &e.path);
            }
            let send = if e.state == super::socket::table::LISTEN {
                e.backlog
            } else {
                e.tx
            };
            let mut queues = e.rx.to_le_bytes().to_vec();
            queues.extend_from_slice(&send.to_le_bytes());
            attribute(&mut body, UNIX_DIAG_RQLEN, &queues);
        } else {
            if e.protocol != u32::from(protocol) {
                continue;
            }
            body.extend_from_slice(&[family, e.state, 0, 0]);
            body.extend_from_slice(&e.local_port.to_be_bytes());
            body.extend_from_slice(&e.remote_port.to_be_bytes());
            body.extend_from_slice(&e.local);
            body.extend_from_slice(&e.remote);
            body.extend_from_slice(&0u32.to_le_bytes());
            body.extend_from_slice(&[0xff; 8]);
            // expires, rqueue, wqueue: for a listener, what waits and its backlog.
            body.extend_from_slice(&[0; 4]);
            body.extend_from_slice(&e.rx.to_le_bytes());
            let send = if e.state == super::socket::table::LISTEN {
                e.backlog
            } else {
                e.tx
            };
            body.extend_from_slice(&send.to_le_bytes());
            body.extend_from_slice(&e.uid.to_le_bytes());
            body.extend_from_slice(&(e.ino as u32).to_le_bytes());
        }
        r.push(message(SOCK_DIAG_BY_FAMILY, NLM_F_MULTI, seq, pid, &body));
    }
    r.push(message(
        NLMSG_DONE,
        NLM_F_MULTI,
        seq,
        pid,
        &0i32.to_le_bytes(),
    ));
    pack(r)
}

/// Answers what a program wrote to a NETLINK_ROUTE socket; each item is a datagram.
pub fn reply(request: &[u8], pid: u32) -> Vec<Vec<u8>> {
    let all = interfaces();
    let mut output = Vec::new();
    let mut rest = request;
    while rest.len() >= 16 {
        let len = u32::from_le_bytes(rest[..4].try_into().expect("4 bytes")) as usize;
        if len < 16 || len > rest.len() {
            break;
        }
        let m = &rest[..len];
        rest = &rest[align(len).min(rest.len())..];
        let kind = u16::from_le_bytes([m[4], m[5]]);
        let flags = u16::from_le_bytes([m[6], m[7]]);
        let seq = u32::from_le_bytes(m[8..12].try_into().expect("4 bytes"));
        let body = &m[16..];
        let mut r: Vec<Vec<u8>> = Vec::new();
        let dump = flags & NLM_F_DUMP == NLM_F_DUMP;
        match kind {
            RTM_GETLINK if dump => {
                r.extend(all.iter().map(|i| new_link(i, seq, pid, NLM_F_MULTI)));
            }
            RTM_GETLINK => {
                let index = body
                    .get(4..8)
                    .map_or(0, |b| i32::from_le_bytes(b.try_into().expect("4 bytes")));
                let name = body.get(16..).and_then(|a| find_attribute(a, 3)).map(|n| {
                    String::from_utf8_lossy(n.strip_suffix(&[0]).unwrap_or(n)).into_owned()
                });
                match all
                    .iter()
                    .find(|i| i.index as i32 == index || name.as_deref() == Some(i.name.as_str()))
                {
                    Some(i) => r.push(new_link(i, seq, pid, 0)),
                    None => {
                        output.push(error(seq, pid, 19, m));
                        continue;
                    }
                }
            }
            RTM_GETADDR => {
                let family = body.first().copied().unwrap_or(0);
                for i in &all {
                    if family == 0 || family == 2 {
                        for (a, p) in &i.v4 {
                            r.push(new_address(i, 2, a, *p, seq, pid));
                        }
                    }
                    if family == 0 || family == 10 {
                        for (a, p) in &i.v6 {
                            r.push(new_address(i, 10, a, *p, seq, pid));
                        }
                    }
                }
            }
            RTM_GETROUTE if dump => {
                let family = body.first().copied().unwrap_or(0);
                r.extend(
                    routes()
                        .iter()
                        .filter(|x| family == 0 || family == x.family())
                        .map(|x| new_route(x, seq, pid)),
                );
            }
            _ => {
                output.push(error(seq, pid, 95, m));
                continue;
            }
        }
        if dump {
            r.push(message(
                NLMSG_DONE,
                NLM_F_MULTI,
                seq,
                pid,
                &0i32.to_le_bytes(),
            ));
        }
        output.extend(pack(r));
    }
    output
}

/// `sockaddr_nl` with the given pid.
pub fn address(pid: u32) -> Vec<u8> {
    let mut e = AF_NETLINK.to_le_bytes().to_vec();
    e.extend_from_slice(&[0, 0]);
    e.extend_from_slice(&pid.to_le_bytes());
    e.extend_from_slice(&0u32.to_le_bytes());
    e
}

// ----------------------------------------------------------------------------------------------
// ioctl

pub const SIOCGIFNAME: u64 = 0x8910;
pub const SIOCGIFCONF: u64 = 0x8912;
pub const SIOCGIFFLAGS: u64 = 0x8913;
pub const SIOCGIFADDR: u64 = 0x8915;
pub const SIOCGIFBRDADDR: u64 = 0x8919;
pub const SIOCGIFNETMASK: u64 = 0x891b;
pub const SIOCGIFMETRIC: u64 = 0x891d;
pub const SIOCGIFMTU: u64 = 0x8921;
pub const SIOCGIFHWADDR: u64 = 0x8927;
pub const SIOCGIFINDEX: u64 = 0x8933;
pub const SIOCGIFTXQLEN: u64 = 0x8942;

pub fn and_interface_request(request: u64) -> bool {
    matches!(
        request,
        SIOCGIFNAME
            | SIOCGIFCONF
            | SIOCGIFFLAGS
            | SIOCGIFADDR
            | SIOCGIFBRDADDR
            | SIOCGIFNETMASK
            | SIOCGIFMETRIC
            | SIOCGIFMTU
            | SIOCGIFHWADDR
            | SIOCGIFINDEX
            | SIOCGIFTXQLEN
    )
}

const SIZE_IFREQ: usize = 40;

fn sockaddr_in(a: [u8; 4]) -> [u8; 16] {
    let mut s = [0u8; 16];
    s[..2].copy_from_slice(&2u16.to_le_bytes());
    s[4..8].copy_from_slice(&a);
    s
}

/// The `SIOCGIF*` ioctls over guest memory at `arg`. Returns 0 or -errno.
pub fn ioctl(request: u64, arg: u64) -> i64 {
    use crate::mem;
    const ENODEV: i64 = 19;
    const EADDRNOTAVAIL: i64 = 99;
    const EFAULT: i64 = 14;
    if arg == 0 {
        return -EFAULT;
    }
    let all = interfaces();
    if request == SIOCGIFCONF {
        // struct ifconf { int ifc_len; char *ifc_buf; }
        // SAFETY: guest structure.
        let (cap, buf) = unsafe { (mem::read(arg, 4) as i32, mem::read(arg + 8, 8)) };
        let mut written = 0usize;
        for i in &all {
            for (a, _) in &i.v4 {
                if buf != 0 && written + SIZE_IFREQ <= cap.max(0) as usize {
                    let mut r = [0u8; SIZE_IFREQ];
                    let n = i.name.len().min(15);
                    r[..n].copy_from_slice(&i.name.as_bytes()[..n]);
                    r[16..32].copy_from_slice(&sockaddr_in(*a));
                    // SAFETY: the guest gave `cap` bytes in `buf`.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            r.as_ptr(),
                            (buf as usize + written) as *mut u8,
                            SIZE_IFREQ,
                        );
                    }
                    written += SIZE_IFREQ;
                } else if buf == 0 {
                    written += SIZE_IFREQ;
                }
            }
        }
        // SAFETY: guest field.
        unsafe { mem::write(arg, 4, written as u64) };
        return 0;
    }
    // SAFETY: guest struct ifreq, 40 bytes.
    let req = unsafe { mem::slice(arg, SIZE_IFREQ) }.to_vec();
    let found = if request == SIOCGIFNAME {
        let ix = i32::from_le_bytes(req[16..20].try_into().expect("4 bytes"));
        all.iter().find(|i| i.index as i32 == ix)
    } else {
        let end = req[..16].iter().position(|&b| b == 0).unwrap_or(16);
        let name = String::from_utf8_lossy(&req[..end]).into_owned();
        all.iter().find(|i| i.name == name)
    };
    let Some(i) = found else { return -ENODEV };
    let mut output = [0u8; 24];
    match request {
        SIOCGIFNAME => {
            let n = i.name.len().min(15);
            // SAFETY: name at the start of the ifreq.
            unsafe {
                std::ptr::copy_nonoverlapping(i.name.as_ptr(), arg as *mut u8, n);
                *((arg as usize + n) as *mut u8) = 0;
            }
            return 0;
        }
        SIOCGIFINDEX => output[..4].copy_from_slice(&(i.index as i32).to_le_bytes()),
        SIOCGIFFLAGS => output[..2].copy_from_slice(&(i.flags as u16).to_le_bytes()),
        SIOCGIFMTU => output[..4].copy_from_slice(&i.mtu.to_le_bytes()),
        SIOCGIFMETRIC => {}
        SIOCGIFTXQLEN => output[..4].copy_from_slice(&1000u32.to_le_bytes()),
        SIOCGIFHWADDR => {
            let arp: u16 = if i.index == 1 { 772 } else { 1 };
            output[..2].copy_from_slice(&arp.to_le_bytes());
            output[2..8].copy_from_slice(&i.mac);
        }
        SIOCGIFADDR | SIOCGIFBRDADDR | SIOCGIFNETMASK => {
            let Some(&(a, p)) = i.v4.first() else {
                return -EADDRNOTAVAIL;
            };
            let v = match request {
                SIOCGIFADDR => a,
                SIOCGIFNETMASK => mask(p),
                _ => broadcast(a, p),
            };
            output[..16].copy_from_slice(&sockaddr_in(v));
        }
        _ => return -25,
    }
    // SAFETY: the ifreq union starts 16 bytes after the name.
    unsafe { std::ptr::copy_nonoverlapping(output.as_ptr(), (arg + 16) as *mut u8, 24) };
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mask_and_broadcast() {
        assert_eq!(mask(24), [255, 255, 255, 0]);
        assert_eq!(mask(0), [0, 0, 0, 0]);
        assert_eq!(broadcast([192, 168, 1, 5], 24), [192, 168, 1, 255]);
    }

    #[test]
    fn dumps_links_and_addresses() {
        let request = message(RTM_GETLINK, NLM_F_DUMP, 7, 0, &[0; 16]);
        let r = reply(&request, 99);
        let everything: Vec<u8> = r.concat();
        // The last message is the end of the dump, with the same seq.
        let n = everything.len();
        assert_eq!(
            u16::from_le_bytes([everything[n - 20 + 4], everything[n - 20 + 5]]),
            NLMSG_DONE
        );
        let request = message(RTM_GETADDR, NLM_F_DUMP, 8, 0, &[0; 8]);
        assert!(!reply(&request, 99).is_empty());
        // A nonexistent interface returns NLMSG_ERROR.
        let mut c = vec![0u8; 16];
        c[4..8].copy_from_slice(&999i32.to_le_bytes());
        let r = reply(&message(RTM_GETLINK, 1, 9, 0, &c), 99);
        assert_eq!(u16::from_le_bytes([r[0][4], r[0][5]]), NLMSG_ERROR);
    }

    #[test]
    fn has_loopback_first() {
        let v = interfaces();
        assert_eq!(v[0].name, "lo");
        assert_eq!(v[0].index, 1);
        assert!(v.iter().all(|i| !i.name.contains('{')));
    }
}
