//! `SCM_RIGHTS`: descriptors carried inside an AF_UNIX socket. Windows AF_UNIX carries
//! nothing besides the bytes, so what describes each descriptor lives in common memory, marked with the
//! stream point (or the datagram) it belongs to. The handles are delivered to every process
//! in the tree at send time: the sender may close and exit, and whoever receives closes the leftovers.

use super::follow::Anchor;
use super::pipe::PipeFile;
use super::socket::Socket;
use super::wait;
use super::{Dev, Fd, Listed, Opened, RamNode, locks};
use crate::ram::{Cursor, common, common::Vector};
use crate::shape::{Shared, shapes, shared};
use crate::sys::errno::*;
use crate::tree;
use std::cell::{Cell, RefCell};
use std::fs::File;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64,
    Ordering::{Relaxed, SeqCst},
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE};

/// Key bit of a datagram (the low 16 bits are the destination port).
const DATAGRAM: u64 = 1 << 63;

/// A pair of linked ends: byte count and who has each end open.
#[repr(C)]
struct Channel {
    sent: [AtomicU64; 2],
    nread_total: [AtomicU64; 2],
    /// Until descriptors travel in a direction, its sends and reads take no lock: they only
    /// count themselves as running, and the first `sendmsg` with descriptors waits for them.
    rights: [AtomicU32; 2],
    running: [AtomicU32; 2],
    /// What each end ended with `shutdown` (1 reading, 2 writing): the end of the stream that the
    /// other one sees is then not a close.
    shut: [AtomicU32; 2],
    /// Whether each end was told that the other closed with something unread: once.
    told: [AtomicU32; 2],
    /// `SOCK_SEQPACKET`: the turn of who takes a message at each end, the size and then all of it.
    reading: [AtomicU64; 2],
    /// Marks left by processes killed in the middle of a call.
    lost: [AtomicU32; 2],
    /// pids with the end open; 0 is an end in flight (accept or `SCM_RIGHTS`).
    owners: [Vector; 2],
    /// Datagram: this end's port.
    port: u64,
    /// The container of each end (the pid of its root; 0 = not known yet).
    roots: [AtomicU32; 2],
    /// `uid << 32 | gid` of whoever has each end, plus 1 (0 = not known yet).
    creds: [AtomicU64; 2],
    /// Whether each end asked who sends to it (`SO_PASSCRED`).
    asks: [AtomicU32; 2],
    /// Who sent what each end is to read: a [`Turn`] for each change of sender.
    turns: [Vector; 2],
}
shared!(Channel {
    sent,
    nread_total,
    rights,
    running,
    shut,
    told,
    reading,
    lost,
    owners,
    port,
    roots,
    creds,
    asks,
    turns,
});

/// The process behind a message, as it was when it sent it.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Sender {
    /// Its container, by the pid of its root: another one does not know its pid.
    root: u32,
    pid: u32,
    uid: u32,
    gid: u32,
}
shared!(Sender {
    root,
    pid,
    uid,
    gid
});

impl Sender {
    /// Linux's answer for bytes nobody asked about when they were sent: no process, and the ids
    /// that stand for an unknown user.
    const UNKNOWN: Sender = Sender {
        root: 0,
        pid: 0,
        uid: 65534,
        gid: 65534,
    };

    fn me() -> Sender {
        EXPLICIT.get().unwrap_or_else(|| {
            let ids = crate::cred::ids();
            Sender {
                root: tree::root(),
                pid: tree::my(),
                uid: ids[0],
                gid: ids[3],
            }
        })
    }

    /// `struct ucred`, as this container sees it.
    pub fn ucred(self) -> [u32; 3] {
        let pid = if self.root == tree::root() {
            self.pid
        } else {
            0
        };
        [pid, self.uid, self.gid]
    }
}

/// From position `start` of a stream on, the bytes are from `who`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Turn {
    start: u64,
    who: Sender,
}
shared!(Turn { start, who });

/// The sender of a datagram on its way to a port that asked.
#[repr(C)]
#[derive(Clone, Copy)]
struct Signed {
    key: u64,
    mark: u64,
    who: Sender,
}
shared!(Signed { key, mark, who });

#[repr(C)]
#[derive(Clone, Copy)]
struct Pending {
    /// Channel address, or `DATAGRAM | port`.
    key: u64,
    /// End that will receive.
    side: u64,
    /// Stream: position of the first byte; datagram: digest of the sender and the data.
    mark: u64,
    /// Stream: position right after the last byte of the send; datagram: 0.
    end: u64,
    package: u64,
}
shared!(Pending {
    key,
    side,
    mark,
    end,
    package
});

#[repr(C)]
struct Package {
    /// The descriptors, serialized.
    data: Vector,
    /// `(pid, k, handle)`: handle `k` in each process.
    copies: Vector,
}
shared!(Package { data, copies });

#[repr(C)]
struct Root {
    pending: Vector,
    /// `(port, root)` of the datagram sockets.
    ports: Vector,
    /// The channels: the address of a [`Vector`] (0 = none yet).
    channels: u64,
    /// The datagram ports that asked who sends to them (u32).
    asking: Vector,
    /// The [`Signed`] datagrams on their way.
    signed: Vector,
}
shared!(Root {
    pending,
    ports,
    channels,
    asking,
    signed
});

/// What is kept in the common memory.
pub const KEPT: &[u64] = shapes!(Channel, Turn, Signed, Pending, Package, Root);

