//! NFS version 4 (RFC 7530 and, with sessions, RFC 8881): one port, compound requests, state for
//! created files and locks.

use super::krb5::rpcsec::Security;
use super::xdr::{Cred, In, Out, Rpc};
use super::{
    Entry, Fh, Kind, Lock, New, Protocol, Ranges, Set, Stat, Time, Usage, errno, give_back,
};
use crate::sys::errno::{EAGAIN, EIO, ENOENT};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

const NFS: u32 = 100_003;
const CHUNK: u32 = 1 << 17;

const CLOSE: u32 = 4;
const CREATE: u32 = 6;
const GETATTR: u32 = 9;
const GETFH: u32 = 10;
const LINK: u32 = 11;
const LOCK: u32 = 12;
const LOCKU: u32 = 14;
const LOOKUP: u32 = 15;
const OPEN: u32 = 18;
const OPEN_CONFIRM: u32 = 20;
const PUTFH: u32 = 22;
const PUTROOTFH: u32 = 24;
const READ: u32 = 25;
const READDIR: u32 = 26;
const READLINK: u32 = 27;
const REMOVE: u32 = 28;
const RENAME: u32 = 29;
const RENEW: u32 = 30;
const SAVEFH: u32 = 32;
const SETATTR: u32 = 34;
const SETCLIENTID: u32 = 35;
const SETCLIENTID_CONFIRM: u32 = 36;
const WRITE: u32 = 38;
const EXCHANGE_ID: u32 = 42;
const CREATE_SESSION: u32 = 43;
const SEQUENCE: u32 = 53;
const RECLAIM_COMPLETE: u32 = 58;

const ERR_DENIED: u32 = 10010;
const ERR_COMPLETE_ALREADY: u32 = 10054;
/// Seconds a call waits for a server in its grace period, which lasts 90 by default.
const GRACE_WAIT: u32 = 120;
/// The server restarted and only takes locks back for now.
const ERR_GRACE: u32 = 10013;
/// The server is busy (a delegation is being recalled, say): the same request goes again.
const ERR_DELAY: u32 = 10008;
const DELAY_TRIES: u32 = 50;
/// The server no longer knows the client or the state: it restarted or the lease ran out.
const ERR_STALE_CLIENTID: u32 = 10022;
const ERR_STALE_STATEID: u32 = 10023;
/// The lease ran out.
const ERR_EXPIRED: u32 = 10011;
/// The server no longer knows the session: it restarted or the lease ran out.
const ERR_BADSESSION: u32 = 10052;
const ERR_DEADSESSION: u32 = 10078;

/// The attributes asked for, by their numbers: type, change, size, fsid, fileid, mode, numlinks,
/// owner, owner_group, space_used, time_access, time_metadata, time_modify.
const WANTED: [u32; 13] = [1, 3, 4, 8, 20, 33, 35, 36, 37, 45, 47, 52, 53];
/// files_free, files_total, space_avail, space_free, space_total.
const FILESYSTEM: [u32; 5] = [22, 23, 42, 43, 44];

/// A state id: a sequence number and twelve bytes of the server's.
type StateId = [u8; 16];

/// What the server knows of one lock owner of one file.
#[derive(Clone)]
struct Held {
    open: StateId,
    lock: Option<StateId>,
    open_seq: u32,
    lock_seq: u32,
    ranges: Ranges,
    cred: Cred,
}

pub struct V4 {
    rpc: Rpc,
    root: Fh,
    client: u64,
    /// 0, 1 or 2; from 1 on every request belongs to a session.
    minor: u32,
    /// The session and the sequence number of its one slot.
    session: Option<([u8; 16], u32)>,
    renewed: Instant,
    /// Who this client is to the server: the same for as long as the mount lasts, which is how a
    /// restarted server knows whose locks may be taken back.
    verifier: u64,
    name: String,
    /// Open state for locking, by file and lock owner.
    held: HashMap<(Fh, u64), Held>,
    /// Makes each open owner of a creation its own.
    creations: u64,
    /// Times the state was taken back from a server that had forgotten it.
    recoveries: u64,
    recovering: bool,
}

