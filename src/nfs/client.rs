//! The guest's part. What a process has seen of a server is mirrored in a namespace in memory,
//! one per mount, looked up again each time a name is used: the rest of the loader then treats
//! these files as its own, while reads, writes and changes go to the server.

use super::Usage;
use super::host::{self, op};
use super::xdr::{In, Out};
use crate::files::{Time, mounts};
use crate::ram::{RamEntry, RamNode, Space};
use crate::sys::errno::{EIO, ENOENT};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

const PAGE: u64 = 4096;
const CHUNK: u64 = 1 << 17;

/// One mounted volume, as the guest sees it.
pub struct Mount {
    pub guest: String,
    /// The broker's number for it.
    pub index: u32,
    pub space: Space,
    pub read_only: bool,
}

static MOUNTS: OnceLock<Vec<Mount>> = OnceLock::new();

/// A file the guest has mapped: what each page held when it was last equal to the server's.
struct Mapped {
    node: Weak<RamNode>,
    pages: BTreeMap<u64, u64>,
}

static MAPPED: Mutex<BTreeMap<u64, Mapped>> = Mutex::new(BTreeMap::new());
static ANY_MAPPED: AtomicBool = AtomicBool::new(false);
/// The record locks this process holds on servers, released when it ends.
static LOCKS: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

fn call(request: &[u8]) -> Result<Vec<u8>, i64> {
    let reply = if crate::hostfs::remote() {
        crate::hostfs::nfs(request).map_err(|_| -EIO)?
    } else {
        host::request(request)
    };
    let mut r = In(&reply);
    match r.u32()? {
        0 => Ok(r.0.to_vec()),
        e => Err(-i64::from(e)),
    }
}

fn request(code: u32) -> Out {
    let mut m = Out::default();
    m.u32(code)
        .u32(crate::cred::fsuid())
        .u32(crate::cred::fsgid());
    m
}

/// A handle of a file: the mount above, the broker's number below. Never 0.
fn id(mount: u32, handle: u32) -> u64 {
    u64::from(mount + 1) << 32 | u64::from(handle)
}

fn on(code: u32, file: u64) -> Out {
    let mut m = request(code);
    m.u32((file >> 32) as u32 - 1).u32(file as u32);
    m
}

/// The broker's number of a mounted volume, and the protocol version it speaks.
pub fn index_of(volume: &str) -> Result<(u32, u32, u32), i64> {
    let mut m = request(op::MOUNTED);
    m.bytes(volume.as_bytes());
    let reply = call(&m.0)?;
    let mut r = In(&reply);
    Ok((r.u32()?, r.u32()?, r.u32()?))
}

/// Makes the mounts known to this process and those it forks, once.
pub fn register(mounts: Vec<Mount>) {
    let _ = MOUNTS.set(mounts);
}

fn all() -> &'static [Mount] {
    MOUNTS.get().map_or(&[], Vec::as_slice)
}

/// The mount `path` is in, and its path there ("" for the mount point).
fn of(path: &str) -> Option<(&'static Mount, &str)> {
    all().iter().find_map(|m| {
        let rest = path.strip_prefix(m.guest.as_str())?;
        (rest.is_empty() || rest.starts_with('/')).then(|| (m, rest.trim_start_matches('/')))
    })
}

pub fn is_remote(path: &str) -> bool {
    of(path).is_some()
}

/// Whether `path` is on a mount that does not take writes.
pub fn read_only(path: &str) -> bool {
    of(path).is_some_and(|m| m.0.read_only)
}

fn located(code: u32, path: &str) -> Result<(Out, &'static Mount), i64> {
    let (mount, rest) = of(path).ok_or(-ENOENT)?;
    let mut m = request(code);
    m.u32(mount.index).bytes(rest.as_bytes());
    Ok((m, mount))
}

/// What the broker says of a file.
struct Found {
    handle: u32,
    stat: Seen,
    target: Vec<u8>,
}

struct Seen {
    mode: u32,
    nlink: u32,
    uid: u32,
    gid: u32,
    size: u64,
    atime: Time,
    mtime: Time,
    ctime: Time,
    change: u64,
}

fn time(r: &mut In) -> Result<Time, i64> {
    Ok(Time {
        seg: r.u64()? as i64,
        nano: i64::from(r.u32()?),
    })
}

