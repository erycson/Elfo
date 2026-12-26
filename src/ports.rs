//! Container network ports. The guest sees its own ports (two containers
//! can listen on 80 at the same time); on the host each one becomes a real port:
//!
//! - published (`ports: "8080:80"`): guest port 80 is host port 8080;
//! - unpublished: the system picks a free port, and only the container reaches it, through 80.
//!
//! The guest -> real table is in the memory the container's processes share (`tree`). The
//! reverse (real -> guest) lives in each process: `fork` inherits it, and the addresses the guest
//! sees (getsockname, accept, recvfrom) show its own port.

use crate::ipam::Cidr;
use crate::section;
use crate::shape::{Name, fixed, shared};
use crate::sys::errno::{EHOSTUNREACH, ENETUNREACH};
use crate::tree;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, Ordering, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// A published port (`-p [ip:]host:guest[/proto]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Port {
    pub host: u16,
    pub guest: u16,
    pub udp: bool,
    /// No Windows program speaks SCTP, so nothing listens on the host for it and TCP's port of
    /// the same number stays free: other containers find it (`files::socket::sctp`).
    pub sctp: bool,
    /// Host address it is bound to; empty is every address.
    pub ip: String,
}

impl Port {
    pub fn proto(&self) -> &'static str {
        match (self.udp, self.sctp) {
            (true, _) => "udp",
            (_, true) => "sctp",
            _ => "tcp",
        }
    }

    /// Address as `docker ps` shows it.
    pub fn shown_ip(&self) -> &str {
        if self.ip.is_empty() {
            "0.0.0.0"
        } else {
            &self.ip
        }
    }

    /// One entry of the `ports` field of the process record: `host:guest:proto:ip`.
    pub fn field(&self) -> String {
        format!("{}:{}:{}:{}", self.host, self.guest, self.proto(), self.ip)
    }
}

/// The ports the first process of the container picked, for the processes it starts.
pub const VAR_PORTS: &str = "ELFO_PORTS";

/// A host port that is free now (Docker's ephemeral port for `-p 80` and `-P`).
fn free_port(ip: &str, udp: bool) -> Option<u16> {
    let ip = if ip.is_empty() { "0.0.0.0" } else { ip };
    let ip: std::net::IpAddr = ip.parse().ok()?;
    let addr = if udp {
        std::net::UdpSocket::bind((ip, 0)).ok()?.local_addr().ok()?
    } else {
        std::net::TcpListener::bind((ip, 0))
            .ok()?
            .local_addr()
            .ok()?
    };
    Some(addr.port())
}

/// Gives every port without a host port a free one; with `all`, also publishes each entry of
/// `exposed` (`80/tcp`, `53/udp`, `8000-8005`) that is not published yet.
pub fn assign(ports: &mut Vec<Port>, exposed: &[String], all: bool) -> Result<(), String> {
    if all {
        for e in exposed {
            let (range, proto) = e.split_once('/').unwrap_or((e, "tcp"));
            let (a, z) = range.split_once('-').unwrap_or((range, range));
            let bad = || format!("expose: invalid port: {e}");
            let a: u16 = a.parse().map_err(|_| bad())?;
            let z: u16 = z.parse().map_err(|_| bad())?;
            let (udp, sctp) = (proto == "udp", proto == "sctp");
            for guest in a..=z {
                if !ports
                    .iter()
                    .any(|p| p.guest == guest && p.udp == udp && p.sctp == sctp)
                {
                    ports.push(Port {
                        host: 0,
                        guest,
                        udp,
                        sctp,
                        ip: String::new(),
                    });
                }
            }
        }
    }
    for p in ports.iter_mut().filter(|p| p.host == 0) {
        p.host = free_port(&p.ip, p.udp)
            .ok_or_else(|| format!("ports: no free host port for {}", p.guest))?;
    }
    Ok(())
}

/// The `ports` field of the process record.
pub fn from_field(text: &str) -> Vec<Port> {
    text.split(',')
        .filter_map(|x| {
            let mut it = x.splitn(4, ':');
            let host = it.next()?.parse().ok()?;
            let guest = it.next()?.parse().ok()?;
            let proto = it.next();
            Some(Port {
                host,
                guest,
                udp: proto == Some("udp"),
                sctp: proto == Some("sctp"),
                ip: it.next().unwrap_or("").to_string(),
            })
        })
        .collect()
}

static PUBLISHED: Mutex<Vec<Port>> = Mutex::new(Vec::new());
/// `network_mode: host`: the guest's ports are the host's.
static HOST: AtomicBool = AtomicBool::new(false);