/// A compound request under construction.
struct Compound {
    ops: Out,
    count: u32,
    /// It names state the server holds (an open or a lock), with its sequence numbers.
    stateful: bool,
}

impl Compound {
    fn new() -> Compound {
        Compound {
            ops: Out::default(),
            count: 0,
            stateful: false,
        }
    }

    fn op(&mut self, number: u32) -> &mut Out {
        self.count += 1;
        self.stateful |= matches!(number, OPEN | OPEN_CONFIRM | CLOSE | LOCK | LOCKU);
        self.ops.u32(number)
    }

    /// Starts at the file `fh`.
    fn at(fh: &[u8]) -> Compound {
        let mut c = Compound::new();
        c.op(PUTFH).bytes(fh);
        c
    }
}

fn bitmap(m: &mut Out, numbers: &[u32]) {
    let words = numbers.iter().max().map_or(0, |&n| n as usize / 32 + 1);
    let mut map = vec![0u32; words];
    for &n in numbers {
        map[n as usize / 32] |= 1 << (n % 32);
    }
    m.u32(words as u32);
    for w in map {
        m.u32(w);
    }
}

fn read_bitmap(r: &mut In) -> Result<Vec<u32>, i64> {
    let mut numbers = Vec::new();
    for word in 0..r.u32()? {
        // What lies past the words that name something we know is read and dropped.
        let bits = r.u32()?;
        if word < 8 {
            numbers.extend(
                (0..32)
                    .filter(|b| bits & 1 << b != 0)
                    .map(|b| word * 32 + b),
            );
        }
    }
    Ok(numbers)
}

fn time(r: &mut In) -> Result<Time, i64> {
    Ok(Time {
        sec: r.u64()?,
        nsec: r.u32()?,
    })
}

/// A numeric owner, or root by the name an id mapper on the server gives it (`root@domain`).
/// Other names have no number here, as on a host that does not know them: nobody.
fn owner(r: &mut In) -> Result<u32, i64> {
    Ok(std::str::from_utf8(r.bytes()?)
        .ok()
        .and_then(|s| match s.split('@').next()? {
            "root" => Some(0),
            name => name.parse().ok(),
        })
        .unwrap_or(65534))
}

/// `fattr4`: the attributes present, in the order of their numbers.
fn attributes(r: &mut In) -> Result<(Stat, Usage), i64> {
    let present = read_bitmap(r)?;
    let mut v = In(r.bytes()?);
    let (mut s, mut u) = (Stat::default(), Usage::default());
    for n in present {
        match n {
            1 => s.kind = Kind::from_wire(v.u32()?),
            3 => s.change = v.u64()?,
            4 => s.size = v.u64()?,
            8 => {
                v.fixed(16)?;
            }
            20 => s.fileid = v.u64()?,
            22 => u.ffree = v.u64()?,
            23 => u.files = v.u64()?,
            33 => s.mode = v.u32()?,
            35 => s.nlink = v.u32()?,
            36 => s.uid = owner(&mut v)?,
            37 => s.gid = owner(&mut v)?,
            42 => u.avail = v.u64()?,
            43 => u.free = v.u64()?,
            44 => u.total = v.u64()?,
            45 => s.used = v.u64()?,
            47 => s.atime = time(&mut v)?,
            52 => s.ctime = time(&mut v)?,
            53 => s.mtime = time(&mut v)?,
            // Not asked for: its length is unknown.
            _ => return Err(-EIO),
        }
    }
    Ok((s, u))
}

/// The settable attributes, as `fattr4`.
fn settable(m: &mut Out, set: &Set) {
    let mut numbers = Vec::new();
    let mut values = Out::default();
    if let Some(v) = set.size {
        numbers.push(4);
        values.u64(v);
    }
    if let Some(v) = set.mode {
        numbers.push(33);
        values.u32(v);
    }
    for (n, v) in [(36, set.uid), (37, set.gid)] {
        if let Some(v) = v {
            numbers.push(n);
            values.bytes(v.to_string().as_bytes());
        }
    }
    for (n, t) in [(48, set.atime), (54, set.mtime)] {
        if let Some(t) = t {
            numbers.push(n);
            // SET_TO_CLIENT_TIME.
            values.u32(1).u64(t.sec).u32(t.nsec);
        }
    }
    bitmap(m, &numbers);
    m.bytes(&values.0);
}

