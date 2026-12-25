//! A small NFS server held in memory: portmapper, mount, NFSv3 with its lock manager, and NFSv4.0
//! to 4.2, as far as a client of ordinary files needs. It exports `/export`.

use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasher, RandomState};
use std::io::{Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const EXPORT: u64 = 2;
const REG: u32 = 1;
const DIR: u32 = 2;
const LNK: u32 = 5;

const NOENT: u32 = 2;
const EXIST: u32 = 17;
const NOTDIR: u32 = 20;
const NOTEMPTY: u32 = 66;
const STALE: u32 = 70;
const DENIED: u32 = 10010;
const GRACE: u32 = 10013;
const STALE_CLIENTID: u32 = 10022;
const STALE_STATEID: u32 = 10023;
const BADSESSION: u32 = 10052;
const MINOR_MISMATCH: u32 = 10021;

#[derive(Default, Clone)]
pub struct Node {
    pub kind: u32,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub data: Vec<u8>,
    entries: BTreeMap<Vec<u8>, u64>,
    nlink: u32,
    atime: (u64, u32),
    mtime: (u64, u32),
    ctime: (u64, u32),
    change: u64,
}

pub struct Lock {
    pub file: u64,
    pub owner: Vec<u8>,
    pub start: u64,
    /// Exclusive.
    pub end: u64,
    pub write: bool,
}

#[derive(Default)]
pub struct State {
    nodes: HashMap<u64, Node>,
    next: u64,
    clock: u64,
    pub locks: Vec<Lock>,
    /// The minor versions of 4 that requests came in, and whether 3 was spoken.
    pub minors: Vec<u32>,
    pub version3: bool,
    /// The newest minor version of 4 answered.
    pub newest: u32,
    /// Requests that came in datagrams.
    pub datagrams: u64,
    /// Which run of the server this is, from 1; it names clients and states.
    boot: u64,
    /// Until when only locks of the run before are taken.
    grace: Option<Instant>,
    /// Locks taken back after a restart.
    pub reclaimed: u32,
}

impl State {
    fn now(&mut self) -> (u64, u32) {
        self.clock += 1;
        let d = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock");
        (d.as_secs(), d.subsec_nanos())
    }

    fn touch(&mut self, id: u64) {
        let now = self.now();
        let clock = self.clock;
        if let Some(n) = self.nodes.get_mut(&id) {
            (n.mtime, n.ctime, n.change) = (now, now, clock);
        }
    }

    fn node(&mut self, id: u64) -> Result<&mut Node, u32> {
        self.nodes.get_mut(&id).ok_or(STALE)
    }

    fn child(&mut self, dir: u64, name: &[u8]) -> Result<u64, u32> {
        let d = self.node(dir)?;
        if d.kind != DIR {
            return Err(NOTDIR);
        }
        d.entries.get(name).copied().ok_or(NOENT)
    }

    fn add(&mut self, dir: u64, name: &[u8], kind: u32, mode: u32) -> Result<u64, u32> {
        match self.child(dir, name) {
            Ok(_) => return Err(EXIST),
            Err(NOENT) => {}
            Err(e) => return Err(e),
        }
        self.next += 1;
        let id = self.next;
        let now = self.now();
        self.nodes.insert(
            id,
            Node {
                kind,
                mode,
                nlink: if kind == DIR { 2 } else { 1 },
                atime: now,
                mtime: now,
                ctime: now,
                change: self.clock,
                ..Node::default()
            },
        );
        self.node(dir)?.entries.insert(name.to_vec(), id);
        self.touch(dir);
        Ok(id)
    }

    fn unlink(&mut self, dir: u64, name: &[u8]) -> Result<(), u32> {
        let id = self.child(dir, name)?;
        if self.node(id)?.kind == DIR && !self.node(id)?.entries.is_empty() {
            return Err(NOTEMPTY);
        }
        self.node(dir)?.entries.remove(name);
        self.touch(dir);
        let n = self.node(id)?;
        n.nlink -= 1;
        if n.nlink == 0 || n.kind == DIR {
            self.nodes.remove(&id);
        }
        Ok(())
    }

    fn rename(&mut self, from: u64, name: &[u8], to: u64, new: &[u8]) -> Result<(), u32> {
        let id = self.child(from, name)?;
        if let Ok(old) = self.child(to, new) {
            if old == id {
                return Ok(());
            }
            self.unlink(to, new)?;
        }
        self.node(from)?.entries.remove(name);
        self.node(to)?.entries.insert(new.to_vec(), id);
        self.touch(from);
        self.touch(to);
        Ok(())
    }

    fn link(&mut self, id: u64, dir: u64, name: &[u8]) -> Result<(), u32> {
        if self.child(dir, name).is_ok() {
            return Err(EXIST);
        }
        self.node(id)?.nlink += 1;
        self.node(dir)?.entries.insert(name.to_vec(), id);
        self.touch(dir);
        Ok(())
    }

    fn write(&mut self, id: u64, off: u64, data: &[u8]) -> Result<(), u32> {
        let n = self.node(id)?;
        let end = off as usize + data.len();
        if n.data.len() < end {
            n.data.resize(end, 0);
        }
        n.data[off as usize..end].copy_from_slice(data);
        self.touch(id);
        Ok(())
    }

    fn read(&mut self, id: u64, off: u64, len: u32) -> Result<(Vec<u8>, bool), u32> {
        let n = self.node(id)?;
        let from = (off as usize).min(n.data.len());
        let to = (from + len as usize).min(n.data.len());
        Ok((n.data[from..to].to_vec(), to == n.data.len()))
    }

    fn conflict(&self, file: u64, owner: &[u8], start: u64, end: u64, write: bool) -> bool {
        self.locks.iter().any(|l| {
            l.file == file
                && l.owner != owner
                && l.start < end
                && start < l.end
                && (write || l.write)
        })
    }

    /// Forgets every lock and every client, as a server that restarts, and then takes locks
    /// back for some seconds.
    pub fn restart(&mut self) {
        self.locks.clear();
        self.boot += 1;
        self.grace = Some(Instant::now() + Duration::from_secs(12));
    }

    fn in_grace(&self) -> bool {
        self.grace.is_some_and(|until| Instant::now() < until)
    }

    /// A state of this run that carries `name`.
    fn stateid(&self, name: [u8; 8]) -> [u8; 16] {
        let mut id = [0; 16];
        id[..8].copy_from_slice(&self.boot.to_be_bytes());
        id[8..].copy_from_slice(&name);
        id
    }

    fn current(&self, id: &[u8]) -> Result<(), u32> {
        if id[..8] == self.boot.to_be_bytes() {
            Ok(())
        } else {
            Err(STALE_STATEID)
        }
    }

    /// Takes or converts a range of `owner`.
    fn lock(&mut self, file: u64, owner: &[u8], start: u64, end: u64, write: bool) -> bool {
        if self.conflict(file, owner, start, end, write) {
            return false;
        }
        self.unlock(file, owner, start, end);
        self.locks.push(Lock {
            file,
            owner: owner.to_vec(),
            start,
            end,
            write,
        });
        true
    }

    fn unlock(&mut self, file: u64, owner: &[u8], start: u64, end: u64) {
        let mut kept = Vec::new();
        for l in self.locks.drain(..) {
            if l.file != file || l.owner != owner || l.end <= start || end <= l.start {
                kept.push(l);
                continue;
            }
            for (a, b) in [(l.start, start), (end, l.end)] {
                if a < b {
                    let owner = l.owner.clone();
                    kept.push(Lock {
                        file,
                        owner,
                        start: a,
                        end: b,
                        write: l.write,
                    });
                }
            }
        }
        self.locks = kept;
    }

    /// The names in the top of the export.
    pub fn names(&self) -> Vec<String> {
        let entries = &self.nodes[&EXPORT].entries;
        entries
            .keys()
            .map(|n| String::from_utf8_lossy(n).to_string())
            .collect()
    }

    /// The file at `path` inside the export.
    pub fn file(&mut self, path: &str) -> Option<(u64, Node)> {
        let mut at = EXPORT;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            at = self.child(at, part.as_bytes()).ok()?;
        }
        Some((at, self.nodes.get(&at)?.clone()))
    }

    /// Writes a file in the top of the export, as another client of the server would.
    pub fn put(&mut self, name: &str, data: &[u8]) {
        let id = match self.child(EXPORT, name.as_bytes()) {
            Ok(id) => id,
            Err(_) => self
                .add(EXPORT, name.as_bytes(), REG, 0o644)
                .expect("a new name"),
        };
        self.nodes.get_mut(&id).expect("just found").data.clear();
        self.write(id, 0, data).expect("write");
    }
}