/// The container shares the machine's network (`--network host`).
pub fn host_network() -> bool {
    HOST.load(Relaxed)
}
/// `none` and `internal`: the guest only reaches its own container.
static CLOSED: AtomicBool = AtomicBool::new(false);
/// The project's service network: services reach each other by name. Each service has the
/// address `127.77.0.<n>` (n = its position, from 1); a connect to it goes to the real port
/// that the service published in a table every container of the project can read.
const ENTRIES: usize = 2048;

/// The source ports of the connections between containers: which container made each one, per
/// protocol (TCP, then UDP). The server's side shows that container's address instead of the
/// loopback the bytes really come from.
const SOURCES: usize = 2 << 16;

/// Flag of a source: the container connected to its own loopback.
pub const OWN_LOOPBACK: u16 = 0x8000;

#[repr(C)]
struct Entry {
    /// `service << 16 | guest port`; 0 is a free entry. Claimed first, then `real` is set.
    key: std::sync::atomic::AtomicU32,
    real: std::sync::atomic::AtomicU32,
}

/// What the section of a project holds: the entries, and what [`source`] tells of each port.
#[repr(C)]
struct Frame {
    entries: [Entry; ENTRIES],
    sources: [AtomicU16; SOURCES],
}
shared!(Entry { key, real });
shared!(Frame { entries, sources });
// Every version since 0.2.3 has this format: the services of a project find each other's ports.
fixed!(Frame = 0xda35_92c8_2f63_001b);

struct Network {
    service: u32,
    project: u64,
    frame: *const Frame,
    /// The listeners on the loopback, which only the containers of one namespace reach: a
    /// section of its own, with the same layout.
    local: *const Frame,
}

// SAFETY: the shared memory is only touched through atomics and lives as long as the process.
unsafe impl Send for Network {}
unsafe impl Sync for Network {}

static NETWORK: Mutex<Option<Network>> = Mutex::new(None);