fn seen(r: &mut In) -> Result<Seen, i64> {
    let (mode, nlink, uid, gid) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
    let size = r.u64()?;
    let (_used, _fileid) = (r.u64()?, r.u64()?);
    Ok(Seen {
        mode,
        nlink,
        uid,
        gid,
        size,
        atime: time(r)?,
        mtime: time(r)?,
        ctime: time(r)?,
        change: r.u64()?,
    })
}

fn found(r: &mut In) -> Result<Found, i64> {
    Ok(Found {
        handle: r.u32()?,
        stat: seen(r)?,
        target: r.bytes()?.to_vec(),
    })
}

/// Records on the node what the server says of the file.
fn learn(node: &Arc<RamNode>, s: &Seen) {
    node.meta.set(
        s.mode,
        u64::from(s.nlink),
        (s.uid, s.gid),
        [s.atime, s.mtime, s.ctime],
    );
    if node.remote_learned(s.size, s.change) {
        refresh_mapped(node);
    }
}

/// Gives the file the broker found the name `name` of its mount's namespace.
fn bind(mount: &Mount, name: &str, f: &Found) -> Result<(), i64> {
    let file = id(mount.index, f.handle);
    let kind = f.stat.mode & 0o170_000;
    let current = mount.space.local_get(name).map(|e| Arc::clone(e.no()));
    let node = match current {
        Some(n) if n.remote() == file => n,
        _ => {
            let node = if let Some(node) = RamNode::of_remote(file) {
                node
            } else {
                let node = mount.space.file(f.stat.mode)?;
                node.define_remote(file);
                if kind == 0o120_000 {
                    node.define_target(&String::from_utf8_lossy(&f.target))?;
                }
                node
            };
            let entry = match kind {
                0o040_000 => RamEntry::Dir(Arc::clone(&node)),
                0o120_000 => RamEntry::Link(Arc::clone(&node), node.target()),
                _ => RamEntry::File(Arc::clone(&node)),
            };
            mount.space.insert(name.to_string(), entry)?;
            node
        }
    };
    learn(&node, &f.stat);
    Ok(())
}

/// Drops the name and what was seen below it.
fn unbind(mount: &Mount, name: &str) {
    let below = format!("{}/", name.trim_end_matches('/'));
    for path in mount.space.paths(&below) {
        mount.space.remove(&path);
    }
    mount.space.remove(name);
}

/// The name of `rest` in the namespace of its mount.
fn name_of(rest: &str) -> String {
    format!("/{rest}")
}

/// Brings the namespace up to date about `path`, before it is looked up.
pub fn refresh(path: &str) {
    let Some((mount, rest)) = of(path) else {
        return;
    };
    let mut m = request(op::LOOKUP);
    m.u32(mount.index).bytes(rest.as_bytes());
    match call(&m.0).and_then(|r| found(&mut In(&r))) {
        // Without memory for it, the file is one not seen yet.
        Ok(f) => drop(bind(mount, &name_of(rest), &f)),
        Err(e) if e != -EIO => unbind(mount, &name_of(rest)),
        // A server that does not answer changes nothing of what was seen.
        Err(_) => {}
    }
}

/// The same for all there is in the directory `prefix` (ending in "/").
pub fn refresh_dir(prefix: &str) {
    let path = prefix.trim_end_matches('/');
    let Some((mount, rest)) = of(path) else {
        return;
    };
    let mut m = request(op::LIST);
    m.u32(mount.index).bytes(rest.as_bytes());
    let Ok(reply) = call(&m.0) else { return };
    let mut r = In(&reply);
    let dir = format!("{}/", name_of(rest).trim_end_matches('/'));
    let mut listed = Vec::new();
    for _ in 0..r.u32().unwrap_or(0) {
        let Ok(name) = r.bytes() else { break };
        let name = String::from_utf8_lossy(name).into_owned();
        let Ok(f) = found(&mut r) else { break };
        // A file removed while open stays on the server under this name until its last close.
        if name.starts_with(".nfs") && f.handle != 0 && name.len() == 24 {
            continue;
        }
        let name = format!("{dir}{name}");
        if bind(mount, &name, &f).is_err() {
            break;
        }
        listed.push(name);
    }
    for (name, _) in mount.space.local_children(&dir) {
        let name = format!("{dir}{name}");
        if !listed.contains(&name) {
            unbind(mount, &name);
        }
    }
}