fn state(r: &mut In) -> Result<StateId, i64> {
    let mut s = [0; 16];
    s.copy_from_slice(r.fixed(16)?);
    Ok(s)
}

/// The results of a compound, one operation at a time.
struct Results<'a> {
    r: In<'a>,
}

impl<'a> Results<'a> {
    /// The status of the next operation, which must be `op`; its results follow.
    fn next(&mut self, op: u32) -> Result<u32, i64> {
        if self.r.u32()? != op {
            return Err(-EIO);
        }
        self.r.u32()
    }

    fn ok(&mut self, op: u32) -> Result<&mut In<'a>, i64> {
        match self.next(op)? {
            0 => Ok(&mut self.r),
            e => Err(errno(e)),
        }
    }
}

impl V4 {
    pub fn mount(
        host: IpAddr,
        path: &str,
        port: Option<u16>,
        hard: bool,
        minor: Option<u32>,
        security: Option<Box<Security>>,
    ) -> Result<V4, i64> {
        let verifier = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64);
        let mut v = V4 {
            verifier,
            name: format!("elfo-{}-{verifier}", std::process::id()),
            rpc: Rpc::new(SocketAddr::new(host, port.unwrap_or(2049)), false),
            root: Vec::new(),
            client: 0,
            minor: 0,
            session: None,
            renewed: Instant::now(),
            held: HashMap::new(),
            creations: 0,
            recoveries: 0,
            recovering: false,
        };
        v.rpc.security = security;
        let cred = Cred::default();
        // Without one asked for, the newest the server speaks, as Linux negotiates.
        let minors = minor.map_or_else(|| vec![2, 1, 0], |m| vec![m]);
        let mut failed = -EIO;
        for m in minors {
            v.minor = m;
            match v.identify().and_then(|()| v.complete()) {
                Ok(()) => {
                    failed = 0;
                    break;
                }
                Err(e) => failed = e,
            }
        }
        if failed != 0 {
            return Err(failed);
        }
        let mut c = Compound::new();
        c.op(PUTROOTFH);
        for part in path.split('/').filter(|p| !p.is_empty()) {
            c.op(LOOKUP).bytes(part.as_bytes());
        }
        c.op(GETFH);
        let reply = v.send(cred, c)?;
        let mut results = Results { r: In(&reply) };
        results.ok(PUTROOTFH)?;
        for _ in path.split('/').filter(|p| !p.is_empty()) {
            results.ok(LOOKUP)?;
        }
        v.root = results.ok(GETFH)?.bytes()?.to_vec();
        v.rpc.persist = hard;
        Ok(v)
    }

    /// Sends a compound and returns the results of its operations.
    fn send(&mut self, cred: Cred, c: Compound) -> Result<Vec<u8>, i64> {
        let (mut recovered, mut waited) = (false, 0);
        loop {
            let mut m = Out::default();
            // The tag, the minor version and the operations.
            m.bytes(b"").u32(self.minor);
            match self.session {
                Some((id, seq)) => {
                    m.u32(c.count + 1).u32(SEQUENCE);
                    // The one slot, which is also the highest; no reply cache.
                    m.fixed(&id).u32(seq).u32(0).u32(0).flag(false);
                }
                None => {
                    m.u32(c.count);
                }
            }
            m.0.extend_from_slice(&c.ops.0);
            let reply = self.rpc.call(NFS, 4, 1, cred, &m.0)?;
            let mut r = In(&reply);
            let status = r.u32()?;
            let _tag = r.bytes()?;
            let forgotten = matches!(
                status,
                ERR_STALE_CLIENTID
                    | ERR_STALE_STATEID
                    | ERR_EXPIRED
                    | ERR_BADSESSION
                    | ERR_DEADSESSION
            );
            if forgotten && !recovered && !self.recovering {
                self.recover()?;
                recovered = true;
                // What names state of before has to be built again.
                if c.stateful {
                    return Err(-EAGAIN);
                }
                continue;
            }
            if r.u32()? == 0 && status != 0 {
                return Err(errno(status));
            }
            // A server that restarted waits for locks to be taken back; so does the guest.
            let delayed = status == ERR_DELAY && waited < DELAY_TRIES;
            let again = delayed || status == ERR_GRACE && !c.stateful && waited < GRACE_WAIT;
            waited += u32::from(again);
            let pause = Duration::from_millis(if delayed { 100 } else { 1000 });
            if self.session.is_none() {
                if again {
                    std::thread::sleep(pause);
                    continue;
                }
                return Ok(r.0.to_vec());
            }
            let mut results = Results { r };
            match results.next(SEQUENCE)? {
                0 => {
                    // The session, then its sequence, slot and limits.
                    results.r.fixed(16 + 5 * 4)?;
                    if let Some((_, seq)) = &mut self.session {
                        *seq += 1;
                    }
                    if again {
                        std::thread::sleep(pause);
                        continue;
                    }
                    return Ok(results.r.0.to_vec());
                }
                e => return Err(errno(e)),
            }
        }
    }

    /// Sends a compound that starts with `PUTFH` and has one more operation; returns what
    /// follows the status of that one.
    fn one(&mut self, cred: Cred, c: Compound, op: u32) -> Result<Vec<u8>, i64> {
        let reply = self.send(cred, c)?;
        let mut results = Results { r: In(&reply) };
        results.ok(PUTFH)?;
        Ok(results.ok(op)?.0.to_vec())
    }

    /// Registers this client, which creations and locks need.
    fn identify(&mut self) -> Result<(), i64> {
        self.session = None;
        let (verifier, id) = (self.verifier, self.name.clone());
        if self.minor > 0 {
            return self.start_session(verifier, id.as_bytes());
        }
        let mut c = Compound::new();
        let m = c.op(SETCLIENTID);
        m.u64(verifier).bytes(id.as_bytes());
        // A callback that is never used: program, netid, address, identifier.
        m.u32(0x4000_0000)
            .bytes(b"tcp")
            .bytes(b"0.0.0.0.0.0")
            .u32(1);
        let reply = self.send(Cred::default(), c)?;
        let mut results = Results { r: In(&reply) };
        let r = results.ok(SETCLIENTID)?;
        let client = r.u64()?;
        let confirm = r.fixed(8)?.to_vec();
        let mut c = Compound::new();
        c.op(SETCLIENTID_CONFIRM).u64(client).fixed(&confirm);
        let reply = self.send(Cred::default(), c)?;
        Results { r: In(&reply) }.ok(SETCLIENTID_CONFIRM)?;
        self.client = client;
        Ok(())
    }

    /// The client and session of versions 4.1 and 4.2.
    fn start_session(&mut self, verifier: u64, id: &[u8]) -> Result<(), i64> {
        let cred = Cred::default();
        let mut c = Compound::new();
        let m = c.op(EXCHANGE_ID);
        // No flags, no state protection, nothing about the implementation.
        m.u64(verifier).bytes(id).u32(0).u32(0).u32(0);
        let reply = self.send(cred, c)?;
        let mut results = Results { r: In(&reply) };
        let r = results.ok(EXCHANGE_ID)?;
        let client = r.u64()?;
        let sequence = r.u32()?;
        let mut c = Compound::new();
        let m = c.op(CREATE_SESSION);
        m.u64(client).u32(sequence).u32(0);
        // Both channels: header padding, request, response, cached, operations, slots, no RDMA.
        for _ in 0..2 {
            for v in [0, 1 << 20, 1 << 20, 4096, 64, 1, 0] {
                m.u32(v);
            }
        }
        // The callback program, never used, without authentication.
        m.u32(0x4000_0000).u32(1).u32(0);
        let reply = self.send(cred, c)?;
        let mut results = Results { r: In(&reply) };
        let mut session = [0; 16];
        session.copy_from_slice(results.ok(CREATE_SESSION)?.fixed(16)?);
        self.client = client;
        self.session = Some((session, 1));
        Ok(())
    }

    /// Says that there is nothing left to take back: until then a server with sessions refuses
    /// new opens.
    fn complete(&mut self) -> Result<(), i64> {
        if self.minor == 0 {
            return Ok(());
        }
        let cred = Cred::default();
        let mut c = Compound::new();
        c.op(RECLAIM_COMPLETE).flag(false);
        let reply = self.send(cred, c)?;
        match (Results { r: In(&reply) }).next(RECLAIM_COMPLETE)? {
            // A server that still knew the client had been told already.
            0 | ERR_COMPLETE_ALREADY => Ok(()),
            e => Err(errno(e)),
        }
    }

    /// Opens `name` in `dir` (creating it with `mode`, if given) for `owner`, and confirms.
    /// Returns the file's handle and the open state with the owner's next sequence number.
    fn open(
        &mut self,
        cred: Cred,
        dir: &[u8],
        name: &[u8],
        mode: Option<u32>,
        owner: &[u8],
    ) -> Result<(Fh, StateId, u32), i64> {
        let mut waited = 0;
        loop {
            let mut c = Compound::at(dir);
            let m = c.op(OPEN);
            // Sequence 0, access both, no deny; the owner.
            m.u32(0).u32(3).u32(0).u64(self.client).bytes(owner);
            match mode {
                Some(mode) => {
                    // Create, guarded.
                    m.u32(1).u32(1);
                    settable(
                        m,
                        &Set {
                            mode: Some(mode),
                            gid: Some(cred.gid),
                            ..Set::default()
                        },
                    );
                }
                None => {
                    m.u32(0);
                }
            }
            // By name.
            m.u32(0).bytes(name);
            match self.opened(cred, c) {
                // Refused while the server restarts, or the client had to register again.
                Err(e) if e == -EAGAIN && waited < GRACE_WAIT => {
                    waited += 1;
                    std::thread::sleep(Duration::from_secs(1));
                }
                done => return done,
            }
        }
    }

    /// Sends an `OPEN` and confirms it.
    fn opened(&mut self, cred: Cred, mut c: Compound) -> Result<(Fh, StateId, u32), i64> {
        c.op(GETFH);
        let reply = self.send(cred, c)?;
        let mut results = Results { r: In(&reply) };
        results.ok(PUTFH)?;
        let r = results.ok(OPEN)?;
        let mut id = state(r)?;
        // change_info4.
        r.fixed(20)?;
        let flags = r.u32()?;
        read_bitmap(r)?;
        // No delegation is taken up: the type and nothing else for none.
        if r.u32()? != 0 {
            return Err(-EIO);
        }
        let fh = results.ok(GETFH)?.bytes()?.to_vec();
        let mut seq = 1;
        if flags & 2 != 0 {
            let mut c = Compound::at(&fh);
            c.op(OPEN_CONFIRM).fixed(&id).u32(seq);
            let reply = self.one(cred, c, OPEN_CONFIRM)?;
            id = state(&mut In(&reply))?;
            seq += 1;
        }
        Ok((fh, id, seq))
    }

    fn close(&mut self, cred: Cred, fh: &[u8], id: &StateId, seq: u32) -> Result<(), i64> {
        let mut c = Compound::at(fh);
        c.op(CLOSE).u32(seq).fixed(id);
        self.one(cred, c, CLOSE).map(|_| ())
    }

    /// Asks for one range for `owner`; `reclaim`: held before the server restarted.
    fn lock_range(
        &mut self,
        held: &mut Held,
        fh: &[u8],
        owner: u64,
        (start, end, write): (u64, u64, bool),
        reclaim: bool,
    ) -> Result<bool, i64> {
        let len = if end == u64::MAX { end } else { end - start };
        let mut c = Compound::at(fh);
        let client = self.client;
        let m = c.op(LOCK);
        // READ_LT or WRITE_LT.
        m.u32(if write { 2 } else { 1 })
            .flag(reclaim)
            .u64(start)
            .u64(len);
        match held.lock {
            None => {
                // A new lock owner, from the open state.
                m.flag(true).u32(held.open_seq).fixed(&held.open);
                m.u32(held.lock_seq).u64(client);
                m.bytes(&owner.to_be_bytes());
            }
            Some(id) => {
                m.flag(false).fixed(&id).u32(held.lock_seq);
            }
        }
        let reply = self.send(held.cred, c)?;
        let mut results = Results { r: In(&reply) };
        results.ok(PUTFH)?;
        let status = results.next(LOCK)?;
        if held.lock.is_none() {
            held.open_seq += 1;
        }
        held.lock_seq += 1;
        match status {
            0 => {
                held.lock = Some(state(&mut results.r)?);
                give_back(&mut held.ranges, start, len);
                held.ranges.push((start, end, write));
                Ok(true)
            }
            ERR_DENIED => Ok(false),
            e => Err(errno(e)),
        }
    }

    /// Registers again with a server that forgot this client and takes the locks back.
    fn recover(&mut self) -> Result<(), i64> {
        self.recovering = true;
        let done = self.take_back();
        self.recovering = false;
        done
    }

    fn take_back(&mut self) -> Result<(), i64> {
        self.identify()?;
        self.recoveries += 1;
        for ((fh, owner), old) in std::mem::take(&mut self.held) {
            let mut c = Compound::at(&fh);
            let m = c.op(OPEN);
            m.u32(0).u32(3).u32(0).u64(self.client);
            // No creation; the file open before the restart, without a delegation.
            m.bytes(&owner.to_be_bytes()).u32(0).u32(1).u32(0);
            // Too late for it (the grace period is over): the locks are lost, as on Linux.
            let Ok((_, open, open_seq)) = self.opened(old.cred, c) else {
                continue;
            };
            let mut held = Held {
                open,
                lock: None,
                open_seq,
                lock_seq: 0,
                ranges: Vec::new(),
                cred: old.cred,
            };
            for range in old.ranges {
                let _ = self.lock_range(&mut held, &fh, owner, range, true);
            }
            self.held.insert((fh, owner), held);
        }
        self.complete()
    }

    /// The directory and name of an open file, for a lock: version 4 opens by name.
    fn open_for_lock(&mut self, cred: Cred, l: &Lock) -> Result<Held, i64> {
        // Each open is an owner of its own: its sequence starts at 0 whatever came before (the
        // lock owner is per process, and one process opens many files, and the same one again).
        self.creations += 1;
        let mut owner = l.owner.to_be_bytes().to_vec();
        owner.extend_from_slice(format!("-open-{}", self.creations).as_bytes());
        let (_, open, seq) = self.open(cred, &l.parent, &l.name, None, &owner)?;
        Ok(Held {
            open,
            lock: None,
            open_seq: seq,
            lock_seq: 0,
            ranges: Vec::new(),
            cred,
        })
    }
}

