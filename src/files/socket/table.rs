//! What the sockets of a network namespace look like: the entries behind `/proc/net/tcp`,
//! `udp`, `unix` and `sock_diag` (`ss`, `netstat`), and the byte counters of the interfaces.
//!
//! The table is a named section of memory shared by the processes of the namespace. An entry
//! lives while some process holds its socket, which a named event (one handle per holder, closed
//! by Windows when the process ends) tells.

use crate::section;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::Threading::{CreateEventW, OpenEventW};

const ENTRIES: usize = 2048;
/// The longest `sun_path`.
const PATH: usize = 108;
const PATH_WORDS: usize = PATH.div_ceil(8);
const INTERFACES: usize = 16;
const SYNCHRONIZE: u32 = 0x0010_0000;

pub const ESTABLISHED: u8 = 1;
pub const SYN_SENT: u8 = 2;
pub const CLOSE: u8 = 7;
pub const LISTEN: u8 = 10;

#[repr(C)]
struct Slot {
    /// The socket's inode; 0 is a free slot.
    ino: AtomicU64,
    /// `family | kind << 16 | state << 24 | protocol << 32`; 0 while being written.
    meta: AtomicU64,
    local: [AtomicU64; 2],
    remote: [AtomicU64; 2],
    /// `local port << 16 | remote port | uid << 32`.
    ports: AtomicU64,
    path_length: AtomicU64,
    path: [AtomicU64; PATH_WORDS],
}

/// Received bytes and packets, sent bytes and packets of one interface.
#[repr(C)]
struct Counters([AtomicU64; 4]);

#[repr(C)]
struct Table {
    counters: [Counters; INTERFACES],
    slots: [Slot; ENTRIES],
}

fn table() -> Option<&'static Table> {
    static TABLE: OnceLock<Option<&'static Table>> = OnceLock::new();
    *TABLE.get_or_init(|| {
        let size = size_of::<Table>() as u64;
        let (sec, _) = section::with_name(&crate::ports::namespace_name("socks"), size)?;
        let view = section::map(
            &sec,
            0,
            size,
            windows_sys::Win32::System::Memory::PAGE_READWRITE,
            None,
        )
        .ok()?;
        // The name exists only while a handle is open: this one stays until the process ends.
        std::mem::forget(sec);
        // SAFETY: a view of the size of the table, all atomics, never unmapped.
        unsafe { (view.base as *const Table).as_ref() }
    })
}

/// A socket as the tables show it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub ino: u64,
    pub family: u16,
    pub kind: u8,
    pub state: u8,
    pub protocol: u32,
    /// IPv4 addresses take the first four bytes.
    pub local: [u8; 16],
    pub local_port: u16,
    pub remote: [u8; 16],
    pub remote_port: u16,
    pub uid: u32,
    /// `sun_path` of a local socket.
    pub path: Vec<u8>,
}

fn event_name(ino: u64) -> Vec<u16> {
    format!("Local\\elfo-so-{ino:x}\0").encode_utf16().collect()
}

/// The handle a process holds while it has the socket `ino`; 0 if none could be made.
pub fn hold(ino: u64) -> usize {
    let inherit = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        // A forked child holds what its parent holds.
        bInheritHandle: 1,
    };
    // SAFETY: valid attributes and a zero-terminated name.
    unsafe { CreateEventW(&inherit, 1, 0, event_name(ino).as_ptr()) as usize }
}

pub fn release(handle: usize) {
    if handle != 0 {
        // SAFETY: a handle of `hold`, closed once.
        unsafe { CloseHandle(handle as HANDLE) };
    }
}

pub(super) fn alive(ino: u64) -> bool {
    // SAFETY: a zero-terminated name; the handle is closed right away.
    unsafe {
        let h = OpenEventW(SYNCHRONIZE, 0, event_name(ino).as_ptr());
        if h.is_null() {
            return false;
        }
        CloseHandle(h);
    }
    true
}

fn words(a: [u8; 16]) -> [u64; 2] {
    let w = |at: usize| u64::from_le_bytes(a[at..at + 8].try_into().expect("8 bytes"));
    [w(0), w(8)]
}

fn bytes(w: [u64; 2]) -> [u8; 16] {
    let mut a = [0u8; 16];
    a[..8].copy_from_slice(&w[0].to_le_bytes());
    a[8..].copy_from_slice(&w[1].to_le_bytes());
    a
}