/// One port number of `address` bound for both protocols, `first` if it can be (0 lets the
/// system choose). Windows reserves ranges of ports for one protocol and not the other, so a
/// number that TCP gave may be refused to UDP.
pub fn bind_both(address: IpAddr, first: u16) -> Result<(TcpListener, UdpSocket), String> {
    const TRIES: u32 = 32;
    let mut port = first;
    let mut why = String::new();
    for _ in 0..TRIES {
        match TcpListener::bind((address, port)) {
            Err(e) => why = format!("TCP port {port} of {address}: {e}"),
            Ok(listener) => {
                let port = listener.local_addr().map_err(|e| e.to_string())?.port();
                match UdpSocket::bind((address, port)) {
                    Ok(socket) => return Ok((listener, socket)),
                    Err(e) => why = format!("UDP port {port} of {address}: {e}"),
                }
            }
        }
        // Not the system's next number, which is likely in the same reserved range: a random
        // one below the ports that Windows gives out.
        port = 10_000 + (RandomState::new().hash_one(()) % (49_152 - 10_000)) as u16;
    }
    Err(format!(
        "no port for TCP and UDP in {TRIES} tries, the last: {why}"
    ))
}

#[derive(Clone)]
pub struct Server {
    state: Arc<Mutex<State>>,
    /// The one port of mount, NFS and the lock manager.
    pub port: u16,
}