impl Protocol for V4 {
    fn root(&self) -> Fh {
        self.root.clone()
    }

    fn getattr(&mut self, cred: Cred, fh: &[u8]) -> Result<Stat, i64> {
        let mut c = Compound::at(fh);
        bitmap(c.op(GETATTR), &WANTED);
        let reply = self.one(cred, c, GETATTR)?;
        Ok(attributes(&mut In(&reply))?.0)
    }

    fn setattr(&mut self, cred: Cred, fh: &[u8], set: &Set) -> Result<(), i64> {
        let mut c = Compound::at(fh);
        let m = c.op(SETATTR);
        // The anonymous state.
        m.fixed(&[0; 16]);
        settable(m, set);
        self.one(cred, c, SETATTR).map(|_| ())
    }

    fn lookup(&mut self, cred: Cred, dir: &[u8], name: &[u8]) -> Result<(Fh, Stat), i64> {
        let mut c = Compound::at(dir);
        c.op(LOOKUP).bytes(name);
        c.op(GETFH);
        bitmap(c.op(GETATTR), &WANTED);
        let reply = self.send(cred, c)?;
        let mut results = Results { r: In(&reply) };
        results.ok(PUTFH)?;
        results.ok(LOOKUP)?;
        let fh = results.ok(GETFH)?.bytes()?.to_vec();
        let stat = attributes(results.ok(GETATTR)?)?.0;
        Ok((fh, stat))
    }