thread_local! {
    /// Packet of the `sendmsg` in progress, waiting for the first byte to go out.
    static LEAVING: RefCell<u64> = const { RefCell::new(0) };
    /// Packets that the reads of this call reached.
    static ARRIVED: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    /// Who sent what the reads of this call got, if the socket asks.
    static FROM: Cell<Option<Sender>> = const { Cell::new(None) };
    /// The credentials the `sendmsg` in progress carries itself (`SCM_CREDENTIALS`).
    static EXPLICIT: Cell<Option<Sender>> = const { Cell::new(None) };
}

/// Ends this process has open: `(channel, side)`.
static ENDS: Mutex<Vec<(u64, usize)>> = Mutex::new(Vec::new());

/// Channels and packets are in the memory every container shares: the two ends of a socket
/// may be in different ones.
fn lock() -> (common::Lock, common::BusLock) {
    (common::lock(), common::bus_lock())
}

fn allocate<T: Shared>() -> Option<u64> {
    common::allocate_of::<T>(common::bus_base())
}

fn passage() -> *mut u64 {
    // SAFETY: field of the shared block.
    unsafe { &raw mut (*common::bus()).passage }
}

fn root() -> &'static mut Root {
    let p = passage();
    // SAFETY: header field; zero means "not created yet". The caller holds the lock.
    unsafe {
        if *p == 0 {
            *p = common::sure(allocate::<Root>);
        }
        &mut *(*p as *mut Root)
    }
}

/// All the channels. With the lock held.
fn channels(_: u64) -> &'static mut Vector {
    let at = &mut root().channels;
    if *at == 0 {
        *at = common::sure(allocate::<Vector>);
    }
    // SAFETY: the block just made, or found, which is never freed.
    unsafe { &mut *(*at as *mut Vector) }
}

fn channel<'a>(c: u64) -> &'a mut Channel {
    // SAFETY: block from `new_channel`, alive while there is an owner; access with the lock.
    unsafe { &mut *(c as *mut Channel) }
}

fn pending() -> &'static mut [Pending] {
    // SAFETY: the vector is of `Pending`.
    unsafe { root().pending.slice::<Pending>() }
}

fn put(owners: &mut Vector, pid: u32) {
    common::sure(|| owners.push_of(pid, |&p| p));
}

fn remove(owners: &mut Vector, pid: u32) -> bool {
    // SAFETY: vector of u32.
    let i = unsafe { owners.slice::<u32>() }
        .iter()
        .position(|&p| p == pid);
    i.inspect(|&i| owners.remove::<u32>(i)).is_some()
}

fn self_pid() -> u32 {
    std::process::id()
}

/// New channel, with this process on end 0 and end 1 in flight.
pub fn new_channel() -> Result<u64, i64> {
    let _t = lock();
    let c = allocate::<Channel>().ok_or(-ENOMEM)?;
    put(&mut channel(c).owners[0], self_pid());
    put(&mut channel(c).owners[1], 0);
    identify(c, 0);
    let ended = |c| channel(c).owners.iter().all(common::abandoned);
    let free = |c| {
        let k = channel(c);
        k.owners.iter_mut().for_each(|o| o.release::<u32>());
        k.turns.iter_mut().for_each(|t| t.release::<Turn>());
        clear(c);
    };
    if common::enlist(channels, c, ended, free).is_none() {
        free(c);
        return Err(-ENOMEM);
    }
    ENDS.lock().expect("ends").push((c, 0));
    Ok(c)
}

/// One more end in flight (`SCM_RIGHTS`).
pub fn in_flight(c: u64, side: usize) {
    let _t = lock();
    put(&mut channel(c).owners[side], 0);
}

/// Is a packet waiting for the next send?
pub fn attached() -> bool {
    LEAVING.with_borrow(|s| *s != 0)
}

/// This process now holds an end that was in flight.
pub fn assume(c: u64, side: usize) {
    let _t = lock();
    remove(&mut channel(c).owners[side], 0);
    put(&mut channel(c).owners[side], self_pid());
    identify(c, side);
    ENDS.lock().expect("ends").push((c, side));
}

fn identify(c: u64, side: usize) {
    let k = channel(c);
    k.roots[side].store(tree::root(), SeqCst);
    let creds = u64::from(crate::cred::euid()) << 32 | u64::from(crate::cred::egid());
    k.creds[side].store(creds + 1, SeqCst);
}

/// `uid` and `gid` of the other end, once it is there.
pub fn peer_creds(c: u64, side: usize) -> Option<(u32, u32)> {
    let _t = lock();
    let creds = channel(c).creds[1 - side].load(SeqCst).checked_sub(1)?;
    Some(((creds >> 32) as u32, creds as u32))
}

/// The container of the other end.
pub fn peer_root(c: u64, side: usize) -> u32 {
    let _t = lock();
    channel(c).roots[1 - side].load(SeqCst)
}

/// This process listens (or has a datagram port): whoever connects to it learns its container.
pub fn listening() {
    let _t = lock();
    // SAFETY: field of the shared block; the vector is of (pid, root).
    let v = unsafe { &mut (*common::bus()).listeners };
    let mut i = v.len();
    while i > 0 {
        i -= 1;
        // SAFETY: same, `i` within it.
        let (pid, _) = unsafe { v.slice::<(u32, u32)>() }[i];
        if pid == self_pid() || tree::gone(pid) {
            v.remove::<(u32, u32)>(i);
        }
    }
    common::sure(|| v.push((self_pid(), tree::root())));
}

/// The container of the listening process `pid` (host pid).
pub fn root_of(pid: u32) -> Option<u32> {
    let _t = lock();
    // SAFETY: field of the shared block; the vector is of (pid, root).
    let v = unsafe { (*common::bus()).listeners.slice::<(u32, u32)>() };
    v.iter().find(|x| x.0 == pid).map(|x| x.1)
}

