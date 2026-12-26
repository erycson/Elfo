//! What the sockets of a network namespace look like: the entries behind `/proc/net/tcp`,
//! `udp`, `unix` and `sock_diag` (`ss`, `netstat`), and the byte counters of the interfaces.
//!
//! The table is a named section of memory shared by the processes of the namespace. An entry
//! lives while some process holds its socket, which a named event (one handle per holder, closed
//! by Windows when the process ends) tells. Queue sizes are asked of the socket itself, through
//! a copy of its holder's handle. A connection closed first stays listed in TIME_WAIT.
//!
//! With the host's network, the sockets of Windows' own programs are listed too.

use super::binds::{self, Bind};
use crate::section;
use crate::shape::{Name, fixed, shared};
use std::net::IpAddr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use windows_sys::Win32::Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
use windows_sys::Win32::NetworkManagement::IpHelper as ip;
use windows_sys::Win32::Networking::WinSock as ws;
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, OpenEventW, OpenProcess, PROCESS_DUP_HANDLE,
};

const ENTRIES: usize = 2048;
/// The longest `sun_path`.
const PATH: usize = 108;
const PATH_WORDS: usize = PATH.div_ceil(8);
const INTERFACES: usize = 16;
const WAITS: usize = 512;
/// How long Linux keeps a connection in TIME_WAIT, in milliseconds.
const WAIT: u64 = 60_000;
/// Socket descriptors of the processes, for `/proc/<pid>/fd`.
const DESCRIPTORS: usize = 4096;
const SYNCHRONIZE: u32 = 0x0010_0000;

pub const ESTABLISHED: u8 = 1;
pub const SYN_SENT: u8 = 2;
pub const TIME_WAIT: u8 = 6;
pub const CLOSE_WAIT: u8 = 8;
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
    /// `pid << 32 | handle` of one process that holds the socket.
    holder: AtomicU64,
    backlog: AtomicU64,
}
shared!(Slot {
    ino,
    meta,
    local,
    remote,
    ports,
    path_length,
    path,
    holder,
    backlog
});

/// Received bytes and packets, sent bytes and packets of one interface.
#[repr(C)]
struct Counters([AtomicU64; 4]);
shared!(Counters { 0 });

#[repr(C)]
struct Table {
    counters: [Counters; INTERFACES],
    slots: [Slot; ENTRIES],
    /// Connections in TIME_WAIT; here `ino` is when the entry ends.
    waits: [Slot; WAITS],
    /// `pid << 32 | descriptor` (0 is free), the socket's inode and its handle in that process.
    descriptors: [[AtomicU64; 3]; DESCRIPTORS],
    /// Places of `descriptors` from this one on were never taken: a process with no sockets (the
    /// usual one) looks only at the ones before it, not at the whole table.
    reached: AtomicU64,
}
shared!(Table {
    counters,
    slots,
    waits,
    descriptors,
    reached
});
// Every version since 0.2.3 has this format: containers of two of them may share a network.
fixed!(Table = 0xcae5_266f_cb15_0082);

fn table() -> Option<&'static Table> {
    static TABLE: OnceLock<Option<&'static Table>> = OnceLock::new();
    *TABLE.get_or_init(|| {
        let name = Name::<Table>::fixed(&crate::ports::namespace_name("socks"));
        // SAFETY: a view of the size of the table, all atomics, never unmapped.
        unsafe { section::share(&name)?.0.as_ref() }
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
    pub holder: u64,
    /// Of a listening socket.
    pub backlog: u32,
    /// Bytes waiting to be read, and sent but not acknowledged: filled by `entries`.
    pub rx: u32,
    pub tx: u32,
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
    s.holder.store(e.holder, SeqCst);
    s.backlog.store(u64::from(e.backlog), SeqCst);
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
        holder: s.holder.load(SeqCst),
        backlog: s.backlog.load(SeqCst) as u32,
        rx: 0,
        tx: 0,
    })
}

/// Maps the tables in the first process of a container, so that what they list (a connection
/// in TIME_WAIT above all) outlives the process that made it.
pub fn keep() {
    table();
}