    fn readlink(&mut self, cred: Cred, fh: &[u8]) -> Result<Vec<u8>, i64> {
        let mut c = Compound::at(fh);
        c.op(READLINK);
        let reply = self.one(cred, c, READLINK)?;
        Ok(In(&reply).bytes()?.to_vec())
    }

    fn read(&mut self, cred: Cred, fh: &[u8], off: u64, len: u32) -> Result<(Vec<u8>, bool), i64> {
        let mut c = Compound::at(fh);
        c.op(READ).fixed(&[0; 16]).u64(off).u32(len.min(CHUNK));
        let reply = self.one(cred, c, READ)?;
        let mut r = In(&reply);
        let eof = r.flag()?;
        Ok((r.bytes()?.to_vec(), eof))
    }

    fn write(&mut self, cred: Cred, fh: &[u8], off: u64, data: &[u8]) -> Result<usize, i64> {
        let part = &data[..data.len().min(CHUNK as usize)];
        let mut c = Compound::at(fh);
        // FILE_SYNC4.
        c.op(WRITE).fixed(&[0; 16]).u64(off).u32(2).bytes(part);
        let reply = self.one(cred, c, WRITE)?;
        match In(&reply).u32()? as usize {
            0 if !part.is_empty() => Err(-EIO),
            n => Ok(n),
        }
    }