fn project_name_hash(project: &str) -> u64 {
    project.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, c| {
        (h ^ u64::from(c)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The name of `project`'s network: two stores may hold projects of the same name, whose
/// services never meet.
pub fn project_key(project: &str) -> String {
    if project.is_empty() {
        return String::new();
    }
    let home = crate::store::home();
    format!("{}|{project}", home.to_string_lossy().to_lowercase())
}

fn share(name: &str) -> Option<*const Frame> {
    let name = Name::fixed(&format!("net-{:016x}", project_name_hash(name)));
    section::share::<Frame>(&name).map(|(frame, _)| frame)
}

/// Joins the project's network as service number `service` (from 1); 0 means no project.
pub fn join_project(project: &str, service: u32) {
    if project.is_empty() || service == 0 {
        *NETWORK.lock().expect("ports") = None;
        return;
    }
    let (Some(frame), Some(local)) = (share(project), share(&format!("{project}\0lo"))) else {
        return;
    };
    *NETWORK.lock().expect("ports") = Some(Network {
        service,
        project: project_name_hash(project),
        frame,
        local,
    });
}

/// Before the container that owns number `service` starts: nothing listens in its namespace.
/// The sections stay open in this process, which lives as long as the container.
pub fn forget(project: &str, service: u32) {
    if project.is_empty() || service == 0 {
        return;
    }
    for frame in [share(project), share(&format!("{project}\0lo"))]
        .into_iter()
        .flatten()
    {
        // SAFETY: a view of a frame, never unmapped.
        for e in unsafe { &(*frame).entries } {
            if e.key.load(Ordering::SeqCst) >> 16 & 0x3fff == service {
                e.real.store(0, Ordering::SeqCst);
            }
        }
    }
}

fn sources(n: &Network) -> &[AtomicU16] {
    // SAFETY: the view is of a frame and is never unmapped.
    unsafe { &(*n.frame).sources }
}

fn entries(n: &Network) -> &[Entry] {
    // SAFETY: as in `sources`.
    unsafe { &(*n.frame).entries }
}

fn local_entries(n: &Network) -> &[Entry] {
    // SAFETY: as in `sources`.
    unsafe { &(*n.local).entries }
}

thread_local! {
    static SCTP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// While it lives, the ports this thread asks about are SCTP's, which TCP's do not collide
/// with. No host client speaks SCTP over our TCP, so nothing is published for them.
pub struct SctpSpace(bool);

pub fn sctp_space() -> SctpSpace {
    SctpSpace(SCTP.replace(true))
}

impl Drop for SctpSpace {
    fn drop(&mut self) {
        SCTP.set(self.0);
    }
}

fn sctp() -> bool {
    SCTP.get()
}

/// Publishes that this service's guest port `guest` is the host port `real`, to the others or,
/// for a `private` one, to the containers of its namespace.
fn publish(guest: u16, real: u16, udp: bool, private: bool) {
    // The number in the shared table is now of who started again.
    if detached() {
        return;
    }
    let guard = NETWORK.lock().expect("ports");
    let Some(n) = guard.as_ref() else { return };
    // A server's port is nobody's source port.
    sources(n)[usize::from(udp) << 16 | usize::from(real)].store(0, Ordering::SeqCst);
    let key = table_key(n.service, guest, udp);
    let (table, other) = if private {
        (local_entries(n), entries(n))
    } else {
        (entries(n), local_entries(n))
    };
    // It listens in one way or the other.
    if let Some(e) = other.iter().find(|e| e.key.load(Ordering::SeqCst) == key) {
        e.real.store(0, Ordering::SeqCst);
    }
    for e in table {
        let k = e.key.load(Ordering::SeqCst);
        if k == key
            || (k == 0
                && e.key
                    .compare_exchange(0, key, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok())
        {
            e.real.store(u32::from(real), Ordering::SeqCst);
            return;
        }
    }
}

/// Entry of the shared table: UDP and TCP have separate ports (bit 30 marks UDP).
fn table_key(service: u32, guest: u16, udp: bool) -> u32 {
    u32::from(sctp()) << 31 | u32::from(udp) << 30 | service << 16 | u32::from(guest)
}

/// Host port of service `service`'s guest port, if it is listening.
fn lookup(service: u32, guest: u16, udp: bool) -> Option<u16> {
    if detached() {
        return None;
    }
    let guard = NETWORK.lock().expect("ports");
    let n = guard.as_ref()?;
    listening(entries(n), table_key(service, guest, udp))
}

fn listening(table: &[Entry], key: u32) -> Option<u16> {
    table
        .iter()
        .find(|e| e.key.load(Ordering::SeqCst) == key)
        .map(|e| e.real.load(Ordering::SeqCst))
        .filter(|&r| r != 0)
        .map(|r| r as u16)
}

/// Host port of what listens on `guest` in this container's network namespace, in whichever of
/// its containers.
fn in_namespace(guest: u16, udp: bool) -> Option<u16> {
    if HOST.load(Relaxed) || detached() {
        return None;
    }
    let guard = NETWORK.lock().expect("ports");
    let n = guard.as_ref()?;
    let key = table_key(n.service, guest, udp);
    listening(local_entries(n), key).or_else(|| listening(entries(n), key))
}

/// Whether another container of this network namespace holds guest port `guest`: Linux refuses
/// it to a second socket, on the loopback or on any address. The host ports behind them differ,
/// so Windows would not. An entry stays after its socket closes: only one still bound counts.
pub fn held_elsewhere(guest: u16, udp: bool) -> bool {
    if HOST.load(Relaxed) || detached() {
        return false;
    }
    let theirs: Vec<u16> = {
        let guard = NETWORK.lock().expect("ports");
        let Some(n) = guard.as_ref() else {
            return false;
        };
        let key = table_key(n.service, guest, udp);
        [local_entries(n), entries(n)]
            .into_iter()
            .filter_map(|table| listening(table, key))
            .collect()
    };
    // What this container had there itself, Windows answers for.
    let own = real_known(guest, udp);
    theirs
        .into_iter()
        .filter(|&real| own != Some(real))
        .any(|real| bound(real, udp))
}

/// Whether a socket has the host port `real`, on a loopback address or on every address.
fn bound(real: u16, udp: bool) -> bool {
    ["0.0.0.0", "127.0.0.1", "::1"].into_iter().any(|ip| {
        let tried = if udp {
            std::net::UdpSocket::bind((ip, real)).map(drop)
        } else {
            std::net::TcpListener::bind((ip, real)).map(drop)
        };
        tried.is_err_and(|e| e.kind() == std::io::ErrorKind::AddrInUse)
    })
}

/// The container and guest port that listen on the host port `real`.
fn served_by(real: u16, udp: bool) -> Option<(u32, u16)> {
    let guard = NETWORK.lock().expect("ports");
    let n = guard.as_ref()?;
    entries(n).iter().chain(local_entries(n)).find_map(|e| {
        let key = e.key.load(Ordering::SeqCst);
        let same = key != 0
            && (key >> 30 & 1 != 0) == udp
            && e.real.load(Ordering::SeqCst) == u32::from(real);
        same.then_some((key >> 16 & 0x3fff, key as u16))
    })
}

/// The name (see `shape::Name`) of a section of memory of this network namespace: the containers that share their
/// network share it.
pub fn namespace_name(what: &str) -> String {
    match NETWORK.lock().expect("ports").as_ref() {
        Some(n) => format!("{what}-{:016x}-{}", n.project, n.service),
        None => format!("{what}-tree-{}", tree::root()),
    }
}

/// This container's number on the networks; 0 is none.
pub fn my_service() -> u32 {
    NETWORK
        .lock()
        .expect("ports")
        .as_ref()
        .map_or(0, |n| n.service)
}

/// Records that the connection from host port `real` comes from this container. `flags` is
/// `OWN_LOOPBACK` or 0.
pub fn source(real: u16, udp: bool, flags: u16) {
    let guard = NETWORK.lock().expect("ports");
    let Some(n) = guard.as_ref() else { return };
    sources(n)[usize::from(udp) << 16 | usize::from(real)]
        .store(n.service as u16 | flags, Ordering::SeqCst);
    // A server that had this port is gone.
    for e in entries(n).iter().chain(local_entries(n)) {
        let key = e.key.load(Ordering::SeqCst);
        if key != 0 && (key >> 30 & 1 != 0) == udp {
            let _ = e
                .real
                .compare_exchange(u32::from(real), 0, Ordering::SeqCst, Ordering::SeqCst);
        }
    }
}

/// The container that connected from host port `real`, with its flags. A TCP record is
/// consumed: the port may be anybody's next.
fn source_of(real: u16, udp: bool) -> Option<u16> {
    let guard = NETWORK.lock().expect("ports");
    let n = guard.as_ref()?;
    let cell = &sources(n)[usize::from(udp) << 16 | usize::from(real)];
    let v = if udp {
        cell.load(Ordering::SeqCst)
    } else {
        cell.swap(0, Ordering::SeqCst)
    };
    (v != 0).then_some(v)
}

/// Where Docker's embedded DNS server answers on user-defined networks.
pub const DNS: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 11);

/// What a destination is to the container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// Beyond the container networks.
    Outside,
    /// The container's own loopback.
    Loopback,
    /// The container's own address on a network.
    Own,
    /// Another container.
    Peer,
    /// The gateway of a network: the machine that runs the containers.
    Gateway,
    /// The embedded DNS server.
    Dns,
}

/// The address and port of a Windows `sockaddr_in`/`sockaddr_in6`; a mapped IPv4 address is
/// given as IPv4.
pub fn address_of(h: &[u8]) -> Option<(IpAddr, u16)> {
    let port = u16::from_be_bytes([*h.get(2)?, *h.get(3)?]);
    let ip = match u16::from_le_bytes([h[0], h[1]]) {
        2 if h.len() >= 8 => IpAddr::V4(Ipv4Addr::new(h[4], h[5], h[6], h[7])),
        10 | 23 if h.len() >= 24 => {
            let a = Ipv6Addr::from(<[u8; 16]>::try_from(&h[8..24]).expect("16 bytes"));
            a.to_ipv4_mapped().map_or(IpAddr::V6(a), IpAddr::V4)
        }
        _ => return None,
    };
    Some((ip, port))
}

/// Writes `ip` into a sockaddr of either family; an IPv6 one takes IPv4 in the mapped form.
pub fn set_address(h: &mut [u8], ip: IpAddr) -> bool {
    let six = matches!(h.first(), Some(10 | 23)) && h.len() >= 24;
    match ip {
        IpAddr::V4(a) if six => h[8..24].copy_from_slice(&a.to_ipv6_mapped().octets()),
        IpAddr::V4(a) if h.len() >= 8 => h[4..8].copy_from_slice(&a.octets()),
        IpAddr::V6(a) if six => h[8..24].copy_from_slice(&a.octets()),
        _ => return false,
    }
    true
}

fn loopback_like(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
    }
}

/// A host port where nothing listens, held so that nothing can: what reaches it is refused.
fn dead_port(udp: bool) -> u16 {
    static DEAD: [OnceLock<u16>; 2] = [const { OnceLock::new() }; 2];
    *DEAD[usize::from(udp)].get_or_init(|| crate::files::socket::hold_port(udp))
}

/// A refusal from this TCP host port is certain: no need to ask again.
pub fn is_dead(real: u16) -> bool {
    real == dead_port(false)
}

/// Where a `connect` or `sendto` goes: rewrites the Windows sockaddr `h` to the real address,
/// or says why Linux would fail.
pub fn route(h: &mut [u8], udp: bool) -> Result<Route, i64> {
    let Some((ip, port)) = address_of(h) else {
        return Ok(Route::Outside);
    };
    if ip == IpAddr::V4(DNS) && port == 53 && nics().iter().any(|n| n.dns) {
        // Answered inside the loader.
        return Ok(Route::Dns);
    }
    let own = is_own(ip);
    // 127.77.0.<n>: the address of service <n> of a project without address records.
    let numbered = match ip {
        IpAddr::V4(a) if a.octets()[..3] == [127, 77, 0] && a.octets()[3] != 0 => {
            Some(u32::from(a.octets()[3]))
        }
        _ => None,
    };
    if let Some(service) = numbered.or_else(|| crate::files::etc::peer_at(ip))
        && !own
        && my_service() != 0
        && !isolated()
    {
        // A published port, or the port a peer used to write to us.
        let real = lookup(service, port, udp).unwrap_or_else(|| {
            let wrote = udp && source_peek(port, true) == Some(service as u16);
            if wrote { port } else { dead_port(udp) }
        });
        h[2..4].copy_from_slice(&real.to_be_bytes());
        set_address(h, loopback_like(ip));
        return Ok(Route::Peer);
    }
    if ip.is_loopback() || ip.is_unspecified() {
        h[2..4].copy_from_slice(&for_connection(port, udp).to_be_bytes());
        return Ok(Route::Loopback);
    }
    if own {
        h[2..4].copy_from_slice(&for_connection(port, udp).to_be_bytes());
        set_address(h, loopback_like(ip));
        return Ok(Route::Own);
    }
    let nics = nics();
    // `host-gateway` is the default bridge's, whatever network the container is on.
    let gateway = nics.iter().any(|n| {
        n.gw4.is_some_and(|g| IpAddr::V4(g) == ip) || n.gw6.is_some_and(|g| IpAddr::V6(g) == ip)
    }) || ip == IpAddr::V4(HOST_GATEWAY)
        && (HOST.load(Relaxed) || !is_closed() && !nics.is_empty());
    if is_closed() {
        // An internal network reaches its gateway, and nothing beyond.
        if !gateway {
            return Err(-ENETUNREACH);
        }
    }
    if gateway {
        set_address(h, loopback_like(ip));
        return Ok(Route::Gateway);
    }
    // An address of one of our subnets that nobody has does not answer ARP.
    if nics
        .iter()
        .any(|n| n.v4.is_some_and(|c| c.contains(ip)) || n.v6.is_some_and(|c| c.contains(ip)))
    {
        return Err(-EHOSTUNREACH);
    }
    // Without IPv6 the container has no route for it.
    if ip.is_ipv6() && !nics.is_empty() && nics.iter().all(|n| n.v6.is_none()) {
        return Err(-ENETUNREACH);
    }
    Ok(Route::Outside)
}

/// What `host-gateway` stands for in `--add-host` and `extra_hosts`.
pub const HOST_GATEWAY: Ipv4Addr = Ipv4Addr::new(172, 17, 0, 1);

/// An address this machine has.
pub fn of_machine(ip: IpAddr) -> bool {
    std::net::UdpSocket::bind((ip, 0)).is_ok()
}

/// Whether what `route` found for the guest's destination `end` (a host `sockaddr`, not yet
/// rewritten) is a program of the machine, outside the containers: through the gateway, at an
/// address of the machine or, with the host's network, on its loopback.
pub fn to_machine(end: &[u8], route: Route, udp: bool) -> bool {
    let Some((ip, port)) = address_of(end) else {
        return false;
    };
    match route {
        Route::Gateway => true,
        Route::Outside => !ip.is_multicast() && !ip.is_unspecified() && of_machine(ip),
        // Its own listeners are inside.
        Route::Loopback => HOST.load(Relaxed) && real_known(port, udp).is_none(),
        _ => false,
    }
}

fn source_peek(real: u16, udp: bool) -> Option<u16> {
    let guard = NETWORK.lock().expect("ports");
    let n = guard.as_ref()?;
    let v = sources(n)[usize::from(udp) << 16 | usize::from(real)].load(Ordering::SeqCst);
    (v != 0).then_some(v & !OWN_LOOPBACK)
}

/// `ip` is one of the container's addresses on its networks.
pub fn is_own(ip: IpAddr) -> bool {
    nics()
        .iter()
        .any(|n| n.v4.is_some_and(|c| c.addr == ip) || n.v6.is_some_and(|c| c.addr == ip))
}

/// The address of this container of the family of `like`.
pub fn own_address(like: IpAddr) -> Option<IpAddr> {
    let nics = nics();
    match like {
        IpAddr::V4(_) => nics.iter().find_map(|n| n.v4.map(|c| c.addr)),
        IpAddr::V6(_) => nics.iter().find_map(|n| n.v6.map(|c| c.addr)),
    }
}

/// What the guest must see for data that really came from `h` over the loopback: the sender's
/// address and port, and this container's address it wrote to. `local` is our guest port.
/// `None`: the sender is what `h` says.
pub fn seen(h: &[u8], local: u16, udp: bool) -> Option<(IpAddr, u16, Option<IpAddr>)> {
    let (ip, port) = address_of(h)?;
    let mine = my_service();
    if !ip.is_loopback() || mine == 0 {
        return None;
    }
    let of = |service: u32, like: IpAddr| {
        if service == mine {
            own_address(like)
        } else {
            crate::files::etc::address_of_peer(service, like.is_ipv6())
        }
    };
    // A reply from a server: its real port is one of the table's.
    if udp && let Some((service, guest)) = served_by(port, true) {
        // Another process of the namespace, on the loopback: its guest port.
        if service == mine {
            return Some((ip, guest, None));
        }
        return Some((of(service, ip)?, guest, own_address(ip)));
    }
    match source_of(port, udp) {
        Some(v) if v & OWN_LOOPBACK != 0 => None,
        Some(v) => Some((of(u32::from(v), ip)?, port, own_address(ip))),
        // Nobody of ours: the machine itself, through a published port, which a container
        // sees as its gateway.
        None => {
            let published = PUBLISHED
                .lock()
                .expect("ports")
                .iter()
                .any(|p| p.guest == local && p.udp == udp && p.sctp == sctp());
            let nics = nics();
            let gateway = match ip {
                IpAddr::V4(_) => nics.iter().find_map(|n| n.gw4.map(IpAddr::V4)),
                IpAddr::V6(_) => nics.iter().find_map(|n| n.gw6.map(IpAddr::V6)),
            };
            published
                .then(|| gateway.map(|g| (g, port, own_address(ip))))
                .flatten()
        }
    }
}

/// An interface of the container besides the loopback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Nic {
    pub name: String,
    pub mac: [u8; 6],
    pub mtu: u32,
    pub v4: Option<Cidr>,
    pub gw4: Option<Ipv4Addr>,
    pub v6: Option<Cidr>,
    pub gw6: Option<Ipv6Addr>,
    /// A user-defined network: the embedded DNS server answers.
    pub dns: bool,
}

impl Nic {
    /// The form of the peers file, which updates a running container's interfaces.
    pub fn field(&self) -> String {
        let text = |x: Option<String>| x.unwrap_or_default();
        format!(
            "{}|{}|{}|{}|{}|{}|{}|{}",
            self.name,
            self.mac.map(|b| format!("{b:02x}")).join(":"),
            self.mtu,
            text(self.v4.map(|c| c.to_string())),
            text(self.gw4.map(|c| c.to_string())),
            text(self.v6.map(|c| c.to_string())),
            text(self.gw6.map(|c| c.to_string())),
            u8::from(self.dns),
        )
    }

    pub fn from_field(t: &str) -> Option<Nic> {
        let mut f = t.split('|');
        let name = f.next()?.to_string();
        let mut mac = [0; 6];
        for (m, x) in mac.iter_mut().zip(f.next()?.split(':')) {
            *m = u8::from_str_radix(x, 16).ok()?;
        }
        Some(Nic {
            name,
            mac,
            mtu: f.next()?.parse().ok()?,
            v4: Cidr::parse(f.next()?),
            gw4: f.next()?.parse().ok(),
            v6: Cidr::parse(f.next()?),
            gw6: f.next()?.parse().ok(),
            dns: f.next()? == "1",
        })
    }
}

/// The container's interfaces; empty with the host's network.
static NICS: Mutex<Vec<Nic>> = Mutex::new(Vec::new());

pub fn set_nics(nics: Vec<Nic>) {
    *NICS.lock().expect("ports") = nics;
}

pub fn nics() -> Vec<Nic> {
    if detached() {
        return Vec::new();
    }
    NICS.lock().expect("ports").clone()
}

static ISOLATED: AtomicBool = AtomicBool::new(false);

/// `--network none`: the container has no interface of its own.
pub fn isolate() {
    ISOLATED.store(true, Relaxed);
}

/// The network reaches nothing beyond the containers (`none`, `internal`).
pub fn is_closed() -> bool {
    CLOSED.load(Relaxed) || detached()
}

pub fn isolated() -> bool {
    ISOLATED.load(Relaxed) || detached()
}

static BACK: Mutex<Option<HashMap<(u16, bool), u16>>> = Mutex::new(None);

/// The container whose network this one joined stopped or started again. As with Docker, this one
/// stays in the namespace that is left, which has only the loopback, until it is started again.
/// Every process of the container sees it.
pub fn detach() {
    // No listener is on guest port 0: its place in the container's table says this.
    cell(0, false).store(1, Relaxed);
}

fn detached() -> bool {
    tree::port_table().is_some() && cell(0, false).load(Relaxed) != 0
}

/// Where the host port behind guest port `guest` is kept.
fn cell(guest: u16, udp: bool) -> &'static AtomicU16 {
    // Without a process table (unit tests) the process keeps its own.
    static ALONE: [AtomicU16; tree::PORTS] = [const { AtomicU16::new(0) }; tree::PORTS];
    static OF_SCTP: [AtomicU16; 1 << 16] = [const { AtomicU16::new(0) }; 1 << 16];
    // Its listeners are known to the process and its threads (and to all through the network).
    if sctp() {
        return &OF_SCTP[usize::from(guest)];
    }
    let table = tree::port_table().unwrap_or(&ALONE);
    &table[usize::from(udp) << 16 | usize::from(guest)]
}