impl Server {
    /// Listens on `address`; with `portmap`, also on port 111 of it. The error says which port
    /// could not be bound.
    pub fn start(address: impl Into<IpAddr>, portmap: bool) -> Result<Server, String> {
        let address = address.into();
        let (listener, socket) = bind_both(address, 0)?;
        let port = socket.local_addr().map_err(|e| e.to_string())?.port();
        let mut state = State {
            next: EXPORT,
            newest: 2,
            boot: 1,
            ..State::default()
        };
        let root = |mode| Node {
            kind: DIR,
            mode,
            nlink: 2,
            ..Node::default()
        };
        let mut top = root(0o755);
        top.entries.insert(b"export".to_vec(), EXPORT);
        state.nodes.insert(1, top);
        state.nodes.insert(EXPORT, root(0o777));
        let server = Server {
            state: Arc::new(Mutex::new(state)),
            port,
        };
        let mut listeners = vec![listener];
        let mut sockets = vec![socket];
        if portmap {
            let fail = |proto, e| {
                let why = format!("{proto} port 111 of {address}: {e}");
                eprintln!("no portmapper, {why}");
                why
            };
            listeners.push(TcpListener::bind((address, 111)).map_err(|e| fail("TCP", e))?);
            sockets.push(UdpSocket::bind((address, 111)).map_err(|e| fail("UDP", e))?);
        }
        for socket in sockets {
            let s = server.clone();
            std::thread::spawn(move || s.datagrams(socket));
        }
        for l in listeners {
            let s = server.clone();
            std::thread::spawn(move || {
                for stream in l.incoming().flatten() {
                    let s = s.clone();
                    std::thread::spawn(move || s.serve(stream));
                }
            });
        }
        Ok(server)
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn datagrams(&self, socket: UdpSocket) {
        let mut message = vec![0; 1 << 16];
        loop {
            let Ok((n, from)) = socket.recv_from(&mut message) else {
                continue;
            };
            self.state().datagrams += 1;
            if let Some(reply) = self.answer(&message[..n]) {
                // A reply that does not fit a datagram is lost, as on a real server.
                let _ = socket.send_to(&reply, from);
            }
        }
    }

    fn serve(&self, mut stream: TcpStream) {
        loop {
            let mut message = Vec::new();
            loop {
                let mut mark = [0; 4];
                if stream.read_exact(&mut mark).is_err() {
                    return;
                }
                let mark = u32::from_be_bytes(mark);
                let at = message.len();
                message.resize(at + (mark & 0x7fff_ffff) as usize, 0);
                if stream.read_exact(&mut message[at..]).is_err() {
                    return;
                }
                if mark & 0x8000_0000 != 0 {
                    break;
                }
            }
            let Some(reply) = self.answer(&message) else {
                return;
            };
            let mut out = (0x8000_0000 | reply.len() as u32).to_be_bytes().to_vec();
            out.extend_from_slice(&reply);
            if stream.write_all(&out).is_err() {
                return;
            }
        }
    }

    fn answer(&self, message: &[u8]) -> Option<Vec<u8>> {
        let mut r = Xdr(message);
        let (xid, _call, _rpc) = (r.u32()?, r.u32()?, r.u32()?);
        let (program, version, procedure) = (r.u32()?, r.u32()?, r.u32()?);
        r.u32()?;
        r.bytes()?;
        r.u32()?;
        r.bytes()?;
        let mut m = Out::default();
        // An accepted reply with an empty verifier and success.
        m.u32(xid).u32(1).u32(0).u32(0).u32(0).u32(0);
        let mut state = self.state();
        match program {
            // PMAPPROC_GETPORT, or RPCBPROC_GETADDR with a universal address.
            100_000 if version == 2 => {
                m.u32(u32::from(self.port));
            }
            100_000 => {
                let address = format!("::.{}.{}", self.port >> 8, self.port & 255);
                m.bytes(address.as_bytes());
            }
            100_005 => {
                let path = r.bytes()?;
                if path == b"/export" {
                    m.u32(0).handle(EXPORT).u32(1).u32(1);
                } else {
                    m.u32(NOENT);
                }
            }
            100_021 => nlm(&mut state, procedure, &mut r, &mut m)?,
            100_003 if version == 3 => {
                state.version3 = true;
                v3(&mut state, procedure, &mut r, &mut m)?;
            }
            100_003 => v4(&mut state, &mut r, &mut m)?,
            _ => return None,
        }
        Some(m.0)
    }
}

struct Xdr<'a>(&'a [u8]);

