//! The addresses of the two ends of an SCTP association, and which of them are reached.
//!
//! The data goes over one TCP connection on the loopback, so the addresses are not paths it
//! takes: they are what each end tells the other of itself when they associate, and a path is
//! lost when the network of its address is no longer shared by both containers.
//!
//! Each socket lists its addresses in memory all containers see, under its real ports: a
//! listener under its own, an end of a connection under its own and its peer's. The other end
//! finds them there. An end that lost one of its paths tells the other, over the connection, if
//! the other asked for the changes of addresses.

use super::table;
use crate::ports::Nic;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE,
};

/// Addresses an end can have.
const ADDRESSES: usize = 16;
const ENTRIES: usize = 2048;

struct Entry {
    /// The socket; the entry ends with it. 0 for a free one.
    ino: AtomicU64,
    /// Its real port in the low half, its peer's (0 for a listener) in the high half.
    ports: AtomicU32,
    /// It asked for `SCTP_PEER_ADDR_CHANGE`.
    wants: AtomicU32,
    /// The process that tells the peer of the paths lost.
    teller: AtomicU32,
    count: AtomicU32,
    addresses: [[AtomicU8; 16]; ADDRESSES],
}

fn entries() -> Option<&'static [Entry]> {
    static VIEW: OnceLock<usize> = OnceLock::new();
    let view = *VIEW.get_or_init(|| {
        let name: Vec<u16> = "Local\\elfo-sctp-addresses\0".encode_utf16().collect();
        let size = (ENTRIES * std::mem::size_of::<Entry>()) as u32;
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
    (view != 0).then(|| unsafe { std::slice::from_raw_parts(view as *const Entry, ENTRIES) })
}

fn key(local: u16, remote: u16) -> u32 {
    u32::from(remote) << 16 | u32::from(local)
}

fn find(local: u16, remote: u16) -> Option<&'static Entry> {
    let ports = key(local, remote);
    entries()?.iter().find(|e| {
        let ino = e.ino.load(Ordering::SeqCst);
        ino != 0 && e.ports.load(Ordering::SeqCst) == ports && table::alive(ino)
    })
}