fn write(s: &Slot, e: &Entry) {
    s.meta.store(0, SeqCst);
    for (to, from) in s.local.iter().zip(words(e.local)) {
        to.store(from, SeqCst);
    }
    for (to, from) in s.remote.iter().zip(words(e.remote)) {
        to.store(from, SeqCst);
    }
    s.ports.store(
        u64::from(e.uid) << 32 | u64::from(e.local_port) << 16 | u64::from(e.remote_port),
        SeqCst,
    );
    let n = e.path.len().min(PATH);
    let mut path = [0u8; PATH_WORDS * 8];
    path[..n].copy_from_slice(&e.path[..n]);
    for (to, from) in s.path.iter().zip(path.as_chunks::<8>().0) {
        to.store(u64::from_le_bytes(*from), SeqCst);
    }
    s.path_length.store(n as u64, SeqCst);
    let meta = u64::from(e.family)
        | u64::from(e.kind) << 16
        | u64::from(e.state) << 24
        | u64::from(e.protocol) << 32;
    s.meta.store(meta, SeqCst);
}

fn read(s: &Slot) -> Option<Entry> {
    let ino = s.ino.load(SeqCst);
    let meta = s.meta.load(SeqCst);
    if ino == 0 || meta == 0 {
        return None;
    }
    let ports = s.ports.load(SeqCst);
    let mut path: Vec<u8> = s
        .path
        .iter()
        .flat_map(|w| w.load(SeqCst).to_le_bytes())
        .collect();
    path.truncate(s.path_length.load(SeqCst) as usize);
    Some(Entry {
        ino,
        family: meta as u16,
        kind: (meta >> 16) as u8,
        state: (meta >> 24) as u8,
        protocol: (meta >> 32) as u32,
        local: bytes([s.local[0].load(SeqCst), s.local[1].load(SeqCst)]),
        local_port: (ports >> 16) as u16,
        remote: bytes([s.remote[0].load(SeqCst), s.remote[1].load(SeqCst)]),
        remote_port: ports as u16,
        uid: (ports >> 32) as u32,
        path,
    })
}

/// Records or updates the entry of a socket.
pub fn publish(e: &Entry) {
    let Some(t) = table() else { return };
    if let Some(s) = t.slots.iter().find(|s| s.ino.load(SeqCst) == e.ino) {
        write(s, e);
        return;
    }
    let claim = |s: &Slot, old: u64| s.ino.compare_exchange(old, e.ino, SeqCst, SeqCst).is_ok();
    let free = t.slots.iter().find(|s| claim(s, 0)).or_else(|| {
        // Full: the place of a socket nobody holds any more.
        t.slots.iter().find(|s| {
            let old = s.ino.load(SeqCst);
            !alive(old) && claim(s, old)
        })
    });
    if let Some(s) = free {
        write(s, e);
    }
}

/// The sockets of the namespace that are still open.
pub fn entries() -> Vec<Entry> {
    let Some(t) = table() else { return Vec::new() };
    t.slots
        .iter()
        .filter_map(|s| {
            let e = read(s)?;
            if alive(e.ino) {
                return Some(e);
            }
            s.meta.store(0, SeqCst);
            let _ = s.ino.compare_exchange(e.ino, 0, SeqCst, SeqCst);
            None
        })
        .collect()
}

/// Ethernet, IP and transport headers of one packet: the counters count whole frames.
fn headers(tcp: bool, six: bool) -> u64 {
    14 + if six { 40 } else { 20 } + if tcp { 32 } else { 8 }
}

/// Counts `length` bytes of data through interface `index` (from 1, as netlink numbers them).
/// What goes through the loopback is also received by it.
pub fn count(index: u32, sent: bool, length: usize, tcp: bool, six: bool) {
    let Some(c) = table().and_then(|t| t.counters.get(index.checked_sub(1)? as usize)) else {
        return;
    };
    // The loopback's MTU is 65536; the others send frames of 1500.
    let payload = if index == 1 { 65_483 } else { 1448 };
    let packets = (length as u64).div_ceil(payload).max(1);
    let total = length as u64 + packets * headers(tcp, six);
    let add = |at: usize| {
        c.0[at].fetch_add(total, SeqCst);
        c.0[at + 1].fetch_add(packets, SeqCst);
    };
    if index == 1 {
        add(0);
        add(2);
    } else {
        add(if sent { 2 } else { 0 });
    }
}

/// Received bytes and packets, sent bytes and packets of interface `index`.
pub fn counters(index: u32) -> [u64; 4] {
    table()
        .and_then(|t| t.counters.get(index.checked_sub(1)? as usize))
        .map_or([0; 4], |c| std::array::from_fn(|i| c.0[i].load(SeqCst)))
}
