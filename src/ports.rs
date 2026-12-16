//! Container network ports. The guest sees its own ports (two containers
//! can listen on 80 at the same time); on the host each one becomes a real port:
//!
//! - published (`ports: "8080:80"`): guest port 80 is host port 8080;
//! - unpublished: the system picks a free port, and only the container reaches it, through 80.
//!
//! The guest -> real table is in the memory the container's processes share (`tree`). The
//! reverse (real -> guest) lives in each process: `fork` inherits it, and the addresses the guest
//! sees (getsockname, accept, recvfrom) show its own port.

use crate::section;
use crate::tree;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, Ordering::Relaxed};

/// A published port (`-p [ip:]host:guest[/proto]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Port {
    pub host: u16,
    pub guest: u16,
    pub udp: bool,
    /// Host address it is bound to; empty is every address.
    pub ip: String,
}

impl Port {
    pub fn proto(&self) -> &'static str {
        if self.udp { "udp" } else { "tcp" }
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
            let udp = proto == "udp";
            for guest in a..=z {
                if !ports.iter().any(|p| p.guest == guest && p.udp == udp) {
                    ports.push(Port {
                        host: 0,
                        guest,
                        udp,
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
            Some(Port {
                host,
                guest,
                udp: it.next() == Some("udp"),
                ip: it.next().unwrap_or("").to_string(),
            })
        })
        .collect()
}

static PUBLISHED: Mutex<Vec<Port>> = Mutex::new(Vec::new());
/// `network_mode: host`: the guest's ports are the host's.
static HOST: AtomicBool = AtomicBool::new(false);
/// `none` and `internal`: the guest only reaches its own container.
static CLOSED: AtomicBool = AtomicBool::new(false);
/// The project's service network: services reach each other by name. Each service has the
/// address `127.77.0.<n>` (n = its position, from 1); a connect to it goes to the real port
/// that the service published in a table every container of the project can read.
const ENTRIES: usize = 2048;

#[repr(C)]
struct Entry {
    /// `service << 16 | guest port`; 0 is a free entry. Claimed first, then `real` is set.
    key: std::sync::atomic::AtomicU32,
    real: std::sync::atomic::AtomicU32,
}

struct Network {
    service: u32,
    frame: *const Entry,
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

/// Joins the project's network as service number `service` (from 1); 0 means no project.
pub fn join_project(project: &str, service: u32) {
    if project.is_empty() || service == 0 {
        *NETWORK.lock().expect("ports") = None;
        return;
    }
    let size = (ENTRIES * size_of::<Entry>()) as u64;
    let name = format!(r"Local\elfo-net-{:016x}", project_name_hash(project));
    let Some((sec, _)) = section::with_name(&name, size) else {
        return;
    };
    let Ok(view) = section::map(
        &sec,
        0,
        size,
        windows_sys::Win32::System::Memory::PAGE_READWRITE,
        None,
    ) else {
        return;
    };
    // The name exists only while a handle is open: this one stays until the process ends.
    std::mem::forget(sec);
    *NETWORK.lock().expect("ports") = Some(Network {
        service,
        frame: view.base as *const Entry,
    });
}

fn entries(n: &Network) -> &[Entry] {
    // SAFETY: the view holds ENTRIES entries and is never unmapped.
    unsafe { std::slice::from_raw_parts(n.frame, ENTRIES) }
}

/// Publishes that this service's guest port `guest` is the host port `real`.
fn publish(guest: u16, real: u16, udp: bool) {
    let guard = NETWORK.lock().expect("ports");
    let Some(n) = guard.as_ref() else { return };
    let key = table_key(n.service, guest, udp);
    for e in entries(n) {
        let k = e.key.load(std::sync::atomic::Ordering::SeqCst);
        if k == key
            || (k == 0
                && e.key
                    .compare_exchange(
                        0,
                        key,
                        std::sync::atomic::Ordering::SeqCst,
                        std::sync::atomic::Ordering::SeqCst,
                    )
                    .is_ok())
        {
            e.real
                .store(u32::from(real), std::sync::atomic::Ordering::SeqCst);
            return;
        }
    }
}

/// Entry of the shared table: UDP and TCP have separate ports (bit 31 marks UDP).
fn table_key(service: u32, guest: u16, udp: bool) -> u32 {
    u32::from(udp) << 31 | service << 16 | u32::from(guest)
}

/// Host port of service `service`'s guest port, if it is listening.
fn lookup(service: u32, guest: u16, udp: bool) -> Option<u16> {
    let guard = NETWORK.lock().expect("ports");
    let n = guard.as_ref()?;
    let key = table_key(service, guest, udp);
    entries(n)
        .iter()
        .find(|e| e.key.load(std::sync::atomic::Ordering::SeqCst) == key)
        .map(|e| e.real.load(std::sync::atomic::Ordering::SeqCst))
        .filter(|&r| r != 0)
        .map(|r| r as u16)
}

/// A connect to a service's address (`h` is a Windows `sockaddr_in`): the real address to use.
/// A service that is not listening gets a port nobody listens on, so the connect is refused.
pub fn route_to_service(h: &mut [u8], udp: bool) -> bool {
    if h.len() < 16 || h[0..2] != [2, 0] {
        return false;
    }
    let dest = [h[4], h[5], h[6], h[7]];
    let service = if dest[0..3] == [127, 77, 0] && dest[3] != 0 {
        u32::from(dest[3])
    } else if let Some(s) =
        crate::files::etc::route_of(&format!("{}.{}.{}.{}", dest[0], dest[1], dest[2], dest[3]))
    {
        s
    } else {
        // The container's own address is the machine itself.
        if IDENTITY
            .lock()
            .expect("ports")
            .is_some_and(|(ip, _)| ip == dest)
        {
            h[4..8].copy_from_slice(&[127, 0, 0, 1]);
        }
        return false;
    };
    if NETWORK.lock().expect("ports").is_none() {
        return false;
    }
    let guest = u16::from_be_bytes([h[2], h[3]]);
    let real = lookup(service, guest, udp).unwrap_or(1);
    h[2..4].copy_from_slice(&real.to_be_bytes());
    h[4..8].copy_from_slice(&[127, 0, 0, 1]);
    true
}

/// The container's own address and MAC (what `eth0` shows); None with the host's network.
static IDENTITY: Mutex<Option<([u8; 4], [u8; 6])>> = Mutex::new(None);

pub fn identify(ip: [u8; 4], mac: [u8; 6]) {
    *IDENTITY.lock().expect("ports") = Some((ip, mac));
}

static ISOLATED: AtomicBool = AtomicBool::new(false);

/// `--network none`: the container has no interface of its own.
pub fn isolate() {
    ISOLATED.store(true, Relaxed);
}

pub fn isolated() -> bool {
    ISOLATED.load(Relaxed)
}

static INTERFACE: Mutex<String> = Mutex::new(String::new());

/// `interface_name`: another name for `eth0`.
pub fn name_interface(name: &str) {
    *INTERFACE.lock().expect("ports") = name.to_string();
}

pub fn interface_name() -> String {
    let name = INTERFACE.lock().expect("ports").clone();
    if name.is_empty() { "eth0".into() } else { name }
}

pub fn identity() -> Option<([u8; 4], [u8; 6])> {
    *IDENTITY.lock().expect("ports")
}

static BACK: Mutex<Option<HashMap<(u16, bool), u16>>> = Mutex::new(None);

/// Where the host port behind guest port `guest` is kept.
fn cell(guest: u16, udp: bool) -> &'static AtomicU16 {
    // Without a process table (unit tests) the process keeps its own.
    static ALONE: [AtomicU16; tree::PORTS] = [const { AtomicU16::new(0) }; tree::PORTS];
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

/// Host port for a guest `bind` on port `guest` (0 = the system picks).
pub fn to_bind(guest: u16, udp: bool) -> u16 {
    if HOST.load(Relaxed) {
        return guest;
    }
    if let Some(r) = real_known(guest, udp) {
        return r;
    }
    PUBLISHED
        .lock()
        .expect("ports")
        .iter()
        .find(|p| p.guest == guest && p.udp == udp)
        .map_or(0, |p| p.host)
}

/// Host address a published port is bound to (`-p 127.0.0.1:8080:80`), when the guest listens on
/// every address: the host address of the same family, as a Windows `sockaddr`.
pub fn bind_address(h: &mut [u8], guest: u16, udp: bool) {
    if HOST.load(Relaxed) {
        return;
    }
    let ip = PUBLISHED
        .lock()
        .expect("ports")
        .iter()
        .find(|p| p.guest == guest && p.udp == udp)
        .map(|p| p.ip.clone())
        .unwrap_or_default();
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
    PUBLISHED
        .lock()
        .expect("ports")
        .iter()
        .find(|p| p.guest == guest && p.udp == udp)
        .map(|p| p.host)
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
pub fn register(guest: u16, real: u16, udp: bool) {
    publish(guest, real, udp);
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
    real_known(guest, udp).unwrap_or(guest)
}

/// Port the guest sees for a real host port.
pub fn from_real(real: u16, udp: bool) -> u16 {
    BACK.lock()
        .expect("ports")
        .as_ref()
        .and_then(|m| m.get(&(real, udp)).copied())
        .unwrap_or(real)
}

/// Closed network (`none`, `internal`): only loopback and the unspecified address; the rest is
/// `ENETUNREACH`, as on an interface with no route. Applies to every connect and sendto, and the guest
/// has no other path to the network: every syscall goes through here.
pub fn allow_destination(h: &[u8]) -> Result<(), i64> {
    if !CLOSED.load(Relaxed) || is_local(h) {
        return Ok(());
    }
    Err(-101)
}

/// Address of the container itself (loopback or any): only these go through the table.
pub fn is_local(h: &[u8]) -> bool {
    match (
        h.len(),
        h.get(..2).map(|f| u16::from_le_bytes([f[0], f[1]])),
    ) {
        (16.., Some(2)) => h[4] == 127 || h[4..8] == [0; 4],
        (28.., Some(23)) => {
            h[8..24] == [0; 16] || h[8..24] == [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]
        }
        _ => false,
    }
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
            ip: String::new(),
        };
        let udp = Port {
            host: 18053,
            guest: 53,
            udp: true,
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
        register(80, 18080, false);
        register(9000, 51234, false);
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
            ip: "::1".into(),
        };
        assert_eq!(from_field(&p.field()), [p]);
    }

    #[test]
    fn closed_network_rejects_non_local() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut ext = vec![0u8; 16];
        ext[..2].copy_from_slice(&2u16.to_le_bytes());
        ext[4..8].copy_from_slice(&[8, 8, 8, 8]);
        let mut lo = ext.clone();
        lo[4..8].copy_from_slice(&[127, 0, 0, 1]);
        start(&[], crate::compose::Network::Internal);
        assert_eq!(allow_destination(&ext), Err(-101));
        assert_eq!(allow_destination(&lo), Ok(()));
        start(&[], crate::compose::Network::Bridge);
        assert_eq!(allow_destination(&ext), Ok(()));
    }

    #[test]
    fn only_local_goes_through_the_table() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut h = vec![0u8; 16];
        h[..2].copy_from_slice(&2u16.to_le_bytes());
        h[4..8].copy_from_slice(&[127, 0, 0, 1]);
        assert!(is_local(&h));
        h[4..8].copy_from_slice(&[8, 8, 8, 8]);
        assert!(!is_local(&h));
    }
}