    fn create(&mut self, cred: Cred, dir: &[u8], name: &[u8], new: &New) -> Result<(), i64> {
        // A regular file is made by opening it.
        if let New::File(mode) = new {
            self.creations += 1;
            let owner = format!("create-{}", self.creations);
            let (fh, id, seq) = self.open(cred, dir, name, Some(*mode), owner.as_bytes())?;
            return self.close(cred, &fh, &id, seq);
        }
        let mut c = Compound::at(dir);
        let m = c.op(CREATE);
        let mode = match new {
            New::Link(target) => {
                m.u32(5).bytes(target);
                None
            }
            New::Special(kind, mode) => {
                // NF4SOCK or NF4FIFO.
                m.u32(if *kind == Kind::Fifo { 7 } else { 6 });
                Some(*mode)
            }
            New::Dir(mode) | New::File(mode) => {
                m.u32(2);
                Some(*mode)
            }
        };
        m.bytes(name);
        settable(
            m,
            &Set {
                mode,
                gid: Some(cred.gid),
                ..Set::default()
            },
        );
        self.one(cred, c, CREATE).map(|_| ())
    }

    fn remove(&mut self, cred: Cred, dir: &[u8], name: &[u8], _is_dir: bool) -> Result<(), i64> {
        let mut c = Compound::at(dir);
        c.op(REMOVE).bytes(name);
        self.one(cred, c, REMOVE).map(|_| ())
    }

