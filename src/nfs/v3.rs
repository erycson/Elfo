//! NFS version 3 (RFC 1813), with the portmapper, the mount protocol and the lock manager.

use super::krb5::rpcsec::Security;
use super::xdr::{Cred, In, Out, Rpc};
use super::{
    Entry, Fh, Kind, Lock, New, Protocol, Ranges, Set, Stat, Time, Usage, errno, give_back,
};
use crate::sys::errno::{EIO, ENOENT, ENOLCK};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::time::Instant;

const NFS: u32 = 100_003;
const MOUNT: u32 = 100_005;
const NLM: u32 = 100_021;
const PORTMAP: u32 = 100_000;
const NLM_GRANTED: u32 = 0;
const NLM_DENIED: u32 = 1;
const NLM_NOLOCKS: u32 = 2;
const NLM_BLOCKED: u32 = 3;
/// The server's answer while it only takes locks back.
const NLM_GRACE: u32 = 4;
/// Bytes of one read or write.
const CHUNK: u32 = 1 << 17;

pub struct V3 {
    host: IpAddr,
    udp: bool,
    hard: bool,
    nfs: Rpc,
    nlm: Option<Rpc>,
    root: Fh,
    /// The locks granted, to take back from a server that restarted.
    held: HashMap<(Fh, u64), (Cred, Ranges)>,
    /// The server's mark of its current run (the write verifier), while locks are held.
    booted: Option<[u8; 8]>,
    checked: Instant,
}

fn port_of(host: IpAddr, udp: bool, program: u32, version: u32) -> Result<u16, i64> {
    let mut rpc = Rpc::new(SocketAddr::new(host, 111), udp);
    let mut args = Out::default();
    args.u32(program).u32(version);
    let port = if host.is_ipv4() {
        // PMAPPROC_GETPORT, which only knows IPv4.
        args.u32(if udp { 17 } else { 6 }).u32(0);
        let reply = rpc.call(PORTMAP, 2, 3, Cred::default(), &args.0)?;
        In(&reply).u32()?
    } else {
        // RPCBPROC_GETADDR: a universal address, which ends in the two bytes of the port.
        args.bytes(if udp { b"udp6" } else { b"tcp6" })
            .bytes(b"")
            .bytes(b"");
        let reply = rpc.call(PORTMAP, 4, 3, Cred::default(), &args.0)?;
        universal_port(In(&reply).bytes()?).unwrap_or(0)
    };
    match port {
        0 => Err(-EIO),
        p => Ok(p as u16),
    }
}

fn universal_port(address: &[u8]) -> Option<u32> {
    let mut parts = std::str::from_utf8(address).ok()?.rsplit('.');
    let low: u32 = parts.next()?.parse().ok()?;
    let high: u32 = parts.next()?.parse().ok()?;
    Some(high << 8 | low)
}

/// The attributes of an object (`fattr3`).
fn attributes(r: &mut In) -> Result<Stat, i64> {
    let kind = Kind::from_wire(r.u32()?);
    let (mode, nlink, uid, gid) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
    let (size, used) = (r.u64()?, r.u64()?);
    let _rdev = r.u64()?;
    let _fsid = r.u64()?;
    let fileid = r.u64()?;
    let mut time = || -> Result<Time, i64> {
        Ok(Time {
            sec: u64::from(r.u32()?),
            nsec: r.u32()?,
        })
    };
    let (atime, mtime, ctime) = (time()?, time()?, time()?);
    Ok(Stat {
        kind,
        mode,
        nlink,
        uid,
        gid,
        size,
        used,
        fileid,
        atime,
        mtime,
        ctime,
        // What changes when the content does.
        change: mtime.sec << 30 ^ u64::from(mtime.nsec) ^ size << 1,
    })
}

/// `post_op_attr`.
fn maybe_attributes(r: &mut In) -> Result<Option<Stat>, i64> {
    Ok(match r.flag()? {
        true => Some(attributes(r)?),
        false => None,
    })
}

/// `wcc_data`, which nothing here needs.
fn skip_wcc(r: &mut In) -> Result<(), i64> {
    if r.flag()? {
        r.fixed(24)?;
    }
    maybe_attributes(r)?;
    Ok(())
}

/// `sattr3`.
fn settable(m: &mut Out, s: &Set) {
    for v in [s.mode, s.uid, s.gid] {
        match v {
            Some(v) => m.u32(1).u32(v),
            None => m.u32(0),
        };
    }
    match s.size {
        Some(v) => m.u32(1).u64(v),
        None => m.u32(0),
    };
    for t in [s.atime, s.mtime] {
        match t {
            // SET_TO_CLIENT_TIME.
            Some(t) => m.u32(2).u32(t.sec as u32).u32(t.nsec),
            None => m.u32(0),
        };
    }
}

