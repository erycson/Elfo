//! The broker's part: the mounted servers, and the requests of the guest's processes on them.
//! The guest names a mount by its number and a file by a path under it or by a handle given
//! here; it never sees the address or the server's handles.

use super::krb5::{self, rpcsec};
use super::xdr::{Cred, In, Out};
use super::{Fh, Kind, Lock, New, Protocol, Set, Stat, Time, v3::V3, v4::V4};
use crate::sys::errno::{EACCES, EINVAL, EIO, ENOENT, EPERM, EROFS, ESTALE};
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::net::{IpAddr, ToSocketAddrs};
use std::sync::{Arc, Mutex};

pub(super) mod op {
    pub const MOUNTED: u32 = 0;
    pub const LOOKUP: u32 = 1;
    pub const LIST: u32 = 2;
    pub const GETATTR: u32 = 3;
    pub const READ: u32 = 4;
    pub const WRITE: u32 = 5;
    pub const SETATTR: u32 = 6;
    pub const CREATE: u32 = 7;
    pub const REMOVE: u32 = 8;
    pub const RENAME: u32 = 9;
    pub const LINK: u32 = 10;
    pub const STATFS: u32 = 11;
    pub const LOCK: u32 = 12;
    pub const UNLOCK: u32 = 13;
    pub const SILLY: u32 = 14;
    pub const FORGET: u32 = 15;
    /// The file may be asked about by other containers from now on.
    pub const OFFER: u32 = 16;
}

/// The `o` option of a mount, as `mount.nfs` reads it.
#[derive(Debug, PartialEq)]
pub struct Options {
    /// 3 or 4; 0 tries 4 and then 3.
    pub version: u32,
    /// The minor version of 4 asked for.
    pub minor: Option<u32>,
    pub address: String,
    pub path: String,
    pub port: Option<u16>,
    pub mount_port: Option<u16>,
    pub read_only: bool,
    /// A request is retried until the server answers (the default).
    pub hard: bool,
    pub locks: bool,
    /// NFSv3 over UDP (`proto=udp`).
    pub udp: bool,
    /// The service of `RPCSEC_GSS` (`sec=krb5`, `krb5i`, `krb5p`); 0 is `AUTH_SYS`.
    pub security: u32,
    /// The server's name as `device` has it.
    pub server: String,
}

/// Reads `type`, `device` and `o` of an NFS volume.
pub fn options(kind: &str, device: &str, o: &str) -> Result<Options, String> {
    let (host, path) = device
        .rsplit_once(':')
        .ok_or_else(|| format!("nfs: device must be [host]:/path, got \"{device}\""))?;
    let mut r = Options {
        version: if kind == "nfs4" { 4 } else { 0 },
        minor: None,
        address: host.trim_matches(['[', ']']).to_string(),
        path: path.to_string(),
        port: None,
        mount_port: None,
        read_only: false,
        hard: true,
        locks: true,
        udp: false,
        security: 0,
        server: host.trim_matches(['[', ']']).to_string(),
    };
    let mut six = false;
    for one in o.split(',').filter(|x| !x.is_empty()) {
        let (name, value) = one.split_once('=').unwrap_or((one, ""));
        let number = || {
            value
                .parse::<u16>()
                .map_err(|_| format!("nfs: invalid option \"{one}\""))
        };
        match name {
            "addr" => r.address = value.to_string(),
            "vers" | "nfsvers" => {
                r.version = match value {
                    "3" => 3,
                    "4" => 4,
                    "4.0" | "4.1" | "4.2" => {
                        r.minor = value.get(2..).and_then(|m| m.parse().ok());
                        4
                    }
                    _ => return Err(format!("nfs: protocol version \"{value}\" not supported")),
                }
            }
            "port" => r.port = Some(number()?).filter(|&p| p != 0),
            "mountport" => r.mount_port = Some(number()?).filter(|&p| p != 0),
            "ro" => r.read_only = true,
            "rw" => r.read_only = false,
            "soft" => r.hard = false,
            "hard" => r.hard = true,
            "nolock" => r.locks = false,
            "udp" => r.udp = true,
            "tcp" => r.udp = false,
            "proto" => {
                (r.udp, six) = match value {
                    "tcp" => (false, false),
                    "tcp6" => (false, true),
                    "udp" => (true, false),
                    "udp6" => (true, true),
                    _ => return Err(format!("nfs: transport \"{value}\" not supported")),
                }
            }
            // A list such as `krb5p:krb5i` names what is acceptable, preferred first.
            "sec" => {
                r.security = value
                    .split(':')
                    .find_map(|flavor| match flavor {
                        "sys" => Some(0),
                        "krb5" => Some(rpcsec::NONE),
                        "krb5i" => Some(rpcsec::INTEGRITY),
                        "krb5p" => Some(rpcsec::PRIVACY),
                        _ => None,
                    })
                    .ok_or_else(|| format!("nfs: security flavor \"{value}\" not supported"))?;
            }
            // Sizes, timeouts and caching hints: nothing here depends on them.
            _ => {}
        }
    }
    if r.udp {
        // Version 4 runs over streams only.
        if r.version >= 40 || kind == "nfs4" {
            return Err("nfs: version 4 needs proto=tcp".to_string());
        }
        r.version = 3;
    }
    // `proto=tcp6` with a name picks its IPv6 address.
    if six && !r.address.contains(':') {
        r.address = format!("{}%6", r.address);
    }
    if r.address.is_empty() {
        return Err("nfs: the server's address is missing (o: addr=...)".to_string());
    }
    Ok(r)
}