/// Makes a file, a folder, a link, a FIFO or a socket node at `path`: `mode` with its type.
pub fn create(path: &str, mode: u32, target: &str) -> Result<(), i64> {
    let (mut m, _) = located(op::CREATE, path)?;
    m.u32(mode).bytes(target.as_bytes());
    call(&m.0).map(drop)
}

/// Removes `path`. A file that is `open` somewhere is renamed, and removed at its last close.
pub fn remove(path: &str, dir: bool, open: bool) -> Result<(), i64> {
    if open && !dir {
        let (m, _) = located(op::SILLY, path)?;
        return call(&m.0).map(drop);
    }
    let (mut m, _) = located(op::REMOVE, path)?;
    m.flag(dir);
    call(&m.0).map(drop)
}

fn two(code: u32, from: &str, to: &str) -> Result<(), i64> {
    let (mut m, _) = located(code, from)?;
    let (_, rest) = of(to).ok_or(-ENOENT)?;
    m.bytes(rest.as_bytes());
    call(&m.0).map(drop)
}

pub fn rename(from: &str, to: &str) -> Result<(), i64> {
    two(op::RENAME, from, to)
}

pub fn link(from: &str, to: &str) -> Result<(), i64> {
    two(op::LINK, from, to)
}

/// Changes attributes of the file of `node`.
pub fn set(
    node: &Arc<RamNode>,
    mode: Option<u32>,
    owner: (Option<u32>, Option<u32>),
    size: Option<u64>,
    times: (Option<Time>, Option<Time>),
) -> Result<(), i64> {
    let mut m = on(op::SETATTR, node.remote());
    let present = [
        mode.is_some(),
        owner.0.is_some(),
        owner.1.is_some(),
        size.is_some(),
        times.0.is_some(),
        times.1.is_some(),
    ];
    let which = present
        .iter()
        .enumerate()
        .fold(0, |w, (i, &p)| w | u32::from(p) << i);
    m.u32(which);
    for v in [mode, owner.0, owner.1].into_iter().flatten() {
        m.u32(v);
    }
    if let Some(v) = size {
        m.u64(v);
    }
    for t in [times.0, times.1].into_iter().flatten() {
        m.u64(t.seg.max(0) as u64).u32(t.nano as u32);
    }
    call(&m.0)?;
    revalidate(node);
    Ok(())
}

/// Asks the server for the attributes of an open file again.
pub fn revalidate(node: &Arc<RamNode>) {
    let m = on(op::GETATTR, node.remote());
    if let Ok(s) = call(&m.0).and_then(|r| seen(&mut In(&r))) {
        learn(node, &s);
    }
}

fn read_server(file: u64, off: u64, buf: &mut [u8]) -> Result<usize, i64> {
    let mut done = 0;
    while done < buf.len() {
        let mut m = on(op::READ, file);
        m.u64(off + done as u64)
            .u32((buf.len() - done).min(CHUNK as usize) as u32);
        let reply = call(&m.0)?;
        let mut r = In(&reply);
        let data = r.bytes()?;
        let n = data.len().min(buf.len() - done);
        buf[done..done + n].copy_from_slice(&data[..n]);
        done += n;
        if r.flag()? || n == 0 {
            break;
        }
    }
    Ok(done)
}

fn write_server(file: u64, off: u64, data: &[u8]) -> Result<(), i64> {
    let mut done = 0;
    while done < data.len() {
        let mut m = on(op::WRITE, file);
        m.u64(off + done as u64)
            .bytes(&data[done..data.len().min(done + CHUNK as usize)]);
        match In(&call(&m.0)?).u32()? {
            0 => return Err(-EIO),
            n => done += n as usize,
        }
    }
    Ok(())
}

pub fn read(node: &RamNode, off: u64, buf: &mut [u8]) -> Result<usize, i64> {
    flush_node(node)?;
    read_server(node.remote(), off, buf)
}

pub fn write(node: &RamNode, off: u64, data: &[u8]) -> Result<usize, i64> {
    write_server(node.remote(), off, data)?;
    let end = off + data.len() as u64;
    node.remote_grown(end);
    // The pages the guest has mapped show the write.
    let mut mapped = MAPPED.lock().expect("nfs pages");
    if let Some(m) = mapped.get_mut(&node.address()) {
        for (&page, hash) in m.pages.range_mut(off & !(PAGE - 1)..end) {
            let clean = hash_of(node, page) == *hash;
            let (a, b) = (off.max(page), end.min(page + PAGE));
            node.store_local(a, &data[(a - off) as usize..(b - off) as usize])?;
            if clean {
                *hash = hash_of(node, page);
            }
        }
    }
    Ok(data.len())
}