fn status(r: &mut In) -> Result<(), i64> {
    match r.u32()? {
        0 => Ok(()),
        e => Err(errno(e)),
    }
}

impl V3 {
    /// Asks the mount daemon for the handle of `path`.
    pub fn mount(
        host: IpAddr,
        path: &str,
        port: Option<u16>,
        mount_port: Option<u16>,
        hard: bool,
        udp: bool,
        security: Option<Box<Security>>,
    ) -> Result<V3, i64> {
        let port = match port {
            Some(p) => p,
            None => port_of(host, udp, NFS, 3).unwrap_or(2049),
        };
        let mount_port = match mount_port {
            Some(p) => p,
            None => port_of(host, udp, MOUNT, 3)?,
        };
        let mut args = Out::default();
        args.bytes(path.as_bytes());
        let reply = Rpc::new(SocketAddr::new(host, mount_port), udp).call(
            MOUNT,
            3,
            1,
            Cred::default(),
            &args.0,
        )?;
        let mut r = In(&reply);
        status(&mut r)?;
        let mut nfs = Rpc::new(SocketAddr::new(host, port), udp);
        nfs.persist = hard;
        nfs.security = security;
        Ok(V3 {
            host,
            udp,
            hard,
            nfs,
            nlm: None,
            root: r.bytes()?.to_vec(),
            held: HashMap::new(),
            booted: None,
            checked: Instant::now(),
        })
    }

    /// Bytes of one read or write: a datagram holds less.
    fn chunk(&self) -> u32 {
        if self.udp { 32 << 10 } else { CHUNK }
    }

    /// The server's write verifier, which changes when it restarts.
    fn verifier(&mut self, cred: Cred, fh: &[u8]) -> Result<[u8; 8], i64> {
        let mut m = Out::default();
        // COMMIT of the whole file.
        m.bytes(fh).u64(0).u32(0);
        let reply = self.call(21, cred, &m)?;
        let mut r = In(&reply);
        skip_wcc(&mut r)?;
        let mut v = [0; 8];
        v.copy_from_slice(r.fixed(8)?);
        Ok(v)
    }

    /// Calls a procedure and checks its status, leaving the rest of the results.
    fn call(&mut self, procedure: u32, cred: Cred, args: &Out) -> Result<Vec<u8>, i64> {
        let reply = self.nfs.call(NFS, 3, procedure, cred, &args.0)?;
        status(&mut In(&reply))?;
        Ok(reply[4..].to_vec())
    }

    fn named(dir: &[u8], name: &[u8]) -> Out {
        let mut m = Out::default();
        m.bytes(dir).bytes(name);
        m
    }

    fn lock_call(
        &mut self,
        procedure: u32,
        cred: Cred,
        fh: &[u8],
        l: &Lock,
        reclaim: bool,
    ) -> Result<u32, i64> {
        if self.nlm.is_none() {
            let port = port_of(self.host, self.udp, NLM, 4)?;
            let mut nlm = Rpc::new(SocketAddr::new(self.host, port), self.udp);
            nlm.persist = self.hard;
            self.nlm = Some(nlm);
        }
        let mut m = Out::default();
        // The cookie.
        m.bytes(&l.owner.to_be_bytes());
        if procedure == 2 {
            // Not blocking; exclusive or shared.
            m.flag(false).flag(l.write);
        }
        // Each client host is a name of its own, or two would share their owners.
        let caller = format!("elfo-{}", std::process::id());
        m.bytes(caller.as_bytes())
            .bytes(fh)
            .bytes(&l.owner.to_be_bytes());
        // A length of 0 is "to the end of the file" here.
        let len = if l.len == u64::MAX { 0 } else { l.len };
        m.u32(l.owner as u32).u64(l.start).u64(len);
        if procedure == 2 {
            // Whether it was held before the server restarted; the state of this client.
            m.flag(reclaim).u32(1);
        }
        let nlm = self.nlm.as_mut().expect("opened above");
        let reply = nlm.call(NLM, 4, procedure, cred, &m.0)?;
        let mut r = In(&reply);
        r.bytes()?;
        r.u32()
    }
}

impl Protocol for V3 {
    fn root(&self) -> Fh {
        self.root.clone()
    }

    fn getattr(&mut self, cred: Cred, fh: &[u8]) -> Result<Stat, i64> {
        let mut m = Out::default();
        m.bytes(fh);
        let reply = self.call(1, cred, &m)?;
        attributes(&mut In(&reply))
    }