/// What the handle given to the guest stands for.
struct File {
    fh: Fh,
    parent: Fh,
    name: Vec<u8>,
    /// Removed while open: kept under this other name until the last close.
    silly: bool,
}

struct Mounted {
    proto: Box<dyn Protocol>,
    files: Vec<File>,
    by_fileid: BTreeMap<u64, u32>,
    read_only: bool,
    locks: bool,
    version: u32,
    /// 1 = UDP, 2 = IPv6; above them the security service.
    transport: u32,
}

struct Named {
    name: String,
    mounted: Arc<Mutex<Mounted>>,
}

static MOUNTS: Mutex<Vec<Named>> = Mutex::new(Vec::new());

fn resolve(address: &str) -> Result<IpAddr, String> {
    let (address, six) = match address.strip_suffix("%6") {
        Some(name) => (name, true),
        None => (address, false),
    };
    let found: Vec<IpAddr> = (address, 0u16)
        .to_socket_addrs()
        .map_err(|e| format!("nfs: {address}: {e}"))?
        .map(|a| a.ip())
        .collect();
    found
        .iter()
        .find(|a| a.is_ipv6() == six)
        .or_else(|| found.first().filter(|_| !six))
        .copied()
        .ok_or_else(|| format!("nfs: {address}: no address"))
}