/// A container that starts with a network of its own has nothing in TIME_WAIT, also where one
/// that joined it kept the tables of an earlier run.
pub fn new_namespace() {
    let Some(t) = table() else { return };
    for s in &t.waits {
        s.meta.store(0, SeqCst);
        s.ino.store(0, SeqCst);
    }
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

fn tcp(e: &Entry) -> bool {
    e.family != 1 && e.kind == 1 && e.protocol == 6
}

/// An address in one form for both families: an IPv4 one as IPv6 maps it.
fn mapped(family: u16, a: [u8; 16]) -> [u8; 16] {
    if family == 2 {
        std::net::Ipv4Addr::new(a[0], a[1], a[2], a[3])
            .to_ipv6_mapped()
            .octets()
    } else {
        a
    }
}

type Ends = ([u8; 16], u16, [u8; 16], u16);

fn ends(e: &Entry) -> Ends {
    (
        mapped(e.family, e.local),
        e.local_port,
        mapped(e.family, e.remote),
        e.remote_port,
    )
}

/// The connections in TIME_WAIT.
fn waiting(t: &Table) -> impl Iterator<Item = Entry> + '_ {
    // SAFETY: no preconditions.
    let now = unsafe { GetTickCount64() };
    t.waits.iter().filter_map(move |s| {
        let e = read(s)?;
        (e.ino > now).then_some(Entry {
            ino: 0,
            state: TIME_WAIT,
            uid: 0,
            ..e
        })
    })
}

/// What `backlog` keeps of a connection in TIME_WAIT: that its options are told (not by older
/// builds), and SO_REUSEADDR and SO_REUSEPORT.
const TOLD: u32 = 4;
const REUSE_ADDRESS: u32 = 1;
const REUSE_PORT: u32 = 2;

/// Whether a connection in TIME_WAIT keeps the port from this `bind`, as on Linux: not with
/// SO_REUSEADDR or SO_REUSEPORT on both.
pub fn lingering(new: &Bind) -> bool {
    let Some(t) = table() else { return false };
    if new.udp || new.sctp {
        return false;
    }
    waiting(t).any(|w| {
        let ip = if w.family == 2 {
            IpAddr::from(<[u8; 4]>::try_from(&w.local[..4]).expect("4 bytes"))
        } else {
            IpAddr::from(w.local).to_canonical()
        };
        w.local_port == new.port
            && w.backlog & TOLD != 0
            && !(new.reuse_address && w.backlog & REUSE_ADDRESS != 0)
            && !(new.reuse_port && w.backlog & REUSE_PORT != 0)
            && binds::overlap((new.ip, new.v6only), (ip, false))
    })
}

/// Lists the connection `e`, closed from this end first, as TIME_WAIT. The end that closes
/// after the other one did leaves nothing.
fn time_wait(t: &Table, e: &Entry) {
    let (local, local_port, remote, remote_port) = ends(e);
    if waiting(t).any(|w| ends(&w) == (remote, remote_port, local, local_port)) {
        return;
    }
    // SAFETY: no preconditions.
    let now = unsafe { GetTickCount64() };
    // The place that ended longest ago, or the oldest of too many.
    if let Some(s) = t.waits.iter().min_by_key(|s| s.ino.load(SeqCst)) {
        s.meta.store(0, SeqCst);
        s.ino.store(now + WAIT, SeqCst);
        write(s, e);
    }
}

/// The last process that held the socket `ino` closed it; `first`: before its peer did.
pub fn closed(ino: u64, first: bool, reuse_address: bool, reuse_port: bool) {
    let Some(t) = table() else { return };
    let Some(s) = t.slots.iter().find(|s| s.ino.load(SeqCst) == ino) else {
        return;
    };
    if first
        && let Some(mut e) = read(s)
        && tcp(&e)
        && matches!(e.state, ESTABLISHED | SYN_SENT)
    {
        e.backlog = TOLD
            | (u32::from(reuse_address) * REUSE_ADDRESS)
            | (u32::from(reuse_port) * REUSE_PORT);
        time_wait(t, &e);
    }
    s.meta.store(0, SeqCst);
    let _ = s.ino.compare_exchange(ino, 0, SeqCst, SeqCst);
}

