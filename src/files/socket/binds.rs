//! Who holds the port numbers of a network namespace, to refuse what Linux refuses.
//!
//! The host port behind a guest port need not have its number, and two addresses the guest tells
//! apart may be one to Windows, so the host's own refusal says nothing: every `bind` with an
//! IP address is recorded here, in memory the containers of the namespace share. A record lives
//! while some process holds its socket (`table::hold`).

use super::table;
use crate::section;
use crate::shape::{Name, shared};
use crate::sys::errno::EADDRINUSE;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

const SLOTS: usize = 1024;

#[repr(C)]
struct Slot {
    /// The socket's inode; 0 is a free slot.
    ino: AtomicU64,
    /// The bits below, and the user's id from bit 32.
    meta: AtomicU64,
    address: [AtomicU64; 2],
    /// The host port.
    real: AtomicU64,
}
shared!(Slot {
    ino,
    meta,
    address,
    real
});

#[repr(C)]
struct Table {
    slots: [Slot; SLOTS],
}
shared!(Table { slots });

const UDP: u64 = 1 << 16;
const SCTP: u64 = 1 << 17;
const V6: u64 = 1 << 18;
const V6ONLY: u64 = 1 << 19;
const REUSEADDR: u64 = 1 << 20;
const REUSEPORT: u64 = 1 << 21;
const LISTENING: u64 = 1 << 22;
/// Other containers reach it: not bound to the loopback.
const PUBLIC: u64 = 1 << 23;
/// Its host socket lets another take the same host port.
const SHARED: u64 = 1 << 24;

/// A `bind` as Linux compares it.
#[derive(Clone, Copy, Debug)]
pub struct Bind {
    pub port: u16,
    pub udp: bool,
    pub sctp: bool,
    /// An IPv4 address in the IPv6 form counts as IPv4.
    pub ip: IpAddr,
    pub v6only: bool,
    pub reuse_address: bool,
    pub reuse_port: bool,
    pub uid: u32,
    /// Its host socket lets another take the same host port (`SO_REUSEADDR` of Windows).
    pub shared: bool,
}

impl Bind {
    /// Linux lets several of these listen or receive together.
    pub fn serves_together(&self) -> bool {
        self.reuse_port || (self.udp && self.reuse_address)
    }

    /// Whether the host socket is to be shared. `exposed`: its host port is a published one,
    /// which a TCP server with SO_REUSEADDR alone keeps from everybody else.
    pub fn shares_host_port(&self, exposed: bool) -> bool {
        self.serves_together() || (self.reuse_address && !exposed)
    }
}

/// What the sockets already on the port mean for a new one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Beside {
    /// The host port the new one takes together with its holder.
    pub real: Option<u16>,
    /// A holder of the same address whose host port Windows gives to nobody else: the new one
    /// takes another.
    pub apart: bool,
    /// One of them is reached by the other containers.
    pub public: bool,
}

pub(super) fn overlap(a: (IpAddr, bool), b: (IpAddr, bool)) -> bool {
    match (a.0, b.0) {
        (IpAddr::V4(x), IpAddr::V4(y)) => x == y || x.is_unspecified() || y.is_unspecified(),
        (IpAddr::V6(x), IpAddr::V6(y)) => x == y || x.is_unspecified() || y.is_unspecified(),
        // `[::]` takes IPv4 too, unless it is V6ONLY.
        (IpAddr::V4(_), IpAddr::V6(six)) => six.is_unspecified() && !b.1,
        (IpAddr::V6(six), IpAddr::V4(_)) => six.is_unspecified() && !a.1,
    }
}

/// Whether Linux refuses `new` because of `old`, of the same port and protocol; `listening` says
/// that `old` listens, and `listen` that `new` asks to.
fn refused(new: &Bind, old: &Bind, listening: bool, listen: bool) -> bool {
    if !overlap((new.ip, new.v6only), (old.ip, old.v6only)) {
        return false;
    }
    if new.reuse_port && old.reuse_port && new.uid == old.uid {
        return false;
    }
    if listen {
        // Two that only bound with SO_REUSEADDR: the first to listen keeps the port.
        return listening;
    }
    let reuse = new.reuse_address && old.reuse_address;
    !(reuse && (new.udp || !listening))
}