    fn setattr(&mut self, cred: Cred, fh: &[u8], set: &Set) -> Result<(), i64> {
        let mut m = Out::default();
        m.bytes(fh);
        settable(&mut m, set);
        // No guard.
        m.u32(0);
        self.call(2, cred, &m).map(|_| ())
    }

    fn lookup(&mut self, cred: Cred, dir: &[u8], name: &[u8]) -> Result<(Fh, Stat), i64> {
        let reply = self.call(3, cred, &Self::named(dir, name))?;
        let mut r = In(&reply);
        let fh = r.bytes()?.to_vec();
        match maybe_attributes(&mut r)? {
            Some(s) => Ok((fh, s)),
            None => {
                let s = self.getattr(cred, &fh)?;
                Ok((fh, s))
            }
        }
    }

    fn readlink(&mut self, cred: Cred, fh: &[u8]) -> Result<Vec<u8>, i64> {
        let mut m = Out::default();
        m.bytes(fh);
        let reply = self.call(5, cred, &m)?;
        let mut r = In(&reply);
        maybe_attributes(&mut r)?;
        Ok(r.bytes()?.to_vec())
    }

    fn read(&mut self, cred: Cred, fh: &[u8], off: u64, len: u32) -> Result<(Vec<u8>, bool), i64> {
        let mut m = Out::default();
        m.bytes(fh).u64(off).u32(len.min(self.chunk()));
        let reply = self.call(6, cred, &m)?;
        let mut r = In(&reply);
        maybe_attributes(&mut r)?;
        let _count = r.u32()?;
        let eof = r.flag()?;
        Ok((r.bytes()?.to_vec(), eof))
    }

    fn write(&mut self, cred: Cred, fh: &[u8], off: u64, data: &[u8]) -> Result<usize, i64> {
        let part = &data[..data.len().min(self.chunk() as usize)];
        let mut m = Out::default();
        // FILE_SYNC: written means on the server's disk.
        m.bytes(fh).u64(off).u32(part.len() as u32).u32(2);
        m.bytes(part);
        let reply = self.call(7, cred, &m)?;
        let mut r = In(&reply);
        skip_wcc(&mut r)?;
        match r.u32()? as usize {
            0 if !part.is_empty() => Err(-EIO),
            n => Ok(n),
        }
    }

    fn create(&mut self, cred: Cred, dir: &[u8], name: &[u8], new: &New) -> Result<(), i64> {
        let mut m = Self::named(dir, name);
        let mut set = Set {
            gid: Some(cred.gid),
            ..Set::default()
        };
        let procedure = match new {
            New::File(mode) => {
                // GUARDED: an existing name is an error.
                m.u32(1);
                set.mode = Some(*mode);
                settable(&mut m, &set);
                8
            }
            New::Dir(mode) => {
                set.mode = Some(*mode);
                settable(&mut m, &set);
                9
            }
            New::Link(target) => {
                settable(&mut m, &set);
                m.bytes(target);
                10
            }
            New::Special(kind, mode) => {
                // MKNOD: NF3SOCK or NF3FIFO.
                m.u32(if *kind == Kind::Fifo { 7 } else { 6 });
                set.mode = Some(*mode);
                settable(&mut m, &set);
                11
            }
        };
        self.call(procedure, cred, &m).map(|_| ())
    }

    fn remove(&mut self, cred: Cred, dir: &[u8], name: &[u8], is_dir: bool) -> Result<(), i64> {
        let procedure = if is_dir { 13 } else { 12 };
        self.call(procedure, cred, &Self::named(dir, name))
            .map(|_| ())
    }

    fn rename(
        &mut self,
        cred: Cred,
        from: &[u8],
        name: &[u8],
        to: &[u8],
        new_name: &[u8],
    ) -> Result<(), i64> {
        let mut m = Self::named(from, name);
        m.bytes(to).bytes(new_name);
        self.call(14, cred, &m).map(|_| ())
    }

    fn link(&mut self, cred: Cred, fh: &[u8], dir: &[u8], name: &[u8]) -> Result<(), i64> {
        let mut m = Out::default();
        m.bytes(fh).bytes(dir).bytes(name);
        self.call(15, cred, &m).map(|_| ())
    }