/// The connector learns whom it reached before the other side accepts.
pub fn expect_peer(c: u64, root: u32) {
    let _t = lock();
    channel(c).roots[1].store(root, SeqCst);
}

/// The container that has the datagram port `port`.
pub fn port_root(port: u16) -> Option<u32> {
    let _t = lock();
    // SAFETY: the vector is of (port, root).
    let v = unsafe { root().ports.slice::<(u32, u32)>() };
    v.iter().rev().find(|x| x.0 == u32::from(port)).map(|x| x.1)
}

/// Closes this process's end; with nobody left, what was headed for it is discarded.
pub fn release(c: u64, side: usize) {
    let _t = lock();
    let mut ends = ENDS.lock().expect("ends");
    let Some(i) = ends.iter().position(|&x| x == (c, side)) else {
        return;
    };
    ends.swap_remove(i);
    drop(ends);
    remove(&mut channel(c).owners[side], self_pid());
    clear(c);
}

/// `shutdown(how)` of end `side`, which stays open.
pub fn shut(c: u64, side: usize, how: u32) {
    channel(c).shut[side].fetch_or(how + 1, SeqCst);
}

/// `n` bytes that end `side` was told it sent went nowhere: the other one had closed.
pub fn not_sent(c: u64, side: usize, n: usize) {
    channel(c).sent[1 - side].fetch_sub(n as u64, SeqCst);
}

/// Whether nobody has the end opposite to `side` any more.
pub fn closed(c: u64, side: usize) -> bool {
    let _t = lock();
    common::abandoned(&channel(c).owners[1 - side])
}

/// Whether the end opposite to `side` closed with something unread and `side` was not told.
/// `ended`: the stream has an end that `side` did not make.
pub fn reset(c: u64, side: usize, ended: bool) -> bool {
    let (k, other) = (channel(c), 1 - side);
    k.told[side].load(SeqCst) == 0
        && k.sent[other].load(SeqCst) > k.nread_total[other].load(SeqCst)
        && (ended && k.shut[other].load(SeqCst) & 2 == 0 || closed(c, side))
}

/// Whoever takes messages at end `side`, from any process, does it one at a time. Without the
/// lock.
pub fn reading(c: u64, side: usize) -> common::Turn {
    common::turn_at(&channel(c).reading[side])
}

/// Whether the end opposite to `side` only ended its writing.
pub fn half_closed(c: u64, side: usize) -> bool {
    channel(c).shut[1 - side].load(SeqCst) == 2 && !closed(c, side)
}

pub fn told(c: u64, side: usize) -> bool {
    channel(c).told[side].load(SeqCst) != 0
}

/// Tells `side` of it: false if it was told already.
pub fn tell(c: u64, side: usize) -> bool {
    channel(c).told[side].swap(1, SeqCst) == 0
}

fn clear(c: u64) {
    let k = channel(c);
    let port = k.port;
    for (side, owners) in k.owners.iter().enumerate() {
        // A port channel only has end 0; what arrives at the port vanishes when it closes.
        if owners.len() == 0 && (port == 0 || side == 0) {
            discard_where(|p| {
                p.key == c && p.side == side as u64 || port != 0 && p.key == DATAGRAM | port
            });
            if port != 0 {
                forget_port(port);
            }
        }
    }
    if k.owners[0].len() == 0 && k.owners[1].len() == 0 {
        k.owners[0].release::<u32>();
        k.owners[1].release::<u32>();
        k.turns[0].release::<Turn>();
        k.turns[1].release::<Turn>();
        common::delist(channels(c), c);
        common::release_of::<Channel>(c);
    }
}

/// The port asks no more, and nothing is on its way to it.
fn forget_port(port: u64) {
    let r = root();
    // SAFETY: the vector is of u32.
    let asking = unsafe { r.asking.slice::<u32>() };
    if let Some(i) = asking.iter().position(|&p| u64::from(p) == port) {
        r.asking.remove::<u32>(i);
    }
    let mut i = r.signed.len();
    while i > 0 {
        i -= 1;
        // SAFETY: the vector is of `Signed`, `i` within it.
        if unsafe { r.signed.slice::<Signed>() }[i].key == DATAGRAM | port {
            r.signed.remove::<Signed>(i);
        }
    }
}

/// `SO_PASSCRED` on end `side`: from now on its senders are noted.
pub fn ask_senders(c: u64, side: usize, yes: bool) {
    let _t = lock();
    let k = channel(c);
    k.asks[side].store(u32::from(yes), SeqCst);
    if k.port != 0 {
        let port = k.port as u32;
        // SAFETY: the vector is of u32.
        let at = unsafe { root().asking.slice::<u32>() }
            .iter()
            .position(|&p| p == port);
        match (at, yes) {
            (None, true) => {
                common::sure(|| root().asking.push(port));
            }
            (Some(i), false) => {
                root().asking.remove::<u32>(i);
            }
            _ => {}
        }
    } else if yes {
        require_lock(k, side);
    }
}

/// Whether end `side` asked who sends to it.
pub fn asks_senders(c: u64, side: usize) -> bool {
    channel(c).asks[side].load(SeqCst) != 0
}

/// The credentials of the next send of this thread: those it names, or its own.
pub fn sign(who: Option<[u32; 3]>) {
    EXPLICIT.set(who.map(|[pid, uid, gid]| Sender {
        root: tree::root(),
        pid,
        uid,
        gid,
    }));
}