fn read(s: &Slot) -> Bind {
    let meta = s.meta.load(SeqCst);
    let mut octets = [0u8; 16];
    octets[..8].copy_from_slice(&s.address[0].load(SeqCst).to_le_bytes());
    octets[8..].copy_from_slice(&s.address[1].load(SeqCst).to_le_bytes());
    let ip = if meta & V6 != 0 {
        IpAddr::V6(Ipv6Addr::from(octets))
    } else {
        IpAddr::V4(Ipv4Addr::new(octets[0], octets[1], octets[2], octets[3]))
    };
    Bind {
        port: meta as u16,
        udp: meta & UDP != 0,
        sctp: meta & SCTP != 0,
        ip,
        v6only: meta & V6ONLY != 0,
        reuse_address: meta & REUSEADDR != 0,
        reuse_port: meta & REUSEPORT != 0,
        uid: (meta >> 32) as u32,
        shared: meta & SHARED != 0,
    }
}

fn write(s: &Slot, b: &Bind) {
    let mut octets = [0u8; 16];
    match b.ip {
        IpAddr::V4(a) => octets[..4].copy_from_slice(&a.octets()),
        IpAddr::V6(a) => octets = a.octets(),
    }
    for (to, from) in s.address.iter().zip(octets.as_chunks::<8>().0) {
        to.store(u64::from_le_bytes(*from), SeqCst);
    }
    let bit = |set: bool, bit: u64| if set { bit } else { 0 };
    s.real.store(0, SeqCst);
    s.meta.store(
        u64::from(b.port)
            | bit(b.udp, UDP)
            | bit(b.sctp, SCTP)
            | bit(b.ip.is_ipv6(), V6)
            | bit(b.v6only, V6ONLY)
            | bit(b.reuse_address, REUSEADDR)
            | bit(b.reuse_port, REUSEPORT)
            | bit(b.shared, SHARED)
            | u64::from(b.uid) << 32,
        SeqCst,
    );
}

/// The table of the namespace `namespace` (see `ports::namespace_name`), mapped once.
fn table(namespace: &str) -> Option<&'static Table> {
    static MAPPED: std::sync::Mutex<Vec<(String, &'static Table)>> =
        std::sync::Mutex::new(Vec::new());
    let mut mapped = MAPPED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, t)) = mapped.iter().find(|(n, _)| n == namespace) {
        return Some(t);
    }
    let name = Name::<Table>::shaped("binds", namespace);
    // SAFETY: a view of the size of the table, all atomics, never unmapped.
    let t = unsafe { section::share(&name)?.0.as_ref() }?;
    mapped.push((namespace.to_string(), t));
    Some(t)
}

/// Runs `f` on the table with no other process of the namespace at it.
fn locked<T>(namespace: &str, f: impl FnOnce(&Table) -> T) -> Option<T> {
    let t = table(namespace)?;
    let name: Vec<u16> = format!("Local\\elfo-binds-lock-{namespace}\0")
        .encode_utf16()
        .collect();
    // SAFETY: a zero-terminated name; released and closed below. A holder that died abandons it,
    // and every record is written whole or not at all as far as `ino` tells.
    unsafe {
        let m = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if !m.is_null() {
            WaitForSingleObject(m, 2000);
        }
        let r = f(t);
        if !m.is_null() {
            ReleaseMutex(m);
            CloseHandle(m);
        }
        Some(r)
    }
}

/// The records of the port `b` asks for that some process still holds, but `ino`'s own.
fn others<'a>(t: &'a Table, ino: u64, b: &'a Bind) -> impl Iterator<Item = &'a Slot> + 'a {
    t.slots.iter().filter(move |s| {
        let of = s.ino.load(SeqCst);
        let meta = s.meta.load(SeqCst);
        of != 0
            && of != ino
            && meta as u16 == b.port
            && (meta & UDP != 0) == b.udp
            && (meta & SCTP != 0) == b.sctp
            && table::alive(of)
    })
}

/// Records the `bind` of socket `ino`, which the caller holds, unless Linux would refuse it;
/// with `check` false (a port the system picked) nothing is refused.
pub fn take(namespace: &str, ino: u64, b: &Bind, check: bool) -> Result<Beside, i64> {
    locked(namespace, |t| {
        let mut beside = Beside::default();
        for s in others(t, ino, b) {
            let old = read(s);
            let meta = s.meta.load(SeqCst);
            if check && refused(b, &old, meta & LISTENING != 0, false) {
                return Err(-EADDRINUSE);
            }
            beside.public |= meta & PUBLIC != 0;
            let real = s.real.load(SeqCst) as u16;
            if real != 0 && overlap((b.ip, b.v6only), (old.ip, old.v6only)) {
                if b.shared && old.shared {
                    beside.real = Some(real);
                } else {
                    beside.apart = true;
                }
            }
        }
        let claim = |s: &&Slot| {
            let of = s.ino.load(SeqCst);
            of == ino || of == 0
        };
        let free = t
            .slots
            .iter()
            .find(claim)
            .or_else(|| t.slots.iter().find(|s| !table::alive(s.ino.load(SeqCst))));
        // Full: the port goes unrecorded.
        if let Some(s) = free {
            s.ino.store(0, SeqCst);
            write(s, b);
            s.ino.store(ino, SeqCst);
        }
        Ok(beside)
    })
    .unwrap_or(Ok(Beside::default()))
}