impl<'a> Xdr<'a> {
    fn fixed(&mut self, n: usize) -> Option<&'a [u8]> {
        let padded = n.div_ceil(4) * 4;
        let all = self.0;
        (padded <= all.len()).then(|| {
            self.0 = &all[padded..];
            &all[..n]
        })
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.fixed(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_be_bytes(self.fixed(8)?.try_into().ok()?))
    }

    fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = self.u32()?;
        self.fixed(n as usize)
    }

    fn handle(&mut self) -> Option<u64> {
        Some(u64::from_be_bytes(self.bytes()?.try_into().ok()?))
    }

    fn bitmap(&mut self) -> Option<Vec<u32>> {
        let mut numbers = Vec::new();
        for word in 0..self.u32()? {
            let bits = self.u32()?;
            numbers.extend(
                (0..32)
                    .filter(|b| bits & 1 << b != 0)
                    .map(|b| word * 32 + b),
            );
        }
        Some(numbers)
    }
}

#[derive(Default)]
struct Out(Vec<u8>);

impl Out {
    fn u32(&mut self, v: u32) -> &mut Out {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }

    fn u64(&mut self, v: u64) -> &mut Out {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }

    fn fixed(&mut self, b: &[u8]) -> &mut Out {
        self.0.extend_from_slice(b);
        self.0.resize(self.0.len().div_ceil(4) * 4, 0);
        self
    }

    fn bytes(&mut self, b: &[u8]) -> &mut Out {
        self.u32(b.len() as u32).fixed(b)
    }

    fn handle(&mut self, id: u64) -> &mut Out {
        self.bytes(&id.to_be_bytes())
    }
}

/// `fattr3`.
fn attributes3(m: &mut Out, id: u64, n: &Node) {
    let size = n.data.len() as u64;
    m.u32(n.kind).u32(n.mode).u32(n.nlink).u32(n.uid).u32(n.gid);
    m.u64(size).u64(size).u64(0).u64(1).u64(id);
    for (s, ns) in [n.atime, n.mtime, n.ctime] {
        m.u32(s as u32).u32(ns);
    }
}

fn post3(state: &State, m: &mut Out, id: u64) {
    match state.nodes.get(&id) {
        Some(n) => attributes3(m.u32(1), id, n),
        None => {
            m.u32(0);
        }
    }
}

/// `sattr3`, applied to the node.
fn set3(state: &mut State, r: &mut Xdr, id: u64) -> Option<()> {
    let mut values = [None; 3];
    for v in &mut values {
        if r.u32()? == 1 {
            *v = Some(r.u32()?);
        }
    }
    let size = if r.u32()? == 1 { Some(r.u64()?) } else { None };
    let mut times = [None; 2];
    for t in &mut times {
        if r.u32()? == 2 {
            *t = Some((u64::from(r.u32()?), r.u32()?));
        }
    }
    apply(state, id, values, size, times);
    Some(())
}

fn apply(
    state: &mut State,
    id: u64,
    [mode, uid, gid]: [Option<u32>; 3],
    size: Option<u64>,
    times: [Option<(u64, u32)>; 2],
) {
    if size.is_some() {
        state.touch(id);
    }
    let now = state.now();
    let clock = state.clock;
    if let Some(n) = state.nodes.get_mut(&id) {
        n.mode = mode.unwrap_or(n.mode);
        n.uid = uid.unwrap_or(n.uid);
        n.gid = gid.unwrap_or(n.gid);
        if let Some(size) = size {
            n.data.resize(size as usize, 0);
        }
        n.atime = times[0].unwrap_or(n.atime);
        n.mtime = times[1].unwrap_or(n.mtime);
        (n.ctime, n.change) = (now, clock);
    }
}