fn hash_of(node: &RamNode, page: u64) -> u64 {
    let mut bytes = [0u8; PAGE as usize];
    node.read_local(page, &mut bytes);
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Brings the pages from `off` to `end` of a file that is being mapped into memory.
pub fn fill(node: &Arc<RamNode>, off: u64, end: u64) -> Result<(), i64> {
    let file = node.remote();
    let missing: Vec<u64> = {
        let mapped = MAPPED.lock().expect("nfs pages");
        let have = mapped.get(&node.address());
        (off / PAGE..end.div_ceil(PAGE))
            .map(|p| p * PAGE)
            .filter(|p| have.is_none_or(|m| !m.pages.contains_key(p)))
            .collect()
    };
    let mut hashes = Vec::with_capacity(missing.len());
    let mut buf = vec![0u8; CHUNK as usize];
    let mut i = 0;
    while i < missing.len() {
        // A run of pages is one read.
        let mut n = 1;
        while i + n < missing.len()
            && (n as u64) < CHUNK / PAGE
            && missing[i + n] == missing[i] + n as u64 * PAGE
        {
            n += 1;
        }
        let part = &mut buf[..n * PAGE as usize];
        let got = read_server(file, missing[i], part)?;
        node.store_local(missing[i], &part[..got])?;
        for &page in &missing[i..i + n] {
            hashes.push((page, hash_of(node, page)));
        }
        i += n;
    }
    let mut mapped = MAPPED.lock().expect("nfs pages");
    let m = mapped.entry(node.address()).or_insert_with(|| Mapped {
        node: Arc::downgrade(node),
        pages: BTreeMap::new(),
    });
    m.pages.extend(hashes);
    ANY_MAPPED.store(true, Ordering::Release);
    drop(mapped);
    keep_flushing();
    Ok(())
}

/// What a program writes through a mapping and never syncs still reaches the server, as the
/// kernel's writeback does it.
fn keep_flushing() {
    static FLUSHER: AtomicU32 = AtomicU32::new(0);
    let me = std::process::id();
    if FLUSHER.swap(me, Ordering::SeqCst) == me {
        return;
    }
    let started = std::thread::Builder::new().stack_size(64 << 10).spawn(|| {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(5));
            // A fork waits for this: no lock is held while the process is cloned.
            let _host = crate::threads::port_host();
            let _ = flush_all();
        }
    });
    if started.is_err() {
        FLUSHER.store(0, Ordering::SeqCst);
    }
}

/// The server's file changed: the mapped pages the guest did not write are read again.
fn refresh_mapped(node: &Arc<RamNode>) {
    if !ANY_MAPPED.load(Ordering::Acquire) {
        return;
    }
    let mut mapped = MAPPED.lock().expect("nfs pages");
    let Some(m) = mapped.get_mut(&node.address()) else {
        return;
    };
    let size = node.local_size();
    m.pages.retain(|&page, _| page < size);
    let mut buf = [0u8; PAGE as usize];
    for (&page, hash) in &mut m.pages {
        if hash_of(node, page) == *hash
            && let Ok(n) = read_server(node.remote(), page, &mut buf)
        {
            buf[n..].fill(0);
            let keep = (size - page).min(PAGE) as usize;
            if node.store_local(page, &buf[..keep]).is_ok() {
                *hash = hash_of(node, page);
            }
        }
    }
}

fn flush_pages(node: &RamNode, pages: &mut BTreeMap<u64, u64>) -> Result<(), i64> {
    let size = node.local_size();
    let mut buf = [0u8; PAGE as usize];
    for (&page, hash) in pages.range_mut(..size) {
        let now = hash_of(node, page);
        if now != *hash {
            let n = node.read_local(page, &mut buf);
            write_server(node.remote(), page, &buf[..n])?;
            *hash = now;
        }
    }
    Ok(())
}

/// Sends to the server what the guest wrote through its mappings of the file.
pub fn flush_node(node: &RamNode) -> Result<(), i64> {
    if !ANY_MAPPED.load(Ordering::Acquire) {
        return Ok(());
    }
    let mut mapped = MAPPED.lock().expect("nfs pages");
    match mapped.get_mut(&node.address()) {
        Some(m) => flush_pages(node, &mut m.pages),
        None => Ok(()),
    }
}