/// The name in the server's principal (`nfs/<name>`): the one `device` gives when it is a
/// domain name, else the one DNS has for the address.
fn principal_host(server: &str, address: IpAddr) -> String {
    if server.contains('.') && server.parse::<IpAddr>().is_err() {
        return server.to_string();
    }
    super::bind::name_of(address)
        .or_else(|| {
            server
                .parse::<IpAddr>()
                .is_err()
                .then(|| server.to_string())
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| address.to_string())
}

/// Mounts the volume `name`, once.
pub fn mount(name: &str, o: &Options) -> Result<(), String> {
    let mut all = MOUNTS.lock().expect("nfs mounts");
    if all.iter().any(|m| m.name == name) {
        return Ok(());
    }
    let host = resolve(&o.address)?;
    let fail = |v: u32, e: i64| {
        format!(
            "failed to mount local volume: mount {}:{}: nfs version {v}: {}",
            o.address,
            o.path,
            std::io::Error::from_raw_os_error(-e as i32).kind()
        )
    };
    // The ticket the mount is made with is asked for first, to say what is wrong with it.
    let kerberos = match o.security {
        0 => None,
        service => {
            let client = Arc::new(krb5::Client::new(&principal_host(&o.server, host)));
            client.ticket(0).map_err(|e| {
                format!(
                    "failed to mount local volume: mount {}:{}: kerberos: {e}",
                    o.address, o.path
                )
            })?;
            Some((client, service))
        }
    };
    let security = || {
        kerberos
            .as_ref()
            .map(|(client, service)| Box::new(rpcsec::Security::new(client.clone(), *service)))
    };
    let mut version = o.version;
    let four = || V4::mount(host, &o.path, o.port, o.hard, o.minor, security());
    let three = || {
        V3::mount(
            host,
            &o.path,
            o.port,
            o.mount_port,
            o.hard,
            o.udp,
            security(),
        )
    };
    let mut proto: Box<dyn Protocol> = match version {
        3 => Box::new(three().map_err(|e| fail(3, e))?),
        4 => Box::new(four().map_err(|e| fail(4, e))?),
        _ => match four() {
            Ok(p) => {
                version = 4;
                Box::new(p)
            }
            Err(first) => {
                version = 3;
                Box::new(three().map_err(|_| fail(4, first))?)
            }
        },
    };
    // As the guest's mount table tells them apart: 3, 40, 41 or 42.
    if version == 4 {
        version = 40 + proto.minor();
    }
    // As Linux does, a server that cannot answer for the root refuses the mount.
    let root = proto.root();
    if matches!(proto.getattr(Cred::default(), &root), Err(e) if e == -EIO) {
        return Err(fail(version, -EIO));
    }
    let mounted = Arc::new(Mutex::new(Mounted {
        proto,
        files: vec![File {
            fh: root.clone(),
            parent: root,
            name: Vec::new(),
            silly: false,
        }],
        by_fileid: BTreeMap::new(),
        read_only: o.read_only,
        locks: o.locks,
        version,
        transport: u32::from(o.udp) | u32::from(host.is_ipv6()) << 1 | o.security << 2,
    }));
    // Keeps the locks while the guest does nothing: their lease, and their return to a server
    // that restarted.
    let weak = Arc::downgrade(&mounted);
    std::thread::spawn(move || {
        while let Some(m) = weak.upgrade() {
            m.lock().expect("nfs mount").proto.renew();
            drop(m);
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    });
    all.push(Named {
        name: name.to_string(),
        mounted,
    });
    Ok(())
}

/// The container has ended: what its processes still held on the servers is given back, as Linux
/// does when a process dies, however it died.
pub fn release_all() {
    let Ok(all) = MOUNTS.lock() else { return };
    for named in all.iter() {
        let Ok(mut m) = named.mounted.lock() else {
            continue;
        };
        for (fh, owner, cred) in m.proto.holders() {
            let lock = Lock {
                owner,
                start: 0,
                len: u64::MAX,
                write: false,
                parent: Vec::new(),
                name: Vec::new(),
            };
            let _ = m.proto.unlock(cred, &fh, &lock);
        }
    }
}

/// In a fork child that answers its own requests (no broker): the connections are the parent's.
pub fn in_child() {
    if let Ok(all) = MOUNTS.try_lock() {
        for m in all.iter() {
            if let Ok(mut m) = m.mounted.try_lock() {
                m.proto.reset();
            }
        }
    }
}

fn put_time(m: &mut Out, t: Time) {
    m.u64(t.sec).u32(t.nsec);
}

fn put_stat(m: &mut Out, s: &Stat) {
    m.u32(s.kind.bits() | s.mode & 0o7777)
        .u32(s.nlink)
        .u32(s.uid)
        .u32(s.gid)
        .u64(s.size)
        .u64(s.used)
        .u64(s.fileid);
    put_time(m, s.atime);
    put_time(m, s.mtime);
    put_time(m, s.ctime);
    m.u64(s.change);
}

fn get_set(r: &mut In) -> Result<Set, i64> {
    let mut s = Set::default();
    let which = r.u32()?;
    for (bit, v) in [(1, &mut s.mode), (2, &mut s.uid), (4, &mut s.gid)] {
        if which & bit != 0 {
            *v = Some(r.u32()?);
        }
    }
    if which & 8 != 0 {
        s.size = Some(r.u64()?);
    }
    for (bit, v) in [(16, &mut s.atime), (32, &mut s.mtime)] {
        if which & bit != 0 {
            *v = Some(Time {
                sec: r.u64()?,
                nsec: r.u32()?,
            });
        }
    }
    Ok(s)
}

impl Mounted {
    /// The handle of the file at `fh`, the same for the same file.
    fn handle(&mut self, fh: Fh, fileid: u64, parent: &[u8], name: &[u8]) -> u32 {
        let file = File {
            fh,
            parent: parent.to_vec(),
            name: name.to_vec(),
            silly: false,
        };
        match self.by_fileid.get(&fileid) {
            // A number reused by the server is another file, with another handle.
            Some(&i) if self.files[i as usize].fh == file.fh => {
                // One put aside keeps that name, which its removal needs.
                if !self.files[i as usize].silly {
                    self.files[i as usize] = file;
                }
                i
            }
            _ => {
                let i = self.files.len() as u32;
                self.files.push(file);
                self.by_fileid.insert(fileid, i);
                i
            }
        }
    }

    fn file(&self, handle: u32) -> Result<&File, i64> {
        self.files.get(handle as usize).ok_or(-ESTALE)
    }

    /// Walks to the directory of `path` and returns it with the last name.
    fn parent<'a>(&mut self, cred: Cred, path: &'a [u8]) -> Result<(Fh, &'a [u8]), i64> {
        let mut dir = self.proto.root();
        let mut parts = path.split(|&b| b == b'/').filter(|p| !p.is_empty());
        let mut name = parts.next().unwrap_or_default();
        for next in parts {
            dir = self.proto.lookup(cred, &dir, name)?.0;
            name = next;
        }
        if name == b".." || name == b"." {
            return Err(-EINVAL);
        }
        Ok((dir, name))
    }

    /// The object at `path` (the root, if empty).
    fn find(&mut self, cred: Cred, path: &[u8]) -> Result<(u32, Stat, Fh), i64> {
        let (dir, name) = self.parent(cred, path)?;
        if name.is_empty() {
            let stat = self.proto.getattr(cred, &dir)?;
            return Ok((0, stat, dir));
        }
        let (fh, stat) = self.proto.lookup(cred, &dir, name)?;
        let handle = self.handle(fh.clone(), stat.fileid, &dir, name);
        Ok((handle, stat, fh))
    }

    fn put_found(
        &mut self,
        cred: Cred,
        out: &mut Out,
        handle: u32,
        stat: &Stat,
        fh: &[u8],
    ) -> Result<(), i64> {
        out.u32(handle);
        put_stat(out, stat);
        let target = match stat.kind {
            Kind::Link => self.proto.readlink(cred, fh)?,
            _ => Vec::new(),
        };
        out.bytes(&target);
        Ok(())
    }

    fn lock_of(&self, r: &mut In, handle: u32) -> Result<(Fh, Lock), i64> {
        let file = self.file(handle)?;
        let lock = Lock {
            owner: r.u64()?,
            start: r.u64()?,
            len: r.u64()?,
            write: r.flag()?,
            parent: file.parent.clone(),
            name: file.name.clone(),
        };
        Ok((file.fh.clone(), lock))
    }

    fn run(&mut self, code: u32, cred: Cred, r: &mut In, out: &mut Out) -> Result<(), i64> {
        let changes = matches!(
            code,
            op::WRITE | op::SETATTR | op::CREATE | op::REMOVE | op::RENAME | op::LINK | op::SILLY
        );
        if changes && self.read_only {
            return Err(-EROFS);
        }
        match code {
            op::LOOKUP => {
                let (handle, stat, fh) = self.find(cred, r.bytes()?)?;
                self.put_found(cred, out, handle, &stat, &fh)?;
            }
            op::LIST => {
                let (_, _, dir) = self.find(cred, r.bytes()?)?;
                let entries = self.proto.readdir(cred, &dir)?;
                out.u32(entries.len() as u32);
                for e in entries {
                    let handle = self.handle(e.fh.clone(), e.stat.fileid, &dir, &e.name);
                    out.bytes(&e.name);
                    self.put_found(cred, out, handle, &e.stat, &e.fh)?;
                }
            }
            op::GETATTR => {
                let fh = self.file(r.u32()?)?.fh.clone();
                put_stat(out, &self.proto.getattr(cred, &fh)?);
            }
            op::READ => {
                let fh = self.file(r.u32()?)?.fh.clone();
                let (off, len) = (r.u64()?, r.u32()?);
                let (data, eof) = self.proto.read(cred, &fh, off, len)?;
                out.bytes(&data).flag(eof);
            }
            op::WRITE => {
                let fh = self.file(r.u32()?)?.fh.clone();
                let off = r.u64()?;
                let n = self.proto.write(cred, &fh, off, r.bytes()?)?;
                out.u32(n as u32);
            }
            op::SETATTR => {
                let fh = self.file(r.u32()?)?.fh.clone();
                self.proto.setattr(cred, &fh, &get_set(r)?)?;
            }
            op::CREATE => {
                let (dir, name) = self.parent(cred, r.bytes()?)?;
                let (mode, target) = (r.u32()?, r.bytes()?);
                let new = match mode & 0o170_000 {
                    0o040_000 => New::Dir(mode & 0o7777),
                    0o120_000 => New::Link(target.to_vec()),
                    0o010_000 => New::Special(Kind::Fifo, mode & 0o7777),
                    0o140_000 => New::Special(Kind::Socket, mode & 0o7777),
                    _ => New::File(mode & 0o7777),
                };
                self.proto.create(cred, &dir, name, &new)?;
            }
            op::REMOVE => {
                let (dir, name) = self.parent(cred, r.bytes()?)?;
                let is_dir = r.flag()?;
                self.proto.remove(cred, &dir, name, is_dir)?;
            }
            op::RENAME => {
                let (from, name) = self.parent(cred, r.bytes()?)?;
                let (to, new_name) = self.parent(cred, r.bytes()?)?;
                self.proto.rename(cred, &from, name, &to, new_name)?;
            }
            op::LINK => {
                let (_, stat, fh) = self.find(cred, r.bytes()?)?;
                if stat.kind == Kind::Dir {
                    return Err(-EPERM);
                }
                let (to, new_name) = self.parent(cred, r.bytes()?)?;
                self.proto.link(cred, &fh, &to, new_name)?;
            }
            op::STATFS => {
                let root = self.proto.root();
                let u = self.proto.statfs(cred, &root)?;
                out.u64(u.total)
                    .u64(u.free)
                    .u64(u.avail)
                    .u64(u.files)
                    .u64(u.ffree);
            }
            op::LOCK | op::UNLOCK => {
                let handle = r.u32()?;
                let (fh, lock) = self.lock_of(r, handle)?;
                let granted = if !self.locks {
                    true
                } else if code == op::LOCK {
                    self.proto.lock(cred, &fh, &lock)?
                } else {
                    self.proto.unlock(cred, &fh, &lock)?;
                    true
                };
                out.flag(granted);
            }
            op::SILLY => {
                let path = r.bytes()?;
                let (handle, _, _) = self.find(cred, path)?;
                let (dir, name) = self.parent(cred, path)?;
                let silly = format!(".nfs{:012x}{handle:08x}", std::process::id()).into_bytes();
                self.proto.rename(cred, &dir, name, &dir, &silly)?;
                let file = &mut self.files[handle as usize];
                (file.parent, file.name, file.silly) = (dir, silly, true);
            }
            op::FORGET => {
                let handle = r.u32()?;
                let file = self.file(handle)?;
                if file.silly {
                    let (dir, name) = (file.parent.clone(), file.name.clone());
                    self.proto.remove(cred, &dir, &name, false)?;
                    self.files[handle as usize].silly = false;
                }
            }
            _ => return Err(-EINVAL),
        }
        Ok(())
    }
}

fn run(request: &[u8], out: &mut Out) -> Result<(), i64> {
    let mut r = In(request);
    let code = r.u32()?;
    let cred = Cred {
        uid: r.u32()?,
        gid: r.u32()?,
    };
    if code == op::MOUNTED {
        let name = r.bytes()?;
        let all = MOUNTS.lock().expect("nfs mounts");
        let at = all
            .iter()
            .position(|m| m.name.as_bytes() == name)
            .ok_or(-ENOENT)?;
        out.u32(number(at));
        let mounted = all[at].mounted.lock().expect("nfs mount");
        out.u32(mounted.version).u32(mounted.transport);
        return Ok(());
    }
    let index = r.u32()?;
    // A file received from another container: its volume is mounted by that one's process.
    if index >> 8 != std::process::id() {
        let reply = crate::peer::ask(&pipe(index), request).map_err(|_| -EIO)?;
        let mut reply = In(&reply);
        return match reply.u32()? {
            0 => {
                out.0.extend_from_slice(reply.0);
                Ok(())
            }
            e => Err(-i64::from(e)),
        };
    }
    if code == op::OFFER {
        offer(index, r.u32()?);
        return Ok(());
    }
    let mounted = {
        let all = MOUNTS.lock().expect("nfs mounts");
        let at = (index & 0xff) as usize;
        Arc::clone(&all.get(at).ok_or(-ENOENT)?.mounted)
    };
    let mut m = mounted.lock().expect("nfs mount");
    m.proto.renew();
    m.run(code, cred, &mut r, out)
}

/// The number of a volume: the process that mounted it, which no other has, and its place there.
fn number(at: usize) -> u32 {
    std::process::id() << 8 | at as u32
}

/// The files of volumes of this process that other containers may ask about, as (volume, file).
static SENT: Mutex<BTreeSet<(u32, u32)>> = Mutex::new(BTreeSet::new());

/// The name of the pipe of a volume.
fn pipe(mount: u32) -> String {
    format!("nfs-{mount:08x}")
}

/// Answers other containers about this file from now on.
fn offer(mount: u32, file: u32) {
    SENT.lock().expect("sent files").insert((mount, file));
    crate::peer::serve(&pipe(mount), |asked| {
        // A request begins with the operation, the user, the group, the volume and the file.
        let mut r = In(asked);
        let mut word = || r.u32().ok();
        let about = (|| {
            let (_, _, _) = (word()?, word()?, word()?);
            Some((word()?, word()?))
        })();
        if about.is_some_and(|f| SENT.lock().expect("sent files").contains(&f)) {
            request(asked)
        } else {
            (EACCES as u32).to_be_bytes().to_vec()
        }
    });
}

/// Answers a request: the errno (0 for none) and the results.
pub fn request(request: &[u8]) -> Vec<u8> {
    let mut out = Out::default();
    out.u32(0);
    if let Err(e) = run(request, &mut out) {
        out.0.clear();
        out.u32((-e) as u32);
    }
    out.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_options() {
        let o = options(
            "nfs",
            ":/export",
            "addr=10.0.0.1,rw,nfsvers=4.1,port=1,soft",
        )
        .expect("valid");
        assert_eq!((o.version, o.address.as_str()), (4, "10.0.0.1"));
        assert_eq!(
            (o.path.as_str(), o.port, o.hard),
            ("/export", Some(1), false)
        );
        let o = options("nfs4", "nas:/x", "ro,nolock").expect("valid");
        assert_eq!((o.version, o.address.as_str()), (4, "nas"));
        assert!(o.read_only && !o.locks);
        assert!(options("nfs", ":/x", "").is_err());
        assert!(options("nfs", "/x", "addr=a").is_err());
        assert!(options("nfs", ":/x", "addr=a,vers=2").is_err());
        let o = options("nfs", "[fd00::1]:/x", "proto=udp6").expect("valid");
        assert_eq!((o.address.as_str(), o.udp, o.version), ("fd00::1", true, 3));
        assert!(options("nfs4", ":/x", "addr=a,udp").is_err());
        let security = |o: &str| options("nfs", "h.test:/a", o).map(|r| r.security);
        assert_eq!(security("sec=krb5"), Ok(1));
        assert_eq!(security("sec=krb5i,vers=4"), Ok(2));
        assert_eq!(security("sec=spkm3:krb5p:sys"), Ok(3));
        assert_eq!(security("sec=sys"), Ok(0));
        assert!(security("sec=ntlm").is_err());
    }
}