/// Who sent what the reads of this call got; asked once.
pub fn sender() -> Sender {
    FROM.take().unwrap_or(Sender::UNKNOWN)
}

/// Forgets what [`sender`] was not asked for.
pub fn forget_sender() {
    FROM.set(None);
}

/// The turn that holds position `at`, and where the next one starts.
fn turn_at(turns: &Vector, at: u64) -> (Sender, Option<u64>) {
    // SAFETY: the vector is of `Turn`.
    let v = unsafe { turns.slice::<Turn>() };
    let next = v.partition_point(|t| t.start <= at);
    let who = next.checked_sub(1).map_or(Sender::UNKNOWN, |i| v[i].who);
    (who, v.get(next).map(|t| t.start))
}

/// Whether what comes next on the stream is from someone else than what this call has read:
/// a single read does not join them.
pub fn another_sender(c: u64, side: usize) -> bool {
    let Some(who) = FROM.get().filter(|_| asks_senders(c, side)) else {
        return false;
    };
    let _t = lock();
    let k = channel(c);
    let at = k.nread_total[side].load(SeqCst);
    k.sent[side].load(SeqCst) > at && turn_at(&k.turns[side], at).0 != who
}

/// Channel of a datagram socket that has acquired a port.
pub fn port_channel(port: u16) -> Result<u64, i64> {
    let c = new_channel()?;
    let _t = lock();
    remove(&mut channel(c).owners[1], 0);
    channel(c).port = u64::from(port);
    let v = &mut root().ports;
    let mut i = v.len();
    while i > 0 {
        i -= 1;
        // SAFETY: the vector is of (port, root).
        if unsafe { v.slice::<(u32, u32)>() }[i].0 == u32::from(port) {
            v.remove::<(u32, u32)>(i);
        }
    }
    common::sure(|| v.push((u32::from(port), tree::root())));
    Ok(c)
}

/// On process exit.
pub fn end() {
    let all = ENDS.lock().expect("ends").clone();
    for (c, side) in all {
        release(c, side);
    }
}

/// In the parent, right after fork and still under the lock.
pub fn to_child(child: u32) {
    let _t = lock();
    for &(c, side) in ENDS.lock().expect("ends").iter() {
        put(&mut channel(c).owners[side], child);
    }
    for p in pending().iter() {
        // SAFETY: pending packet; the vector is of (pid, k, handle).
        let pkt = unsafe { &mut *(p.package as *mut Package) };
        // The child inherited this process's handles, with the same values.
        // SAFETY: same as above.
        let my: Vec<(u32, u32, u64)> = unsafe { pkt.copies.slice::<(u32, u32, u64)>() }
            .iter()
            .filter(|c| c.0 == self_pid())
            .copied()
            .collect();
        for (_, k, h) in my {
            common::sure(|| pkt.copies.push_of((child, k, h), |c| c.0));
        }
    }
}

// ----------------------------------------------------------------------------------------------
// Handles

fn with_process(pid: u32, f: impl FnOnce(HANDLE)) {
    if pid == self_pid() {
        // SAFETY: pseudo-handle.
        return f(unsafe { GetCurrentProcess() });
    }
    // SAFETY: handle closed below.
    unsafe {
        let p = OpenProcess(PROCESS_DUP_HANDLE, 0, pid);
        if !p.is_null() {
            f(p);
            CloseHandle(p);
        }
    }
}

fn delivery(h: HANDLE, k: u32, to: u32, copies: &mut Vector) {
    let mut pids = tree::pids();
    if to != tree::root() {
        pids.push(to);
        pids.extend(tree::pids_of(to));
        pids.sort_unstable();
        pids.dedup();
    }
    if !pids.contains(&self_pid()) {
        pids.push(self_pid());
    }
    for pid in pids {
        with_process(pid, |p| {
            let mut new: HANDLE = std::ptr::null_mut();
            // SAFETY: valid handles; the destination receives an inheritable handle.
            let ok = unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    h,
                    p,
                    &mut new,
                    0,
                    1,
                    DUPLICATE_SAME_ACCESS,
                )
            };
            common::hand(pid);
            if ok != 0 {
                common::sure(|| copies.push((pid, k, new as u64)));
            }
        });
    }
}

fn close(pid: u32, h: u64) {
    with_process(pid, |p| {
        // SAFETY: handle delivered to `p` and closed only here.
        unsafe {
            DuplicateHandle(
                p,
                h as usize as HANDLE,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
                0,
                DUPLICATE_CLOSE_SOURCE,
            )
        };
        common::hand(pid);
    });
}

// ----------------------------------------------------------------------------------------------
// Serialization

#[derive(Default)]
struct Output {
    b: Vec<u8>,
}

impl Output {
    fn n(&mut self, v: u64) {
        self.b.extend_from_slice(&v.to_le_bytes());
    }
    fn s(&mut self, v: &[u8]) {
        self.n(v.len() as u64);
        self.b.extend_from_slice(v);
    }
}

struct Input<'a> {
    b: &'a [u8],
}

impl Input<'_> {
    fn n(&mut self) -> u64 {
        let (v, r) = self.b.split_first_chunk::<8>().expect("packet");
        self.b = r;
        u64::from_le_bytes(*v)
    }
    fn s(&mut self) -> Vec<u8> {
        let n = self.n() as usize;
        let (v, r) = self.b.split_at(n);
        self.b = r;
        v.to_vec()
    }
    fn text(&mut self) -> String {
        String::from_utf8_lossy(&self.s()).into_owned()
    }
}