/// Lists the addresses of the socket `ino`.
pub fn list(ino: u64, local: u16, remote: u16, addresses: &[IpAddr], wants: bool) {
    let Some(all) = entries() else { return };
    let ports = key(local, remote);
    let listed = all
        .iter()
        .find(|e| e.ino.load(Ordering::SeqCst) == ino && e.ports.load(Ordering::SeqCst) == ports);
    let entry = listed.or_else(|| {
        all.iter().find(|e| {
            let old = e.ino.load(Ordering::SeqCst);
            (old == 0 || !table::alive(old))
                && e.ino
                    .compare_exchange(old, ino, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
        })
    });
    let Some(entry) = entry else { return };
    let count = addresses.len().min(ADDRESSES);
    for (to, &ip) in entry.addresses.iter().zip(&addresses[..count]) {
        let octets = match ip {
            IpAddr::V4(a) => a.to_ipv6_mapped().octets(),
            IpAddr::V6(a) => a.octets(),
        };
        for (to, b) in to.iter().zip(octets) {
            to.store(b, Ordering::SeqCst);
        }
    }
    entry.count.store(count as u32, Ordering::SeqCst);
    entry.wants.store(u32::from(wants), Ordering::SeqCst);
    if listed.is_none() {
        entry.teller.store(0, Ordering::SeqCst);
    }
    entry.ports.store(ports, Ordering::SeqCst);
}

/// The socket `ino` asked, or stopped asking, for the changes of addresses.
pub fn set_wants(ino: u64, wants: bool) {
    for e in entries().into_iter().flatten() {
        if e.ino.load(Ordering::SeqCst) == ino {
            e.wants.store(u32::from(wants), Ordering::SeqCst);
        }
    }
}

fn addresses_of(e: &Entry) -> Vec<IpAddr> {
    let count = (e.count.load(Ordering::SeqCst) as usize).min(ADDRESSES);
    e.addresses[..count]
        .iter()
        .map(|a| {
            let octets: [u8; 16] = std::array::from_fn(|i| a[i].load(Ordering::SeqCst));
            Ipv6Addr::from(octets).to_canonical()
        })
        .collect()
}

/// `ip` is reached from this container: it is its own, or of another one on a network both
/// are on.
pub fn reached(ip: IpAddr) -> bool {
    ip.is_loopback()
        || crate::ports::is_own(ip)
        || crate::ports::nics().iter().any(|n| on(n, ip))
            && crate::files::etc::peer_at(ip).is_some()
}

/// `ip` is in a subnet of the interface.
fn on(nic: &Nic, ip: IpAddr) -> bool {
    nic.v4.is_some_and(|c| c.contains(ip)) || nic.v6.is_some_and(|c| c.contains(ip))
}

/// An address of this end that the peer reaches through a network.
struct Path {
    own: IpAddr,
    /// The peer's addresses on the same network.
    peers: Vec<IpAddr>,
    up: bool,
}

impl Path {
    fn open(&self) -> bool {
        crate::ports::is_own(self.own) && self.peers.iter().any(|&p| reached(p))
    }
}

/// What one end of an association knows of the addresses.
pub struct Link {
    ino: u64,
    local: u16,
    remote: u16,
    /// The peer's addresses, as it gave them.
    pub peer: Vec<IpAddr>,
    /// The index of the primary one.
    primary: AtomicU32,
    paths: Mutex<Vec<Path>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Link {
    /// The association of the socket `ino` from real port `local` to `remote`, with the peer
    /// the guest knows as `connected`.
    pub fn new(ino: u64, local: u16, remote: u16, connected: IpAddr) -> Link {
        // The peer of a client is a listener.
        let listed = find(remote, local).or_else(|| find(remote, 0));
        let mut peer = listed.map(addresses_of).unwrap_or_default();
        // Loopback addresses are told only over the loopback.
        if !connected.is_loopback() && !crate::ports::is_own(connected) {
            peer.retain(|a| !a.is_loopback());
        }
        if !peer.contains(&connected) {
            peer.insert(0, connected);
        }
        let primary = peer.iter().position(|&a| a == connected).unwrap_or(0);
        let nics = crate::ports::nics();
        let own = find(local, remote).map(addresses_of).unwrap_or_default();
        let paths = own
            .into_iter()
            .filter_map(|own| {
                let nic = nics.iter().find(|n| {
                    n.v4.is_some_and(|c| c.addr == own) || n.v6.is_some_and(|c| c.addr == own)
                })?;
                let peers: Vec<IpAddr> = peer
                    .iter()
                    .copied()
                    .filter(|&p| p != own && p.is_ipv4() == own.is_ipv4() && on(nic, p))
                    .collect();
                (!peers.is_empty()).then_some(Path {
                    own,
                    peers,
                    up: true,
                })
            })
            .collect();
        Link {
            ino,
            local,
            remote,
            peer,
            primary: AtomicU32::new(primary as u32),
            paths: Mutex::new(paths),
        }
    }

    pub fn primary(&self) -> IpAddr {
        self.peer[self.primary.load(Ordering::SeqCst) as usize]
    }

    pub fn set_primary(&self, ip: IpAddr) -> bool {
        let at = self.peer.iter().position(|&a| a == ip);
        if let Some(at) = at {
            self.primary.store(at as u32, Ordering::SeqCst);
        }
        at.is_some()
    }

    /// The address data comes from: the primary one, or another while it is not reached.
    pub fn active(&self) -> IpAddr {
        let primary = self.primary();
        if reached(primary) {
            return primary;
        }
        self.peer
            .iter()
            .copied()
            .find(|&a| reached(a))
            .unwrap_or(primary)
    }

    /// The addresses of this end that were lost or came back since the last call, for a peer
    /// that asked: each as a message of the wire, address and `spc_state`.
    pub fn changes(&self) -> Vec<[u8; 20]> {
        let mut paths = lock(&self.paths);
        if paths.is_empty()
            || !find(self.remote, self.local).is_some_and(|e| e.wants.load(Ordering::SeqCst) != 0)
            || !self.teller()
        {
            return Vec::new();
        }
        let mut changes = Vec::new();
        for path in paths.iter_mut() {
            let up = path.open();
            if up != path.up {
                path.up = up;
                let ip = match path.own {
                    IpAddr::V4(a) => a.to_ipv6_mapped(),
                    IpAddr::V6(a) => a,
                };
                let mut change = [0; 20];
                change[..16].copy_from_slice(&ip.octets());
                // SCTP_ADDR_AVAILABLE or SCTP_ADDR_UNREACHABLE.
                change[16..].copy_from_slice(&u32::from(!up).to_le_bytes());
                changes.push(change);
            }
        }
        changes
    }

    /// Of the processes that share the socket, one tells.
    fn teller(&self) -> bool {
        let Some(e) = find(self.local, self.remote) else {
            return false;
        };
        if e.ino.load(Ordering::SeqCst) != self.ino {
            return false;
        }
        let me = std::process::id();
        let held = e.teller.load(Ordering::SeqCst);
        held == me
            || (held == 0 || !crate::tree::alive(held))
                && e.teller
                    .compare_exchange(held, me, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
    }
}