/// The status, then the directory's `wcc_data` (none).
fn done(m: &mut Out, result: Result<(), u32>) {
    m.u32(result.err().unwrap_or(0)).u32(0).u32(0);
}

fn v3(state: &mut State, procedure: u32, r: &mut Xdr, m: &mut Out) -> Option<()> {
    let id = r.handle()?;
    if !state.nodes.contains_key(&id) {
        m.u32(STALE).u32(0).u32(0);
        return Some(());
    }
    match procedure {
        // GETATTR
        1 => attributes3(m.u32(0), id, &state.nodes[&id]),
        // SETATTR
        2 => {
            set3(state, r, id)?;
            done(m, Ok(()));
        }
        // LOOKUP
        3 => match state.child(id, r.bytes()?) {
            Ok(child) => {
                post3(state, m.u32(0).handle(child), child);
                post3(state, m, id);
            }
            Err(e) => post3(state, m.u32(e), id),
        },
        // READLINK
        5 => {
            let target = state.nodes[&id].data.clone();
            post3(state, m.u32(0), id);
            m.bytes(&target);
        }
        // READ
        6 => {
            let (off, len) = (r.u64()?, r.u32()?);
            let (data, eof) = state.read(id, off, len).ok()?;
            post3(state, m.u32(0), id);
            m.u32(data.len() as u32).u32(u32::from(eof)).bytes(&data);
        }
        // WRITE
        7 => {
            let (off, _count, _stable) = (r.u64()?, r.u32()?, r.u32()?);
            let data = r.bytes()?;
            state.write(id, off, data).ok()?;
            m.u32(0).u32(0).u32(0).u32(data.len() as u32).u32(2).u64(0);
        }
        // CREATE, MKDIR, SYMLINK, MKNOD
        8..=11 => {
            let name = r.bytes()?;
            let kind = match procedure {
                8 => {
                    r.u32()?;
                    REG
                }
                9 => DIR,
                10 => LNK,
                _ => r.u32()?,
            };
            match state.add(id, name, kind, 0o777) {
                Ok(made) => {
                    set3(state, r, made)?;
                    if kind == LNK {
                        state.nodes.get_mut(&made)?.data = r.bytes()?.to_vec();
                    }
                    post3(state, m.u32(0).u32(1).handle(made), made);
                    m.u32(0).u32(0);
                }
                Err(e) => done(m, Err(e)),
            }
        }
        // COMMIT: no change data, then the verifier of this run.
        21 => {
            m.u32(0).u32(0).u32(0).u64(state.boot);
        }
        // REMOVE, RMDIR
        12 | 13 => {
            let result = state.unlink(id, r.bytes()?);
            done(m, result);
        }
        // RENAME
        14 => {
            let name = r.bytes()?;
            let (to, new) = (r.handle()?, r.bytes()?);
            let result = state.rename(id, name, to, new);
            done(m, result);
            m.u32(0).u32(0);
        }
        // LINK
        15 => {
            let (dir, name) = (r.handle()?, r.bytes()?);
            let result = state.link(id, dir, name);
            m.u32(result.err().unwrap_or(0)).u32(0).u32(0).u32(0);
        }
        // READDIRPLUS
        17 => {
            let cookie = r.u64()? as usize;
            let entries: Vec<(Vec<u8>, u64)> = state.nodes[&id]
                .entries
                .iter()
                .map(|(n, &i)| (n.clone(), i))
                .collect();
            post3(state, m.u32(0), id);
            m.u64(0);
            // Few at a time, so the client has to ask again.
            for (at, (name, child)) in entries.iter().enumerate().skip(cookie).take(3) {
                m.u32(1).u64(*child).bytes(name).u64(at as u64 + 1);
                post3(state, m, *child);
                m.u32(1).handle(*child);
            }
            m.u32(0).u32(u32::from(cookie + 3 >= entries.len()));
        }
        // FSSTAT
        18 => {
            post3(state, m.u32(0), id);
            for v in [1 << 30, 1 << 29, 1 << 29, 1000, 900, 900] {
                m.u64(v);
            }
            m.u32(0);
        }
        _ => return None,
    }
    Some(())
}