const PIPE: u64 = 1;
const SOCKET: u64 = 2;
const SIGNALS: u64 = 3;
const OBJECT: u64 = 4;
const STDIN: u64 = 5;
const STDOUT: u64 = 6;
const STDERR: u64 = 7;
const FILE: u64 = 8;
const DIR: u64 = 9;
const RAM: u64 = 10;
const MEM: u64 = 11;
const DEV: u64 = 12;
const PTY: u64 = 13;
const EPOLL: u64 = 14;
const PATH: u64 = 15;

const DEVS: [Dev; 5] = [Dev::Null, Dev::Zero, Dev::Full, Dev::Random, Dev::Dxg];

/// Whether `e` can be sent: all of it can, but an epoll nested deeper than Linux lets it.
fn passable(e: &Fd, table: &[Option<Fd>], depth: u32) -> Result<(), i64> {
    if let Fd::Epoll(set) = e {
        if depth == wait::DEPTH {
            return Err(-ELOOP);
        }
        let set = wait::lock(set);
        for (_, file, _) in wait::registrations(table, &set) {
            passable(file, table, depth + 1)?;
        }
    }
    Ok(())
}

/// Serializes `e`, which [`passable`] let through; fails only without memory to move a file.
fn write(
    e: &Fd,
    table: &[Option<Fd>],
    to: u32,
    s: &mut Output,
    copies: &mut Vector,
    k: &mut u32,
) -> Result<(), i64> {
    let mut handle = |s: &mut Output, copies: &mut Vector, h: HANDLE| {
        delivery(h, *k, to, copies);
        s.n(u64::from(*k));
        *k += 1;
    };
    match e {
        Fd::Pipe {
            f,
            write,
            without_wait,
            ino,
        } => {
            s.n(PIPE);
            handle(s, copies, f.as_raw_handle());
            s.n(u64::from(*write));
            s.n(u64::from(without_wait.load(Relaxed)));
            s.n(*ino);
        }
        Fd::Socket(q) => {
            s.n(SOCKET);
            handle(s, copies, q.handle());
            s.s(&q.state());
            let outer = q.outer_handle();
            s.n(u64::from(outer.is_some()));
            if let Some(o) = outer {
                handle(s, copies, o);
            }
        }
        Fd::Signals(m, n) => {
            s.n(SIGNALS);
            s.n(m.load(Relaxed));
            s.n(u64::from(n.load(Relaxed)));
        }
        Fd::Object(o) => {
            o.deliver_to(to);
            s.n(OBJECT);
            let (v, h) = o.export();
            for x in v {
                s.n(x);
            }
            if let Some(h) = h {
                handle(s, copies, h);
            }
        }
        Fd::Stdin => s.n(STDIN),
        Fd::Stdout => s.n(STDOUT),
        Fd::Stderr => s.n(STDERR),
        Fd::File {
            mark,
            f,
            name,
            append,
            readable,
            writable,
        } => {
            s.n(FILE);
            // The other process would see the file without what the volume cache has not written.
            super::cache::turn_off_global("descriptor sent to another process");
            handle(s, copies, f.as_raw_handle());
            s.s(name.as_bytes());
            for b in [*append, *readable, *writable] {
                s.n(u64::from(b));
            }
            s.n(mark.id());
            s.n(mark.hand());
            s.n(mark.path_flags());
            s.n(mark.cred());
            s.n(f.id);
        }
        Fd::Dir {
            mark,
            listing,
            pos,
            name,
            anchor,
        } => {
            if to != tree::root() {
                pos.migrate_for(to);
            }
            let super::Listing {
                entries,
                read,
                round,
            } = &*listing.lock().expect("listing");
            s.n(DIR);
            s.n(anchor.ino());
            s.n(mark.hand());
            s.s(name.as_bytes());
            s.n(pos.in_flight());
            // At the start it lists the directory itself.
            let started = read.is_some() && super::Place::now(pos).next != 0;
            s.n(u64::from(started));
            s.n(u64::from(*round));
            s.n(entries.len() as u64);
            for e in entries {
                s.s(e.name.as_bytes());
                s.n(u64::from(e.kind));
                s.n(e.ino);
            }
            s.n(mark.path_flags());
            s.n(mark.cred());
        }
        Fd::Ram {
            node,
            pos,
            mark,
            readable,
            writable,
            append,
            name,
        } => {
            if to != tree::root() {
                if !node.reached_by(to) {
                    if node.remote() != 0 {
                        crate::nfs::client::offer(node.remote());
                    }
                    node.migrate()?;
                }
                pos.migrate_for(to);
            }
            node.deliver_to(to);
            s.n(RAM);
            s.n(node.in_flight());
            s.n(pos.in_flight());
            s.n(mark.id());
            s.n(mark.hand());
            for b in [*readable, *writable, *append] {
                s.n(u64::from(b));
            }
            s.s(name.as_bytes());
            s.n(mark.path_flags());
            s.n(mark.cred());
        }
        Fd::Mem { data, pos, name } => {
            if to != tree::root() {
                pos.migrate_for(to);
            }
            s.n(MEM);
            s.s(data);
            s.n(pos.in_flight());
            s.s(name.as_bytes());
        }
        Fd::Path {
            name,
            flags,
            cred,
            anchor,
        } => {
            s.n(PATH);
            s.n(anchor.ino());
            s.s(name.as_bytes());
            s.n(*flags);
            s.n(*cred);
        }
        Fd::Dev { dev, name } => {
            s.n(DEV);
            let i = DEVS
                .iter()
                .position(|d| std::mem::discriminant(d) == std::mem::discriminant(dev));
            s.n(i.unwrap_or(0) as u64);
            s.s(name.as_bytes());
        }
        Fd::Pty(p) => {
            s.n(PTY);
            let (parts, link) = p.parts();
            s.n(u64::from(link.is_some()));
            if let Some(link) = link {
                handle(s, copies, link);
            }
            s.n(u64::from(parts.n));
            s.n(u64::from(parts.generation));
            s.n(u64::from(parts.master));
            s.n(u64::from(parts.without_wait));
        }
        // The set stays one: the receiver gets it and the files it watches.
        Fd::Epoll(set) => {
            s.n(EPOLL);
            let mut held = wait::lock(set);
            wait::share(&mut held, set);
            let shared = held.shared.as_ref().expect("shared above");
            // Both closures write to the packet.
            let out = std::cell::RefCell::new(s);
            shared.send(
                table,
                |v| out.borrow_mut().n(v),
                |id, file| {
                    let mut out = out.borrow_mut();
                    out.n(id);
                    write(file, table, to, &mut out, copies, k)
                },
            )?;
        }
    }
    Ok(())
}