    fn rename(
        &mut self,
        cred: Cred,
        from: &[u8],
        name: &[u8],
        to: &[u8],
        new_name: &[u8],
    ) -> Result<(), i64> {
        let mut c = Compound::at(from);
        c.op(SAVEFH);
        c.op(PUTFH).bytes(to);
        c.op(RENAME).bytes(name).bytes(new_name);
        let reply = self.send(cred, c)?;
        let mut results = Results { r: In(&reply) };
        results.ok(PUTFH)?;
        results.ok(SAVEFH)?;
        results.ok(PUTFH)?;
        results.ok(RENAME).map(|_| ())
    }

    fn link(&mut self, cred: Cred, fh: &[u8], dir: &[u8], name: &[u8]) -> Result<(), i64> {
        let mut c = Compound::at(fh);
        c.op(SAVEFH);
        c.op(PUTFH).bytes(dir);
        c.op(LINK).bytes(name);
        let reply = self.send(cred, c)?;
        let mut results = Results { r: In(&reply) };
        results.ok(PUTFH)?;
        results.ok(SAVEFH)?;
        results.ok(PUTFH)?;
        results.ok(LINK).map(|_| ())
    }

    fn readdir(&mut self, cred: Cred, dir: &[u8]) -> Result<Vec<Entry>, i64> {
        let mut names = Vec::new();
        let (mut cookie, mut verifier) = (0u64, [0u8; 8]);
        loop {
            let mut c = Compound::at(dir);
            let m = c.op(READDIR);
            m.u64(cookie).fixed(&verifier).u32(32 << 10).u32(128 << 10);
            bitmap(m, &WANTED);
            let reply = self.one(cred, c, READDIR)?;
            let mut r = In(&reply);
            verifier.copy_from_slice(r.fixed(8)?);
            let mut some = false;
            while r.flag()? {
                cookie = r.u64()?;
                let name = r.bytes()?.to_vec();
                attributes(&mut r)?;
                names.push(name);
                some = true;
            }
            if r.flag()? || !some {
                break;
            }
        }
        let mut found = Vec::new();
        for name in names {
            // The handle is not among the attributes asked: one lookup each.
            match self.lookup(cred, dir, &name) {
                Ok((fh, stat)) => found.push(Entry { name, fh, stat }),
                Err(e) if e == -ENOENT => {}
                Err(e) => return Err(e),
            }
        }
        Ok(found)
    }