/// The kinds of listener serving TCP guest port `guest` over AF_UNIX (`files::socket::beside`).
pub fn beside(guest: u16) -> &'static AtomicU8 {
    static ALONE: [AtomicU8; 1 << 16] = [const { AtomicU8::new(0) }; 1 << 16];
    &tree::beside_table().unwrap_or(&ALONE)[usize::from(guest)]
}

/// Starts a container: (host port, guest port) pairs and the network mode.
pub fn start(published: &[Port], network: crate::compose::Network) {
    let host = network == crate::compose::Network::Host;
    CLOSED.store(
        matches!(
            network,
            crate::compose::Network::None | crate::compose::Network::Internal
        ),
        Relaxed,
    );
    *PUBLISHED.lock().expect("ports") = published.to_vec();
    HOST.store(host, Relaxed);
    *BACK.lock().expect("ports") = None;
}

/// Only the loopback and the project's network are reached from now on.
pub fn close() {
    CLOSED.store(true, Relaxed);
}

fn real_known(guest: u16, udp: bool) -> Option<u16> {
    Some(cell(guest, udp).load(Relaxed)).filter(|&real| real != 0)
}

/// Host port for a guest `bind` to its own loopback: never the published one.
pub fn to_bind_private(guest: u16, udp: bool) -> u16 {
    if HOST.load(Relaxed) {
        guest
    } else {
        real_known(guest, udp).unwrap_or(0)
    }
}