fn read(e: &mut Input, h: &mut impl FnMut(u64) -> HANDLE) -> Fd {
    let yes = |v: u64| v != 0;
    // SAFETY: each handle was delivered to this process and now has this owner only.
    let file = |h: HANDLE| unsafe { File::from_raw_handle(h) };
    match e.n() {
        PIPE => {
            let f = file(h(e.n()));
            let (write, without_wait, ino) = (yes(e.n()), yes(e.n()), e.n());
            Fd::Pipe {
                f: PipeFile::new(f, ino),
                write,
                without_wait: Arc::new(AtomicBool::new(without_wait)),
                ino,
            }
        }
        SOCKET => {
            let s = h(e.n());
            let q = Socket::import(s as usize, &e.s());
            if yes(e.n()) {
                q.import_outer(h(e.n()));
            }
            Fd::Socket(Arc::new(q))
        }
        SIGNALS => Fd::Signals(
            Arc::new(AtomicU64::new(e.n())),
            Arc::new(AtomicBool::new(yes(e.n()))),
        ),
        OBJECT => {
            let v = [e.n(), e.n(), e.n()];
            let p = (v[0] == super::objects::PROCESS).then(|| h(e.n()));
            Fd::Object(super::Object::import(v, p))
        }
        PTY => {
            let link = yes(e.n()).then(|| file(h(e.n())));
            let parts = super::pty::Parts {
                n: e.n() as u32,
                generation: e.n() as u32,
                master: yes(e.n()),
                without_wait: yes(e.n()),
            };
            Fd::Pty(super::pty::End::received(&parts, link))
        }
        STDIN => Fd::Stdin,
        STDOUT => Fd::Stdout,
        STDERR => Fd::Stderr,
        FILE => {
            let f = file(h(e.n()));
            let name = e.text();
            let (append, readable, writable) = (yes(e.n()), yes(e.n()), yes(e.n()));
            let mark = locks::Mark::disk(&f);
            mark.define_id(e.n());
            mark.arrived(e.n());
            mark.set_path(e.n());
            mark.set_cred(e.n());
            Fd::File {
                mark,
                f: Opened::received(f, e.n()),
                name,
                append,
                readable,
                writable,
            }
        }
        DIR => {
            let anchor = Anchor::published(e.n());
            let holders = e.n();
            let name = e.text();
            let pos = Cursor::receive(e.n());
            let read = yes(e.n()).then(super::Seen::default);
            let round = e.n() as u32;
            let entries = (0..e.n())
                .map(|_| Listed {
                    name: e.text(),
                    kind: e.n() as u8,
                    ino: e.n(),
                })
                .collect();
            let mark = locks::Mark::name(&name);
            mark.arrived(holders);
            mark.set_path(e.n());
            mark.set_cred(e.n());
            Fd::Dir {
                mark,
                listing: Arc::new(Mutex::new(super::Listing {
                    entries,
                    read,
                    round,
                })),
                pos,
                name,
                anchor,
            }
        }
        RAM => {
            let node = RamNode::receive(e.n());
            let pos = Cursor::receive(e.n());
            let mark = locks::Mark::ram(node.meta.ino);
            mark.define_id(e.n());
            mark.arrived(e.n());
            let (readable, writable, append) = (yes(e.n()), yes(e.n()), yes(e.n()));
            let name = e.text();
            mark.set_path(e.n());
            mark.set_cred(e.n());
            Fd::Ram {
                node,
                pos,
                mark,
                readable,
                writable,
                append,
                name,
            }
        }
        EPOLL => {
            let block = e.n();
            let files: Vec<_> = (0..e.n()).map(|_| (e.n(), read(e, h))).collect();
            Fd::Epoll(wait::Shared::receive(block, files))
        }
        MEM => Fd::Mem {
            data: Arc::new(e.s()),
            pos: Cursor::receive(e.n()),
            name: e.text(),
        },
        PATH => Fd::Path {
            anchor: Anchor::published(e.n()),
            name: e.text(),
            flags: e.n(),
            cred: e.n(),
        },
        _ => Fd::Dev {
            dev: DEVS[e.n() as usize % DEVS.len()],
            name: e.text(),
        },
    }
}

// ----------------------------------------------------------------------------------------------
// Packets