    fn statfs(&mut self, cred: Cred, fh: &[u8]) -> Result<Usage, i64> {
        let mut c = Compound::at(fh);
        bitmap(c.op(GETATTR), &FILESYSTEM);
        let reply = self.one(cred, c, GETATTR)?;
        Ok(attributes(&mut In(&reply))?.1)
    }

    fn lock(&mut self, cred: Cred, fh: &[u8], l: &Lock) -> Result<bool, i64> {
        let key = (fh.to_vec(), l.owner);
        let range = (l.start, l.start.saturating_add(l.len), l.write);
        let mut waited = 0;
        loop {
            // A copy: the one in the table is what a recovery takes back.
            let mut held = match self.held.get(&key) {
                Some(h) => h.clone(),
                None => match self.open_for_lock(cred, l) {
                    Ok(h) => h,
                    Err(e) if e == -EAGAIN => return Ok(false),
                    Err(e) => return Err(e),
                },
            };
            let recoveries = self.recoveries;
            let result = self.lock_range(&mut held, fh, l.owner, range, false);
            // A recovery while asking made this state old: again with the new one.
            if self.recoveries == recoveries {
                self.held.insert(key.clone(), held);
            }
            match result {
                Err(e) if e == -EAGAIN && waited < GRACE_WAIT => {
                    waited += 1;
                    std::thread::sleep(Duration::from_secs(1));
                }
                done => return done,
            }
        }
    }

    fn holders(&self) -> Vec<(Fh, u64, Cred)> {
        self.held
            .iter()
            .map(|((fh, owner), held)| (fh.clone(), *owner, held.cred))
            .collect()
    }

    fn unlock(&mut self, cred: Cred, fh: &[u8], l: &Lock) -> Result<(), i64> {
        let key = (fh.to_vec(), l.owner);
        let mut again = false;
        loop {
            let Some(mut held) = self.held.get(&key).cloned() else {
                return Ok(());
            };
            if let Some(id) = held.lock {
                let mut c = Compound::at(fh);
                c.op(LOCKU)
                    .u32(2)
                    .u32(held.lock_seq)
                    .fixed(&id)
                    .u64(l.start)
                    .u64(l.len);
                let reply = match self.one(cred, c, LOCKU) {
                    Err(e) if e == -EAGAIN && !again => {
                        again = true;
                        continue;
                    }
                    r => r?,
                };
                held.lock = Some(state(&mut In(&reply))?);
                held.lock_seq += 1;
            }
            give_back(&mut held.ranges, l.start, l.len);
            // The whole range given back ends the open; a part keeps it.
            if l.start == 0 && l.len == u64::MAX {
                self.held.remove(&key);
                return self.close(cred, fh, &held.open, held.open_seq);
            }
            self.held.insert(key, held);
            return Ok(());
        }
    }

    fn reset(&mut self) {
        self.rpc.abandon();
    }

    fn minor(&self) -> u32 {
        self.minor
    }

    fn renew(&mut self) {
        // The lease is 90 seconds by default, and runs for as long as the volume is mounted.
        if self.renewed.elapsed().as_secs() >= 5 {
            let mut c = Compound::new();
            // In a session the sequence operation alone keeps the lease.
            if self.minor == 0 {
                c.op(RENEW).u64(self.client);
            }
            let _ = self.send(Cred::default(), c);
            self.renewed = Instant::now();
        }
    }
}