/// Bytes waiting in the socket `s`, and whether reading it would not block.
pub(super) fn unread(s: ws::SOCKET) -> (u32, bool) {
    let mut n = 0u32;
    let mut p = ws::WSAPOLLFD {
        fd: s,
        events: ws::POLLRDNORM,
        revents: 0,
    };
    // SAFETY: valid outputs; a poll that does not wait.
    unsafe {
        ws::ioctlsocket(s, ws::FIONREAD, &mut n);
        let ready = ws::WSAPoll(&mut p, 1, 0) > 0;
        (n, ready)
    }
}

/// A handle of this process to the socket `holder` (`pid << 32 | handle`) names, and whether
/// it is a copy to be closed.
fn borrow(holder: u64) -> Option<(HANDLE, bool)> {
    let (pid, handle) = ((holder >> 32) as u32, holder as u32 as usize);
    if handle == 0 {
        return None;
    }
    if pid == std::process::id() {
        return Some((handle as HANDLE, false));
    }
    let mut copy = std::ptr::null_mut();
    // SAFETY: the process handle is closed here, and the copy by the caller.
    unsafe {
        let p = OpenProcess(PROCESS_DUP_HANDLE, 0, pid);
        if p.is_null() {
            return None;
        }
        let ok = DuplicateHandle(
            p,
            handle as HANDLE,
            GetCurrentProcess(),
            &mut copy,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        );
        CloseHandle(p);
        (ok != 0).then_some((copy, true))
    }
}

/// Asks the socket of an entry for its queues, through a copy of its holder's handle.
fn measure(t: &Table, e: &mut Entry) {
    // The process that listed it may be gone, and a fork of it still hold the socket.
    let held = borrow(e.holder).or_else(|| {
        t.descriptors
            .iter()
            .filter(|d| d[1].load(SeqCst) == e.ino)
            .find_map(|d| borrow(d[0].load(SeqCst) & !0xffff_ffff | d[2].load(SeqCst)))
    });
    let Some((s, copy)) = held else { return };
    let socket = s as ws::SOCKET;
    // A `connect` that did not block may have finished since the socket was listed.
    if e.state == SYN_SENT {
        let mut name = [0u8; 128];
        let mut n = name.len() as i32;
        // SAFETY: a buffer of `n` bytes.
        if unsafe { ws::getpeername(socket, name.as_mut_ptr().cast(), &mut n) } == 0 {
            e.state = ESTABLISHED;
        }
    }
    let (waiting, ready) = unread(socket);
    if e.state == LISTEN {
        // Windows does not tell how many connections wait, only that some do.
        e.rx = u32::from(ready);
    } else {
        e.rx = waiting;
        if tcp(e) && e.state == ESTABLISHED {
            // The peer has closed and everything it sent was read.
            if ready && waiting == 0 {
                e.state = CLOSE_WAIT;
            }
            let version = 0u32;
            // SAFETY: all zeros is a valid TCP_INFO_v0, and the sizes are the ones passed.
            unsafe {
                let mut info: ws::TCP_INFO_v0 = std::mem::zeroed();
                let mut n = 0;
                let failed = ws::WSAIoctl(
                    socket,
                    ws::SIO_TCP_INFO,
                    (&raw const version).cast(),
                    4,
                    (&raw mut info).cast(),
                    size_of::<ws::TCP_INFO_v0>() as u32,
                    &mut n,
                    std::ptr::null_mut(),
                    None,
                );
                if failed == 0 {
                    e.tx = info.BytesInFlight;
                }
            }
        }
    }
    if copy {
        // SAFETY: the copy `borrow` made.
        unsafe { CloseHandle(s) };
    }
}