/// Builds the packet with the descriptors `fds` of `table`, for the container of root `to`.
pub(super) fn pack(table: &[Option<Fd>], fds: &[&Fd], to: u32) -> Result<u64, i64> {
    for e in fds {
        passable(e, table, 0)?;
    }
    let _t = lock();
    let block = allocate::<Package>().ok_or(-ENOMEM)?;
    // SAFETY: new, zeroed block.
    let pkt = unsafe { &mut *(block as *mut Package) };
    let mut s = Output::default();
    let mut k = 0;
    s.n(fds.len() as u64);
    for e in fds {
        write(e, table, to, &mut s, &mut pkt.copies, &mut k)?;
    }
    for &b in &s.b {
        pkt.data.push(b).ok_or(-ENOMEM)?;
    }
    Ok(block)
}

/// The packet's descriptors, now belonging to this process.
pub(super) fn open(block: u64) -> Vec<Fd> {
    let _t = lock();
    delist(block);
    // SAFETY: the packet left the list; only this call has it.
    let pkt = unsafe { &mut *(block as *mut Package) };
    // SAFETY: byte vector and vector of (pid, k, handle).
    let (data, copies) = unsafe {
        (
            pkt.data.slice::<u8>().to_vec(),
            pkt.copies.slice::<(u32, u32, u64)>().to_vec(),
        )
    };
    let mut my = |k: u64| {
        copies
            .iter()
            .find(|c| c.0 == self_pid() && u64::from(c.1) == k)
            .map_or(std::ptr::null_mut(), |c| c.2 as usize as HANDLE)
    };
    let mut e = Input { b: &data };
    let fds = (0..e.n()).map(|_| read(&mut e, &mut my)).collect();
    for &(pid, _, h) in &copies {
        if pid != self_pid() {
            close(pid, h);
        }
    }
    pkt.data.release::<u8>();
    pkt.copies.release::<(u32, u32, u64)>();
    common::release_of::<Package>(block);
    fds
}

/// Throws away a packet nobody will receive: receives and closes.
pub fn discard(block: u64) {
    drop(open(block));
}

fn discard_where(f: impl Fn(&Pending) -> bool) {
    let mut i = pending().len();
    while i > 0 {
        // Discarding a socket may discard other packets: the vector shrinks.
        i = (i - 1).min(pending().len().saturating_sub(1));
        match pending().get(i).copied() {
            Some(p) if f(&p) => {
                root().pending.remove::<Pending>(i);
                discard(p.package);
            }
            _ => {}
        }
    }
}

// ----------------------------------------------------------------------------------------------
// Sending and receiving

/// The key of a packet that is in no socket: it did not go out yet, or it arrived and was not
/// opened. It stays in the list for the processes made meanwhile, which inherit its handles.
const HELD: u64 = 0;

/// The next send of this thread carries the descriptors `fds` of `table`, to the container of
/// root `to`.
pub(super) fn attach(table: &[Option<Fd>], fds: &[&Fd], to: u32) -> Result<(), i64> {
    let _t = lock();
    let package = pack(table, fds, to)?;
    // Listed from now on: a process made before it goes out may be the one that takes it.
    common::sure(|| {
        root().pending.push(Pending {
            key: HELD,
            side: 0,
            mark: 0,
            end: 0,
            package,
        })
    });
    LEAVING.set(package);
    Ok(())
}

/// Takes a packet that this process holds out of the list. With the lock held.
fn delist(package: u64) {
    if let Some(i) = pending().iter().position(|p| p.package == package) {
        root().pending.remove::<Pending>(i);
    }
}

/// After the send: a packet that did not go out is discarded.
pub fn leftover() {
    let b = LEAVING.take();
    if b != 0 {
        discard(b);
    }
}

fn register(key: u64, side: u64, mark: u64, end: u64) {
    let b = LEAVING.take();
    if b != 0 {
        delist(b);
        // The bytes went out already.
        common::sure(|| {
            root().pending.push(Pending {
                key,
                side,
                mark,
                end,
                package: b,
            })
        });
    }
}

/// A send or read without the lock, counted in its direction while it runs.
struct Running<'a>(&'a AtomicU32);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}

/// None once descriptors have travelled in direction `d`: from then on the lock is needed.
fn without_lock<'a>(k: &'a Channel, d: usize) -> Option<Running<'a>> {
    k.running[d].fetch_add(1, SeqCst);
    let running = Running(&k.running[d]);
    (k.rights[d].load(SeqCst) == 0).then_some(running)
}

/// Makes direction `d` take the lock from now on, and waits for the calls that did not.
fn require_lock(k: &Channel, d: usize) {
    k.rights[d].store(1, SeqCst);
    let since = Instant::now();
    while k.running[d].load(SeqCst) > k.lost[d].load(SeqCst) {
        if since.elapsed() > Duration::from_millis(100) {
            k.lost[d].store(k.running[d].load(SeqCst), SeqCst);
        }
        std::thread::yield_now();
    }
}

/// Send on a stream. With descriptors in play, `send_to` runs under the lock, so the position
/// and the packet match.
pub fn send(c: u64, side: usize, send_to: impl FnOnce() -> isize) -> isize {
    let to = 1 - side;
    let k: &Channel = channel(c);
    let count = |r: isize| {
        if r > 0 {
            k.sent[to].fetch_add(r as u64, SeqCst);
        }
    };
    if !attached()
        && let Some(_running) = without_lock(k, to)
    {
        let r = send_to();
        count(r);
        return r;
    }
    let _t = lock();
    if attached() {
        require_lock(k, to);
    }
    let r = send_to();
    if r > 0 {
        let start = k.sent[to].load(SeqCst);
        if k.asks[to].load(SeqCst) != 0 {
            let who = Sender::me();
            let turns = &mut channel(c).turns[to];
            // SAFETY: the vector is of `Turn`.
            if unsafe { turns.slice::<Turn>() }.last().map(|t| t.who) != Some(who) {
                common::sure(|| turns.push(Turn { start, who }));
            }
        }
        register(c, to as u64, start, start + r as u64);
        count(r);
    }
    r
}