/// Host port for a guest `bind` on port `guest` (0 = the system picks).
pub fn to_bind(guest: u16, udp: bool) -> u16 {
    if HOST.load(Relaxed) {
        return guest;
    }
    if let Some(r) = real_known(guest, udp) {
        return r;
    }
    published(guest, udp).map_or(0, |p| p.host)
}

/// Host address a published port is bound to (`-p 127.0.0.1:8080:80`), when the guest listens on
/// every address: the host address of the same family, as a Windows `sockaddr`.
pub fn bind_address(h: &mut [u8], guest: u16, udp: bool) {
    if HOST.load(Relaxed) {
        return;
    }
    let ip = published(guest, udp).map(|p| p.ip).unwrap_or_default();
    // A Windows `sockaddr_in` is family 2, a `sockaddr_in6` family 23 (28 bytes).
    let v6 = h.len() >= 28 && h[0..2] == [23, 0];
    match (ip.parse::<std::net::IpAddr>(), h.len()) {
        (Ok(std::net::IpAddr::V4(a)), 28..) if v6 && h[8..24] == [0; 16] => {
            // A dual-stack socket takes an IPv4 address in its mapped form.
            h[18..20].copy_from_slice(&[0xff, 0xff]);
            h[20..24].copy_from_slice(&a.octets());
        }
        (Ok(std::net::IpAddr::V4(a)), 16..) if !v6 && h[4..8] == [0; 4] => {
            h[4..8].copy_from_slice(&a.octets())
        }
        (Ok(std::net::IpAddr::V6(a)), 28..) if v6 && h[8..24] == [0; 16] => {
            h[8..24].copy_from_slice(&a.octets())
        }
        _ => {}
    }
}