fn mine(t: &Table, ino: u64) -> Option<&Slot> {
    t.slots.iter().find(|s| s.ino.load(SeqCst) == ino)
}

/// The host port the socket got; `public`: not on the loopback.
pub fn at(namespace: &str, ino: u64, real: u16, public: bool) {
    locked(namespace, |t| {
        if let Some(s) = mine(t, ino) {
            s.real.store(u64::from(real), SeqCst);
            if public {
                s.meta.fetch_or(PUBLIC, SeqCst);
            }
        }
    });
}

/// The `bind` failed after all.
pub fn forget_one(namespace: &str, ino: u64) {
    locked(namespace, |t| {
        if let Some(s) = mine(t, ino) {
            s.ino.store(0, SeqCst);
        }
    });
}

/// SO_REUSEADDR or SO_REUSEPORT changed after the `bind`.
pub fn options(namespace: &str, ino: u64, reuse_address: bool, reuse_port: bool) {
    locked(namespace, |t| {
        if let Some(s) = mine(t, ino) {
            let meta = s.meta.load(SeqCst) & !(REUSEADDR | REUSEPORT);
            let meta = meta
                | if reuse_address { REUSEADDR } else { 0 }
                | if reuse_port { REUSEPORT } else { 0 };
            s.meta.store(meta, SeqCst);
        }
    });
}

/// `listen`: refused while another socket that shares the port without SO_REUSEPORT listens.
pub fn listen(namespace: &str, ino: u64) -> Result<(), i64> {
    locked(namespace, |t| {
        let Some(s) = mine(t, ino) else { return Ok(()) };
        let new = read(s);
        let refuses = others(t, ino, &new).any(|o| {
            let listening = o.meta.load(SeqCst) & LISTENING != 0;
            refused(&new, &read(o), listening, true)
        });
        if refuses {
            return Err(-EADDRINUSE);
        }
        s.meta.fetch_or(LISTENING, SeqCst);
        Ok(())
    })
    .unwrap_or(Ok(()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bind(ip: &str, options: &str) -> Bind {
        Bind {
            port: 80,
            udp: options.contains('d'),
            sctp: false,
            ip: ip.parse().expect("address"),
            v6only: options.contains('6'),
            reuse_address: options.contains('a'),
            reuse_port: options.contains('p'),
            uid: u32::from(options.contains('u')),
            shared: false,
        }
    }

    #[test]
    fn linux_rules_of_a_taken_port() {
        let no = |new: (&str, &str), old: (&str, &str), listening| {
            refused(&bind(new.0, new.1), &bind(old.0, old.1), listening, false)
        };
        let any = "0.0.0.0";
        let lo = "127.0.0.1";
        assert!(no((lo, ""), (any, ""), true));
        assert!(no((any, ""), (lo, ""), false));
        assert!(!no(("127.0.0.2", ""), (lo, ""), true));
        assert!(!no((any, "p"), (any, "p"), true));
        assert!(no((any, "p"), (any, ""), true));
        assert!(no((any, "pu"), (any, "p"), true));
        // SO_REUSEADDR: not over a TCP listener; UDP has none.
        assert!(!no((any, "a"), (any, "a"), false));
        assert!(no((any, "a"), (any, "a"), true));
        assert!(no((any, "a"), (any, ""), false));
        assert!(!no((any, "ad"), (any, "ad"), false));
        assert!(no((any, "d"), (any, "ad"), false));
        // IPv6.
        assert!(no(("::", ""), (any, ""), true));
        assert!(no((any, ""), ("::", ""), true));
        assert!(!no(("::", "6"), (any, ""), true));
        assert!(!no(("::1", ""), (lo, ""), true));
        // `listen` after two bound with SO_REUSEADDR.
        let two = (bind(any, "a"), bind(any, "a"));
        assert!(!refused(&two.0, &two.1, false, true));
        assert!(refused(&two.0, &two.1, true, true));
    }
}