/// Read on a stream: does not go past the start of the next packet.
pub fn receive(
    c: u64,
    side: usize,
    len: usize,
    peeking: bool,
    read: impl FnOnce(usize) -> isize,
) -> isize {
    let k: &Channel = channel(c);
    if let Some(_running) = without_lock(k, side) {
        let r = read(len);
        if r > 0 && !peeking {
            k.nread_total[side].fetch_add(r as u64, SeqCst);
        }
        return r;
    }
    let _t = lock();
    let my = |p: &Pending| p.key == c && p.side == side as u64;
    let nread_total = k.nread_total[side].load(SeqCst);
    // A read does not merge bytes from sends with descriptors with those of other sends.
    let ceiling = pending()
        .iter()
        .filter(|p| my(p) && p.end > nread_total)
        .map(|p| if p.mark > nread_total { p.mark } else { p.end } - nread_total)
        .min()
        .map_or(len, |t| len.min(t as usize));
    let asks = k.asks[side].load(SeqCst) != 0;
    let (who, next) = turn_at(&k.turns[side], nread_total);
    let ceiling = match next {
        Some(next) if asks => ceiling.min((next - nread_total) as usize),
        _ => ceiling,
    };
    let r = read(ceiling);
    if r > 0 && asks && FROM.get().is_none() {
        FROM.set(Some(who));
    }
    if r > 0 && !peeking {
        let now = nread_total + r as u64;
        k.nread_total[side].store(now, SeqCst);
        let turns = &mut channel(c).turns[side];
        // SAFETY: the vector is of `Turn`.
        while matches!(unsafe { turns.slice::<Turn>() }, [_, next, ..] if next.start <= now) {
            turns.remove::<Turn>(0);
        }
        for i in 0..pending().len() {
            let p = &mut pending()[i];
            if my(p) && p.mark < now {
                p.key = HELD;
                ARRIVED.with_borrow_mut(|v| v.push(p.package));
            }
        }
    }
    r
}

fn summary(port: u16, data: &[u8]) -> u64 {
    // FNV-1a.
    port.to_le_bytes()
        .iter()
        .chain(data)
        .fold(0xcbf2_9ce4_8422_2325, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        })
}

/// Datagram from port `from` to port `to`.
pub fn send_datagram(from: u16, to: u16, data: &[u8], send_to: impl FnOnce() -> isize) -> isize {
    if !attached() && !any(|r| &r.asking) {
        return send_to();
    }
    let _t = lock();
    let mark = summary(from, data);
    // Before it leaves: the other side may read right after.
    let key = DATAGRAM | u64::from(to);
    register(key, 0, mark, 0);
    // SAFETY: the vector is of u32.
    let asks = unsafe { root().asking.slice::<u32>() }.contains(&u32::from(to));
    if asks {
        let who = Sender::me();
        common::sure(|| root().signed.push(Signed { key, mark, who }));
    }
    let r = send_to();
    if r < 0 {
        discard_where(|p| p.key == key && p.mark == mark);
        if asks {
            unsign(key, mark);
        }
    }
    r
}

/// Who sent the datagram, if it is noted.
fn signed(key: u64, mark: u64) -> Option<Sender> {
    // SAFETY: the vector is of `Signed`.
    let v = unsafe { root().signed.slice::<Signed>() };
    v.iter()
        .find(|s| s.key == key && s.mark == mark)
        .map(|s| s.who)
}

/// Drops the note about a datagram.
fn unsign(key: u64, mark: u64) {
    // SAFETY: the vector is of `Signed`.
    let v = unsafe { root().signed.slice::<Signed>() };
    if let Some(i) = v.iter().position(|s| s.key == key && s.mark == mark) {
        root().signed.remove::<Signed>(i);
    }
}

/// Whether a list of the root has anything, without the lock.
fn any(list: impl Fn(&Root) -> &Vector) -> bool {
    // SAFETY: header field, then the length of the vector in the block it points to.
    unsafe {
        let root = std::ptr::read_volatile(passage());
        root != 0 && list(&std::ptr::read_volatile(root as *const Root)).len() != 0
    }
}

/// A datagram arrived at `port`, coming from `from`.
pub fn arrived_datagram(peek: bool, port: u16, from: u16, data: &[u8]) {
    // A packet is registered before its datagram leaves: with none in the whole container,
    // there is nothing to look for.
    if !any(|r| &r.pending) && !any(|r| &r.signed) {
        return;
    }
    let _t = lock();
    let (key, mark) = (DATAGRAM | u64::from(port), summary(from, data));
    if let Some(who) = signed(key, mark) {
        FROM.set(Some(who));
        if !peek {
            unsign(key, mark);
        }
    }
    if peek {
        return;
    }
    if let Some(i) = pending()
        .iter()
        .position(|p| p.key == key && p.mark == mark)
    {
        let p = &mut pending()[i];
        p.key = HELD;
        ARRIVED.with_borrow_mut(|v| v.push(p.package));
    }
}

/// Are there descriptors reached by the read in progress?
pub fn reached() -> bool {
    ARRIVED.with_borrow(|v| !v.is_empty())
}

/// The descriptors reached by the reads of this thread.
pub(super) fn collect() -> Vec<Fd> {
    let arrived = ARRIVED.take();
    if arrived.is_empty() {
        return Vec::new();
    }
    let all = arrived.into_iter().flat_map(open).collect();
    super::inotify::follow_host();
    all
}