/// The host port guest port `guest` is reachable on from outside, if it is.
pub fn outside_port(guest: u16, udp: bool) -> Option<u16> {
    if HOST.load(Relaxed) {
        return Some(guest);
    }
    published(guest, udp).map(|p| p.host)
}

/// The publication of SCTP guest port `guest`.
pub fn published_sctp(guest: u16) -> Option<Port> {
    PUBLISHED
        .lock()
        .expect("ports")
        .iter()
        .find(|p| p.guest == guest && p.sctp)
        .cloned()
}

/// The publication of TCP or UDP guest port `guest`.
fn published(guest: u16, udp: bool) -> Option<Port> {
    if sctp() {
        return None;
    }
    PUBLISHED
        .lock()
        .expect("ports")
        .iter()
        .find(|p| p.guest == guest && p.udp == udp && !p.sctp)
        .cloned()
}

/// The port the container's own connections reach `guest` on, when something already listens.
pub fn inside_port(guest: u16, udp: bool) -> Option<u16> {
    real_known(guest, udp)
}

/// A second host port the guest sees as `guest` (the socket outside the AppContainer).
pub fn alias(real: u16, guest: u16, udp: bool) {
    BACK.lock()
        .expect("ports")
        .get_or_insert_with(HashMap::new)
        .insert((real, udp), guest);
}