    fn readdir(&mut self, cred: Cred, dir: &[u8]) -> Result<Vec<Entry>, i64> {
        let mut found = Vec::new();
        let (mut cookie, mut verifier) = (0u64, [0u8; 8]);
        loop {
            let mut m = Out::default();
            m.bytes(dir).u64(cookie).fixed(&verifier);
            m.u32(32 << 10)
                .u32(if self.udp { 32 << 10 } else { 128 << 10 });
            // READDIRPLUS: the names with their attributes and handles.
            let reply = self.call(17, cred, &m)?;
            let mut r = In(&reply);
            maybe_attributes(&mut r)?;
            verifier.copy_from_slice(r.fixed(8)?);
            let mut some = false;
            while r.flag()? {
                let _fileid = r.u64()?;
                let name = r.bytes()?.to_vec();
                cookie = r.u64()?;
                let stat = maybe_attributes(&mut r)?;
                let fh = match r.flag()? {
                    true => Some(r.bytes()?.to_vec()),
                    false => None,
                };
                some = true;
                if name == b"." || name == b".." {
                    continue;
                }
                let (fh, stat) = match (fh, stat) {
                    (Some(f), Some(s)) => (f, s),
                    _ => match self.lookup(cred, dir, &name) {
                        Ok(x) => x,
                        Err(e) if e == -ENOENT => continue,
                        Err(e) => return Err(e),
                    },
                };
                found.push(Entry { name, fh, stat });
            }
            if r.flag()? || !some {
                return Ok(found);
            }
        }
    }

    fn statfs(&mut self, cred: Cred, fh: &[u8]) -> Result<Usage, i64> {
        let mut m = Out::default();
        m.bytes(fh);
        let reply = self.call(18, cred, &m)?;
        let mut r = In(&reply);
        maybe_attributes(&mut r)?;
        Ok(Usage {
            total: r.u64()?,
            free: r.u64()?,
            avail: r.u64()?,
            files: r.u64()?,
            ffree: r.u64()?,
        })
    }

    fn lock(&mut self, cred: Cred, fh: &[u8], l: &Lock) -> Result<bool, i64> {
        // A server that restarted only takes back for a while; asked again, as Linux does.
        let mut waited = 0;
        loop {
            match self.lock_call(2, cred, fh, l, false)? {
                NLM_GRANTED => break,
                NLM_GRACE if waited < 120 => {
                    waited += 1;
                    std::thread::sleep(std::time::Duration::from_secs(1));
                }
                NLM_DENIED | NLM_BLOCKED | NLM_GRACE => return Ok(false),
                NLM_NOLOCKS => return Err(-ENOLCK),
                _ => return Err(-EIO),
            }
        }
        let held = self
            .held
            .entry((fh.to_vec(), l.owner))
            .or_insert_with(|| (cred, Vec::new()));
        give_back(&mut held.1, l.start, l.len);
        held.1
            .push((l.start, l.start.saturating_add(l.len), l.write));
        if self.booted.is_none() {
            self.booted = self.verifier(cred, fh).ok();
        }
        Ok(true)
    }

    fn holders(&self) -> Vec<(Fh, u64, Cred)> {
        self.held
            .iter()
            .map(|((fh, owner), (cred, _))| (fh.clone(), *owner, *cred))
            .collect()
    }

    fn unlock(&mut self, cred: Cred, fh: &[u8], l: &Lock) -> Result<(), i64> {
        self.lock_call(4, cred, fh, l, false)?;
        let key = (fh.to_vec(), l.owner);
        if let Some(held) = self.held.get_mut(&key) {
            give_back(&mut held.1, l.start, l.len);
            if held.1.is_empty() {
                self.held.remove(&key);
            }
        }
        if self.held.is_empty() {
            self.booted = None;
        }
        Ok(())
    }

    fn renew(&mut self) {
        if self.checked.elapsed().as_secs() < 5 {
            return;
        }
        self.checked = Instant::now();
        let Some(((fh, _), (cred, _))) = self.held.iter().next() else {
            return;
        };
        let (fh, cred) = (fh.clone(), *cred);
        let Ok(now) = self.verifier(cred, &fh) else {
            return;
        };
        if self.booted.replace(now).is_none_or(|before| before == now) {
            return;
        }
        // It restarted and forgot the locks: taken back while it still allows that.
        for ((fh, owner), (cred, ranges)) in self.held.clone() {
            for (start, end, write) in ranges {
                let lock = Lock {
                    owner,
                    start,
                    len: if end == u64::MAX { end } else { end - start },
                    write,
                    parent: Vec::new(),
                    name: Vec::new(),
                };
                let _ = self.lock_call(2, cred, &fh, &lock, true);
            }
        }
    }

    fn reset(&mut self) {
        self.nfs.abandon();
        if let Some(n) = &mut self.nlm {
            n.abandon();
        }
    }
}