fn nlm(state: &mut State, procedure: u32, r: &mut Xdr, m: &mut Out) -> Option<()> {
    let cookie = r.bytes()?.to_vec();
    let mut write = false;
    if procedure == 2 {
        r.u32()?;
        write = r.u32()? != 0;
    }
    let mut owner = r.bytes()?.to_vec();
    let file = r.handle()?;
    owner.extend_from_slice(r.bytes()?);
    r.u32()?;
    let (start, len) = (r.u64()?, r.u64()?);
    let end = if len == 0 { u64::MAX } else { start + len };
    let reclaim = procedure == 2 && r.u32()? != 0;
    let status = match procedure {
        // NLM4_DENIED_GRACE_PERIOD for a new lock, and for a reclaim after the period.
        2 if state.in_grace() != reclaim => {
            if reclaim {
                1
            } else {
                4
            }
        }
        2 => {
            let taken = state.lock(file, &owner, start, end, write);
            state.reclaimed += u32::from(taken && reclaim);
            u32::from(!taken)
        }
        4 => {
            state.unlock(file, &owner, start, end);
            0
        }
        _ => return None,
    };
    m.bytes(&cookie).u32(status);
    Some(())
}

/// The `fattr4` of the attributes asked for.
fn attributes4(m: &mut Out, id: u64, n: &Node, wanted: &[u32]) {
    let mut v = Out::default();
    let mut present = Vec::new();
    for &a in wanted {
        match a {
            1 => {
                v.u32(n.kind);
            }
            3 => {
                v.u64(n.change);
            }
            4 | 45 => {
                v.u64(n.data.len() as u64);
            }
            8 => {
                v.u64(1).u64(0);
            }
            20 => {
                v.u64(id);
            }
            22 | 23 => {
                v.u64(1000);
            }
            33 => {
                v.u32(n.mode);
            }
            35 => {
                v.u32(n.nlink);
            }
            36 => {
                v.bytes(n.uid.to_string().as_bytes());
            }
            37 => {
                v.bytes(n.gid.to_string().as_bytes());
            }
            42 | 43 => {
                v.u64(1 << 29);
            }
            44 => {
                v.u64(1 << 30);
            }
            47 => {
                v.u64(n.atime.0).u32(n.atime.1);
            }
            52 => {
                v.u64(n.ctime.0).u32(n.ctime.1);
            }
            53 => {
                v.u64(n.mtime.0).u32(n.mtime.1);
            }
            _ => continue,
        }
        present.push(a);
    }
    let words = present.iter().max().map_or(0, |&a| a / 32 + 1);
    m.u32(words);
    for word in 0..words {
        let bits = present.iter().filter(|&&a| a / 32 == word);
        m.u32(bits.fold(0, |all, a| all | 1 << (a % 32)));
    }
    m.bytes(&v.0);
}

/// Reads a `fattr4` to set, and applies it.
fn set4(state: &mut State, r: &mut Xdr, id: u64) -> Option<()> {
    let numbers = r.bitmap()?;
    let mut v = Xdr(r.bytes()?);
    let (mut values, mut size, mut times) = ([None; 3], None, [None; 2]);
    for a in numbers {
        match a {
            4 => size = Some(v.u64()?),
            33 => values[0] = Some(v.u32()?),
            36 => values[1] = std::str::from_utf8(v.bytes()?).ok()?.parse().ok(),
            37 => values[2] = std::str::from_utf8(v.bytes()?).ok()?.parse().ok(),
            48 | 54 => {
                v.u32()?;
                times[usize::from(a == 54)] = Some((v.u64()?, v.u32()?));
            }
            _ => return None,
        }
    }
    apply(state, id, values, size, times);
    Some(())
}

const STATE: [u8; 8] = [7; 8];