/// The same for all of them (`msync`, `munmap`, the end of the process or of its program).
pub fn flush_all() -> Result<(), i64> {
    if !ANY_MAPPED.load(Ordering::Acquire) {
        return Ok(());
    }
    let mut result = Ok(());
    let mut kept = Vec::new();
    {
        let mut mapped = MAPPED.lock().expect("nfs pages");
        mapped.retain(|_, m| match m.node.upgrade() {
            Some(node) => {
                result = result.and(flush_pages(&node, &mut m.pages));
                kept.push(node);
                true
            }
            None => false,
        });
    }
    // Dropped outside the lock: the last one of a file talks to the broker.
    drop(kept);
    result
}

/// Takes (`lock`) or gives back a range of the file on the server. `false`: another client has
/// a conflicting lock.
pub fn record_lock(
    file: u64,
    owner: u64,
    start: u64,
    end: u64,
    write: bool,
    lock: bool,
) -> Result<bool, i64> {
    let mut m = on(if lock { op::LOCK } else { op::UNLOCK }, file);
    let len = if end == u64::MAX || end == i64::MAX as u64 {
        u64::MAX
    } else {
        end - start + 1
    };
    m.u64(owner).u64(start).u64(len).flag(write);
    let granted = In(&call(&m.0)?).flag()?;
    let mut held = LOCKS.lock().expect("nfs locks");
    if lock && granted && !held.contains(&(file, owner)) {
        held.push((file, owner));
    } else if !lock && start == 0 && len == u64::MAX {
        held.retain(|h| *h != (file, owner));
    }
    Ok(granted)
}

/// Gives back what this process holds for the (file, owner) pairs that `which` picks.
pub fn release_locks(which: impl Fn(u64, u64) -> bool) {
    let mine: Vec<(u64, u64)> = match LOCKS.lock() {
        Ok(held) => held.iter().filter(|h| which(h.0, h.1)).copied().collect(),
        Err(_) => return,
    };
    for (file, owner) in mine {
        let _ = record_lock(file, owner, 0, u64::MAX, false, false);
    }
}

/// The process ends.
pub fn finish() {
    let _ = flush_all();
    release_locks(|_, _| true);
}

/// A fork child starts without the parent's locks.
pub fn in_child() {
    if ANY_MAPPED.load(Ordering::Acquire) {
        keep_flushing();
    }
    if let Ok(mut held) = LOCKS.try_lock() {
        held.clear();
    }
    if !crate::hostfs::remote() {
        host::in_child();
    }
}

/// Before a descriptor of `file` goes to another container, which asks this one about it.
pub fn offer(file: u64) {
    let _ = call(&on(op::OFFER, file).0);
}

/// The last holder of a file is gone: a removed one is now removed on the server.
pub fn forget(file: u64) {
    if file != 0 {
        let _ = call(&on(op::FORGET, file).0);
    }
}

/// The room of the file system of the volume mounted at `point`.
pub fn usage(point: &str) -> Option<Usage> {
    let (mount, _) = of(point)?;
    let mut m = request(op::STATFS);
    m.u32(mount.index);
    let reply = call(&m.0).ok()?;
    let mut r = In(&reply);
    Some(Usage {
        total: r.u64().ok()?,
        free: r.u64().ok()?,
        avail: r.u64().ok()?,
        files: r.u64().ok()?,
        ffree: r.u64().ok()?,
    })
}

/// The line of a mounted volume in the guest's mount table.
pub fn register_mount(
    point: &str,
    source: &str,
    (version, transport): (u32, u32),
    read_only: bool,
    address: &str,
) {
    let proto = ["tcp", "udp", "tcp6", "udp6"][transport as usize & 3];
    let sec = ["sys", "krb5", "krb5i", "krb5p"][(transport >> 2) as usize & 3];
    let rw = if read_only { "ro" } else { "rw" };
    let kind = if version >= 40 { "nfs4" } else { "nfs" };
    let vers = match version {
        40.. => format!("4.{}", version - 40),
        v => v.to_string(),
    };
    let options = format!("{rw},relatime,vers={vers},proto={proto},sec={sec},addr={address}");
    mounts::add_nfs(point, source, kind, &options);
}