/// The sockets of the namespace that are still open, and the connections in TIME_WAIT.
pub fn entries() -> Vec<Entry> {
    let Some(t) = table() else { return Vec::new() };
    let mut all: Vec<Entry> = t
        .slots
        .iter()
        .filter_map(|s| {
            let mut e = read(s)?;
            if alive(e.ino) {
                measure(t, &mut e);
                return Some(e);
            }
            // Its process ended without closing it.
            closed(e.ino, true, false, false);
            None
        })
        .collect();
    all.extend(waiting(t).map(|e| Entry { backlog: 0, ..e }));
    if crate::ports::host_network() {
        // The container's own are there too, with the addresses Windows knows them by.
        let ours: std::collections::HashSet<(u32, u16, u16)> = all
            .iter()
            .map(|e| (e.protocol, e.local_port, e.remote_port))
            .collect();
        let windows = if crate::hostfs::remote() {
            // An AppContainer is refused the tables: the loader outside reads them.
            crate::hostfs::windows_sockets().map_or_else(|_| Vec::new(), |r| unpack(&r))
        } else {
            windows_sockets()
        };
        all.extend(
            windows
                .into_iter()
                .filter(|e| !ours.contains(&(e.protocol, e.local_port, e.remote_port))),
        );
    }
    all
}

/// A port as Windows' tables hold it: in network order, in the low half.
fn port(p: u32) -> u16 {
    (p as u16).swap_bytes()
}

/// `MIB_TCP_STATE_*` as Linux numbers them.
fn state_of(windows: u32) -> u8 {
    const LINUX: [u8; 13] = [
        CLOSE,
        CLOSE,
        LISTEN,
        SYN_SENT,
        3,
        ESTABLISHED,
        4,
        5,
        CLOSE_WAIT,
        11,
        9,
        TIME_WAIT,
        CLOSE,
    ];
    LINUX.get(windows as usize).copied().unwrap_or(CLOSE)
}

/// One of the tables of IP Helper: a count and that many rows.
fn windows_table<R: Copy>(fill: impl Fn(*mut core::ffi::c_void, *mut u32) -> u32) -> Vec<R> {
    let mut size = 0u32;
    fill(std::ptr::null_mut(), &mut size);
    // Room for what appears between the two calls.
    size += 4096;
    let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
    if fill(buffer.as_mut_ptr().cast(), &mut size) != 0 {
        return Vec::new();
    }
    let base = buffer.as_ptr().cast::<u8>();
    // SAFETY: the table starts with its count, and its rows, of alignment 4, follow it.
    unsafe {
        let count = *base.cast::<u32>() as usize;
        std::slice::from_raw_parts(base.add(4).cast::<R>(), count).to_vec()
    }
}

/// One socket of `packed`: family, kind, state, then each address and its port.
const PACKED: usize = 40;

/// `windows_sockets` as the loader sends it to a sandboxed container.
pub fn packed() -> Vec<u8> {
    let mut out = Vec::new();
    for e in windows_sockets() {
        out.extend_from_slice(&[e.family as u8, e.kind, e.state, 0]);
        for (address, port) in [(e.local, e.local_port), (e.remote, e.remote_port)] {
            out.extend_from_slice(&address);
            out.extend_from_slice(&port.to_le_bytes());
        }
    }
    out
}

fn unpack(data: &[u8]) -> Vec<Entry> {
    data.as_chunks::<PACKED>()
        .0
        .iter()
        .map(|p| {
            let address = |at: usize| p[at..at + 16].try_into().expect("16 bytes");
            let port = |at: usize| u16::from_le_bytes([p[at], p[at + 1]]);
            Entry {
                family: u16::from(p[0]),
                kind: p[1],
                state: p[2],
                protocol: if p[1] == 1 { 6 } else { 17 },
                local: address(4),
                local_port: port(20),
                remote: address(22),
                remote_port: port(38),
                ..Entry::default()
            }
        })
        .collect()
}