/// One operation: its results after the status, or the status of its failure.
fn operation(
    state: &mut State,
    op: u32,
    minor: u32,
    r: &mut Xdr,
    at: &mut u64,
    saved: &mut u64,
    m: &mut Out,
) -> Option<Result<(), u32>> {
    let here = *at;
    let result = match op {
        // CLOSE
        4 => {
            r.u32()?;
            state.current(r.fixed(16)?).map(|()| {
                m.fixed(&state.stateid(STATE));
            })
        }
        // CREATE
        6 => {
            let kind = r.u32()?;
            let target = if kind == LNK { r.bytes()? } else { &[] };
            let name = r.bytes()?;
            state.add(here, name, kind, 0o777).and_then(|made| {
                set4(state, r, made).ok_or(STALE)?;
                state.node(made)?.data = target.to_vec();
                *at = made;
                m.u32(1).u64(0).u64(0).u32(0);
                Ok(())
            })
        }
        // GETATTR
        9 => {
            let wanted = r.bitmap()?;
            state.node(here).map(|n| attributes4(m, here, n, &wanted))
        }
        // GETFH
        10 => {
            m.handle(here);
            Ok(())
        }
        // LINK
        11 => {
            let name = r.bytes()?;
            state.link(*saved, here, name).map(|()| {
                m.u32(1).u64(0).u64(0);
            })
        }
        // LOCK
        12 => {
            let kind = r.u32()?;
            let reclaim = r.u32()? != 0;
            let (start, len) = (r.u64()?, r.u64()?);
            let (from, owner) = if r.u32()? == 1 {
                r.u32()?;
                let open = r.fixed(16)?;
                r.u32()?;
                r.u64()?;
                (open, r.bytes()?.to_vec())
            } else {
                // The stateid of an existing lock owner carries its name.
                let id = r.fixed(16)?;
                r.u32()?;
                (id, id[8..].to_vec())
            };
            let end = start.saturating_add(len);
            if let Err(e) = state.current(from) {
                Err(e)
            } else if state.in_grace() != reclaim {
                Err(GRACE)
            } else if state.lock(here, &owner, start, end, kind == 2) {
                state.reclaimed += u32::from(reclaim);
                m.fixed(&state.stateid(owner.as_slice().try_into().ok()?));
                Ok(())
            } else {
                m.u64(0).u64(1).u32(2).u64(0).bytes(b"other");
                Err(DENIED)
            }
        }
        // LOCKU
        14 => {
            r.u32()?;
            r.u32()?;
            let id = r.fixed(16)?;
            let (start, len) = (r.u64()?, r.u64()?);
            state.current(id).map(|()| {
                state.unlock(here, &id[8..], start, start.saturating_add(len));
                m.fixed(id);
            })
        }
        // LOOKUP
        15 => {
            let name = r.bytes()?;
            state.child(here, name).map(|child| *at = child)
        }
        // OPEN
        18 => {
            r.u32()?;
            r.u32()?;
            r.u32()?;
            let client = r.u64()?;
            r.bytes()?;
            let create = r.u32()? == 1;
            let mut made = None;
            if create {
                r.u32()?;
            }
            // The attributes come before the name: read them once the file exists.
            let attributes = create.then(|| {
                let start = r.0;
                r.bitmap()?;
                r.bytes()?;
                Some(start)
            });
            // By name, or the file held before a restart.
            let previous = r.u32()? == 1;
            let name = if previous {
                r.u32()?;
                &[]
            } else {
                r.bytes()?
            };
            // With sessions the client is the session's.
            let refused = if minor == 0 && client != state.boot {
                Some(STALE_CLIENTID)
            } else {
                (state.in_grace() != previous).then_some(GRACE)
            };
            let found = match attributes {
                _ if refused.is_some() => Err(refused?),
                _ if previous => Ok(here),
                Some(a) => state.add(here, name, REG, 0o644).inspect(|&id| {
                    made = a.map(|a| (a, id));
                }),
                None => state.child(here, name),
            };
            if let Some((a, id)) = made {
                set4(state, &mut Xdr(a), id)?;
            }
            found.map(|id| {
                *at = id;
                // The state, the change of the directory, confirm (4.0), no delegation.
                m.fixed(&state.stateid(STATE)).u32(1).u64(0).u64(0);
                m.u32(if minor == 0 { 2 } else { 0 }).u32(0).u32(0);
            })
        }
        // OPEN_CONFIRM
        20 => {
            let id = r.fixed(16)?;
            r.u32()?;
            state.current(id).map(|()| {
                m.fixed(&state.stateid(STATE));
            })
        }
        // PUTFH
        22 => {
            *at = r.handle()?;
            state.node(*at).map(|_| ())
        }
        // PUTROOTFH
        24 => {
            *at = 1;
            Ok(())
        }
        // READ
        25 => {
            r.fixed(16)?;
            let (off, len) = (r.u64()?, r.u32()?);
            state.read(here, off, len).map(|(data, eof)| {
                m.u32(u32::from(eof)).bytes(&data);
            })
        }
        // READDIR
        26 => {
            let cookie = r.u64()? as usize;
            r.fixed(8)?;
            r.u32()?;
            r.u32()?;
            let wanted = r.bitmap()?;
            let entries: Vec<(Vec<u8>, u64)> = state
                .node(here)
                .ok()?
                .entries
                .iter()
                .map(|(n, &i)| (n.clone(), i))
                .collect();
            m.u64(0);
            for (at, (name, child)) in entries.iter().enumerate().skip(cookie).take(3) {
                // Cookies 0 to 2 are reserved.
                m.u32(1).u64(at as u64 + 1).bytes(name);
                attributes4(m, *child, &state.nodes[child], &wanted);
            }
            m.u32(0).u32(u32::from(cookie + 3 >= entries.len()));
            Ok(())
        }
        // READLINK
        27 => state.node(here).map(|n| {
            m.bytes(&n.data);
        }),
        // REMOVE
        28 => {
            let name = r.bytes()?;
            state.unlink(here, name).map(|()| {
                m.u32(1).u64(0).u64(0);
            })
        }
        // RENAME
        29 => {
            let (name, new) = (r.bytes()?, r.bytes()?);
            state.rename(*saved, name, here, new).map(|()| {
                m.u32(1).u64(0).u64(0).u32(1).u64(0).u64(0);
            })
        }
        // RENEW
        30 => {
            if r.u64()? == state.boot {
                Ok(())
            } else {
                Err(STALE_CLIENTID)
            }
        }
        // SAVEFH
        32 => {
            *saved = here;
            Ok(())
        }
        // SETATTR
        34 => {
            r.fixed(16)?;
            set4(state, r, here)?;
            m.u32(0);
            Ok(())
        }
        // SETCLIENTID
        35 => {
            r.u64()?;
            r.bytes()?;
            r.u32()?;
            r.bytes()?;
            r.bytes()?;
            r.u32()?;
            m.u64(state.boot).u64(2);
            Ok(())
        }
        // SETCLIENTID_CONFIRM
        36 => {
            r.u64()?;
            r.fixed(8)?;
            Ok(())
        }
        // WRITE
        38 => {
            r.fixed(16)?;
            let off = r.u64()?;
            r.u32()?;
            let data = r.bytes()?;
            state.write(here, off, data).map(|()| {
                m.u32(data.len() as u32).u32(2).u64(0);
            })
        }
        // EXCHANGE_ID
        42 => {
            r.u64()?;
            r.bytes()?;
            r.u32()?;
            r.u32()?;
            r.u32()?;
            // Client, sequence, flags, no protection, owner, scope, no implementation id.
            m.u64(state.boot)
                .u32(1)
                .u32(0)
                .u32(0)
                .u64(0)
                .bytes(b"s")
                .bytes(b"s")
                .u32(0);
            Ok(())
        }
        // CREATE_SESSION
        43 => {
            r.u64()?;
            let sequence = r.u32()?;
            let session = state.stateid([3; 8]);
            m.fixed(&session).u32(sequence).u32(0);
            for _ in 0..2 {
                for v in [0, 1 << 20, 1 << 20, 4096, 64, 1, 0] {
                    m.u32(v);
                }
            }
            Ok(())
        }
        // SEQUENCE
        53 => {
            let id = r.fixed(16)?;
            let (sequence, slot) = (r.u32()?, r.u32()?);
            r.u32()?;
            r.u32()?;
            if state.current(id).is_err() {
                Err(BADSESSION)
            } else {
                m.fixed(id).u32(sequence).u32(slot).u32(0).u32(0).u32(0);
                Ok(())
            }
        }
        // RECLAIM_COMPLETE
        58 => {
            r.u32()?;
            Ok(())
        }
        _ => return None,
    };
    Some(result)
}

fn v4(state: &mut State, r: &mut Xdr, m: &mut Out) -> Option<()> {
    r.bytes()?;
    let (minor, count) = (r.u32()?, r.u32()?);
    if minor > state.newest {
        m.u32(MINOR_MISMATCH).bytes(b"").u32(0);
        return Some(());
    }
    if !state.minors.contains(&minor) {
        state.minors.push(minor);
    }
    let (mut at, mut saved, mut status, mut ran) = (1, 1, 0, 0);
    let mut results = Out::default();
    while ran < count && status == 0 {
        let op = r.u32()?;
        let mut body = Out::default();
        let result = operation(state, op, minor, r, &mut at, &mut saved, &mut body)?;
        status = result.err().unwrap_or(0);
        results.u32(op).u32(status);
        if status == 0 || status == DENIED {
            results.0.extend_from_slice(&body.0);
        }
        ran += 1;
    }
    m.u32(status).bytes(b"").u32(ran);
    m.0.extend_from_slice(&results.0);
    Some(())
}