/// The `bind` succeeded: `real` is the host port the guest sees as `guest`.
pub fn register(guest: u16, real: u16, udp: bool, private: bool) {
    // A server bound to the loopback is not reached by the other containers.
    publish(guest, real, udp, private);
    cell(guest, udp).store(real, Relaxed);
    if guest != real {
        BACK.lock()
            .expect("ports")
            .get_or_insert_with(HashMap::new)
            .insert((real, udp), guest);
    }
}

/// Host port to look up when the guest connects to `guest` in its own container.
pub fn for_connection(guest: u16, udp: bool) -> u16 {
    real_known(guest, udp)
        .or_else(|| in_namespace(guest, udp))
        .unwrap_or(guest)
}

/// Port the guest sees for a real host port.
pub fn from_real(real: u16, udp: bool) -> u16 {
    BACK.lock()
        .expect("ports")
        .as_ref()
        .and_then(|m| m.get(&(real, udp)).copied())
        .unwrap_or(real)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests share the global tables: one at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn round_trip() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let tcp = Port {
            host: 18080,
            guest: 80,
            udp: false,
            sctp: false,
            ip: String::new(),
        };
        let udp = Port {
            host: 18053,
            guest: 53,
            udp: true,
            sctp: false,
            ip: "127.0.0.1".into(),
        };
        start(&[tcp, udp], crate::compose::Network::Bridge);
        assert_eq!(to_bind(80, false), 18080);
        assert_eq!(to_bind(80, true), 0);
        assert_eq!(to_bind(53, true), 18053);
        assert_eq!(to_bind(53, false), 0);
        let mut h = vec![0u8; 16];
        h[..2].copy_from_slice(&2u16.to_le_bytes());
        bind_address(&mut h, 53, true);
        assert_eq!(h[4..8], [127, 0, 0, 1]);
        let mut h = vec![0u8; 16];
        bind_address(&mut h, 80, false);
        assert_eq!(h[4..8], [0; 4]);
        register(80, 18080, false, false);
        register(9000, 51234, false, false);
        assert_eq!(to_bind(9000, false), 51234);
        assert_eq!(to_bind(9000, true), 0);
        assert_eq!(for_connection(9000, false), 51234);
        assert_eq!(for_connection(7, false), 7);
        assert_eq!(from_real(51234, false), 9000);
        assert_eq!(from_real(51234, true), 51234);
        assert_eq!(from_real(1, false), 1);
        start(&[], crate::compose::Network::Host);
        assert_eq!(to_bind(80, false), 80);
        let p = Port {
            host: 1,
            guest: 2,
            udp: true,
            sctp: false,
            ip: "::1".into(),
        };
        assert_eq!(from_field(&p.field()), [p]);
    }

    fn host(ip: [u8; 4]) -> Vec<u8> {
        let mut h = vec![0u8; 16];
        h[..2].copy_from_slice(&2u16.to_le_bytes());
        h[2..4].copy_from_slice(&80u16.to_be_bytes());
        h[4..8].copy_from_slice(&ip);
        h
    }

    #[test]
    fn closed_network_rejects_non_local() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        start(&[], crate::compose::Network::Internal);
        assert_eq!(route(&mut host([8, 8, 8, 8]), false), Err(-101));
        assert_eq!(route(&mut host([127, 0, 0, 1]), false), Ok(Route::Loopback));
        start(&[], crate::compose::Network::Bridge);
        assert_eq!(route(&mut host([8, 8, 8, 8]), false), Ok(Route::Outside));
    }

    #[test]
    fn subnet_addresses() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        start(&[], crate::compose::Network::Bridge);
        let nic = Nic::from_field(
            "eth0|02:42:ac:12:00:02|1500|172.18.0.2/16|172.18.0.1|fd00::2/64|fd00::1|1",
        )
        .expect("interface");
        assert_eq!(Nic::from_field(&nic.field()), Some(nic.clone()));
        set_nics(vec![nic]);
        let mut h = host([172, 18, 0, 2]);
        assert_eq!(route(&mut h, false), Ok(Route::Own));
        assert_eq!(h[4..8], [127, 0, 0, 1]);
        assert_eq!(route(&mut host([172, 18, 0, 1]), false), Ok(Route::Gateway));
        assert_eq!(route(&mut host([172, 18, 9, 9]), false), Err(-113));
        assert_eq!(
            route(&mut host([127, 0, 0, 11]), false),
            Ok(Route::Loopback)
        );
        set_nics(Vec::new());
    }
}