/// The TCP and UDP sockets of Windows: what a container sharing the host's network sees.
fn windows_sockets() -> Vec<Entry> {
    let v4 = |a: u32| {
        let mut out = [0u8; 16];
        out[..4].copy_from_slice(&a.to_le_bytes());
        out
    };
    let entry = |family: u16, kind: u8, state: u8| Entry {
        family,
        kind,
        state,
        protocol: if kind == 1 { 6 } else { 17 },
        ..Entry::default()
    };
    let mut all = Vec::new();
    for family in [ws::AF_INET, ws::AF_INET6] {
        let tcp = |table, size: *mut u32| {
            // SAFETY: a buffer of `size` bytes, or the call that asks for the size.
            unsafe {
                ip::GetExtendedTcpTable(
                    table,
                    size,
                    0,
                    u32::from(family),
                    ip::TCP_TABLE_OWNER_PID_ALL,
                    0,
                )
            }
        };
        let udp = |table, size: *mut u32| {
            // SAFETY: as above.
            unsafe {
                ip::GetExtendedUdpTable(
                    table,
                    size,
                    0,
                    u32::from(family),
                    ip::UDP_TABLE_OWNER_PID,
                    0,
                )
            }
        };
        if family == ws::AF_INET {
            for r in windows_table::<ip::MIB_TCPROW_OWNER_PID>(tcp) {
                let listening = r.dwState == 2;
                all.push(Entry {
                    local: v4(r.dwLocalAddr),
                    local_port: port(r.dwLocalPort),
                    remote: v4(if listening { 0 } else { r.dwRemoteAddr }),
                    remote_port: if listening { 0 } else { port(r.dwRemotePort) },
                    ..entry(2, 1, state_of(r.dwState))
                });
            }
            for r in windows_table::<ip::MIB_UDPROW_OWNER_PID>(udp) {
                all.push(Entry {
                    local: v4(r.dwLocalAddr),
                    local_port: port(r.dwLocalPort),
                    ..entry(2, 2, CLOSE)
                });
            }
        } else {
            for r in windows_table::<ip::MIB_TCP6ROW_OWNER_PID>(tcp) {
                let listening = r.dwState == 2;
                all.push(Entry {
                    local: r.ucLocalAddr,
                    local_port: port(r.dwLocalPort),
                    remote: if listening { [0; 16] } else { r.ucRemoteAddr },
                    remote_port: if listening { 0 } else { port(r.dwRemotePort) },
                    ..entry(10, 1, state_of(r.dwState))
                });
            }
            for r in windows_table::<ip::MIB_UDP6ROW_OWNER_PID>(udp) {
                all.push(Entry {
                    local: r.ucLocalAddr,
                    local_port: port(r.dwLocalPort),
                    ..entry(10, 2, CLOSE)
                });
            }
        }
    }
    all
}

/// Opens the table now: a fork child inherits the mapping, instead of opening the section again.
pub fn open() {
    let _ = table();
}

/// Records the socket descriptors of process `pid`, as `(descriptor, inode, handle)`.
pub fn set_descriptors(pid: u32, mine: &[(u64, u64, u64)]) {
    let Some(t) = table() else { return };
    let of = |key: u64| (key >> 32) as u32 == pid;
    let reached = (t.reached.load(SeqCst) as usize).min(DESCRIPTORS);
    for d in &t.descriptors[..reached] {
        if of(d[0].load(SeqCst)) {
            d[0].store(0, SeqCst);
        }
    }
    let mut places = t.descriptors.iter().enumerate();
    for &(fd, ino, handle) in mine {
        let key = u64::from(pid) << 32 | fd;
        let taken = places
            .find(|(_, d)| d[0].compare_exchange(0, key, SeqCst, SeqCst).is_ok())
            .map(|(at, d)| {
                t.reached.fetch_max(at as u64 + 1, SeqCst);
                d
            });
        let Some(d) = taken.or_else(|| {
            // Full: take the place of a socket nobody holds any more.
            t.descriptors.iter().find(|d| {
                let old = d[0].load(SeqCst);
                !alive(d[1].load(SeqCst)) && d[0].compare_exchange(old, key, SeqCst, SeqCst).is_ok()
            })
        }) else {
            return;
        };
        d[1].store(ino, SeqCst);
        d[2].store(handle, SeqCst);
    }
}

/// The socket descriptors of process `pid`, as `(descriptor, inode)`.
pub fn descriptors(pid: u32) -> Vec<(u64, u64)> {
    let Some(t) = table() else { return Vec::new() };
    let mut all: Vec<(u64, u64)> = t
        .descriptors
        .iter()
        .filter_map(|d| {
            let key = d[0].load(SeqCst);
            ((key >> 32) as u32 == pid).then(|| (key & 0xffff_ffff, d[1].load(SeqCst)))
        })
        .collect();
    all.sort_unstable();
    all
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
