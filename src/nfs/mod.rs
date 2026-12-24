//! NFS volumes (`type: nfs` and `nfs4` of the `local` driver). Windows has no NFS client without
//! an optional feature, so the loader is one. It runs in the broker ([`host`]); the guest's
//! processes keep, in memory, a namespace that mirrors what they have seen of the server
//! ([`client`]), so that the rest of the loader handles these files as its own.

mod bind;
pub mod client;
pub mod host;
mod krb5;
mod v3;
mod v4;
mod xdr;

use crate::sys::errno::{
    EACCES, EAGAIN, EEXIST, EINVAL, EIO, EISDIR, EMLINK, ENAMETOOLONG, ENODEV, ENOENT, ENOSPC,
    ENOTDIR, ENOTEMPTY, EOPNOTSUPP, EPERM, EROFS, ESTALE, EXDEV,
};
use xdr::Cred;

/// A file handle: what the server calls a file.
type Fh = Vec<u8>;

#[derive(Clone, Copy, Default, PartialEq, Debug)]
enum Kind {
    #[default]
    File,
    Dir,
    Link,
    Socket,
    Fifo,
    Device,
}

impl Kind {
    /// `ftype3` and `nfs_ftype4` agree.
    fn from_wire(v: u32) -> Kind {
        match v {
            2 => Kind::Dir,
            3 | 4 => Kind::Device,
            5 => Kind::Link,
            6 => Kind::Socket,
            7 => Kind::Fifo,
            _ => Kind::File,
        }
    }

    /// The `S_IFMT` bits.
    fn bits(self) -> u32 {
        match self {
            Kind::File => 0o100_000,
            Kind::Dir => 0o040_000,
            Kind::Link => 0o120_000,
            Kind::Socket => 0o140_000,
            Kind::Fifo => 0o010_000,
            Kind::Device => 0o020_000,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Time {
    sec: u64,
    nsec: u32,
}

#[derive(Clone, Copy, Default)]
struct Stat {
    kind: Kind,
    mode: u32,
    nlink: u32,
    uid: u32,
    gid: u32,
    size: u64,
    used: u64,
    fileid: u64,
    atime: Time,
    mtime: Time,
    ctime: Time,
    /// Differs when the content does.
    change: u64,
}

/// The attributes to change.
#[derive(Clone, Copy, Default)]
struct Set {
    mode: Option<u32>,
    uid: Option<u32>,
    gid: Option<u32>,
    size: Option<u64>,
    atime: Option<Time>,
    mtime: Option<Time>,
}

enum New {
    File(u32),
    Dir(u32),
    Link(Vec<u8>),
    /// A FIFO or the node of a socket.
    Special(Kind, u32),
}

struct Entry {
    name: Vec<u8>,
    fh: Fh,
    stat: Stat,
}

/// The room of a file system, in bytes and in files.
#[derive(Clone, Copy, Default)]
pub struct Usage {
    pub total: u64,
    pub free: u64,
    pub avail: u64,
    pub files: u64,
    pub ffree: u64,
}

/// A record lock: a range of a file, for one owner.
struct Lock {
    owner: u64,
    start: u64,
    /// `u64::MAX`: to the end of the file.
    len: u64,
    write: bool,
    /// Where the file is, which version 4 needs to open it.
    parent: Fh,
    name: Vec<u8>,
}

/// The ranges one owner holds in a file: `(start, end, exclusive)`, `u64::MAX` to the end.
type Ranges = Vec<(u64, u64, bool)>;

/// Takes `[start, start + len)` out of `ranges`.
fn give_back(ranges: &mut Ranges, start: u64, len: u64) {
    let end = start.saturating_add(len);
    for (a, b, write) in std::mem::take(ranges) {
        for (a, b) in [(a, b.min(start)), (a.max(end), b)] {
            if a < b {
                ranges.push((a, b, write));
            }
        }
    }
}

/// What a version of the protocol does.
trait Protocol: Send {
    fn root(&self) -> Fh;
    fn getattr(&mut self, cred: Cred, fh: &[u8]) -> Result<Stat, i64>;
    fn setattr(&mut self, cred: Cred, fh: &[u8], set: &Set) -> Result<(), i64>;
    fn lookup(&mut self, cred: Cred, dir: &[u8], name: &[u8]) -> Result<(Fh, Stat), i64>;
    fn readlink(&mut self, cred: Cred, fh: &[u8]) -> Result<Vec<u8>, i64>;
    /// Up to `len` bytes at `off`, and whether the file ends there.
    fn read(&mut self, cred: Cred, fh: &[u8], off: u64, len: u32) -> Result<(Vec<u8>, bool), i64>;
    /// Writes a part of `data` to the server's disk and says how much.
    fn write(&mut self, cred: Cred, fh: &[u8], off: u64, data: &[u8]) -> Result<usize, i64>;
    fn create(&mut self, cred: Cred, dir: &[u8], name: &[u8], new: &New) -> Result<(), i64>;
    fn remove(&mut self, cred: Cred, dir: &[u8], name: &[u8], is_dir: bool) -> Result<(), i64>;
    fn rename(
        &mut self,
        cred: Cred,
        from: &[u8],
        name: &[u8],
        to: &[u8],
        new_name: &[u8],
    ) -> Result<(), i64>;
    fn link(&mut self, cred: Cred, fh: &[u8], dir: &[u8], name: &[u8]) -> Result<(), i64>;
    fn readdir(&mut self, cred: Cred, dir: &[u8]) -> Result<Vec<Entry>, i64>;
    fn statfs(&mut self, cred: Cred, fh: &[u8]) -> Result<Usage, i64>;
    /// `false`: another owner has a conflicting lock.
    fn lock(&mut self, cred: Cred, fh: &[u8], l: &Lock) -> Result<bool, i64>;
    fn unlock(&mut self, cred: Cred, fh: &[u8], l: &Lock) -> Result<(), i64>;
    /// Who holds locks: (file, owner, whose credentials asked).
    fn holders(&self) -> Vec<(Fh, u64, Cred)>;
    /// Keeps the state the server holds for this client.
    fn renew(&mut self) {}
    /// The minor version spoken.
    fn minor(&self) -> u32 {
        0
    }
    /// Forgets the connections, which belong to the process this one was forked from.
    fn reset(&mut self);
}

/// The errno of an NFS status; the low numbers are those of errno.
fn errno(status: u32) -> i64 {
    -match status {
        1 => EPERM,
        2 => ENOENT,
        5 => EIO,
        13 => EACCES,
        10013 => EAGAIN,
        17 => EEXIST,
        18 => EXDEV,
        19 => ENODEV,
        20 => ENOTDIR,
        21 => EISDIR,
        22 => EINVAL,
        28 => ENOSPC,
        30 => EROFS,
        31 => EMLINK,
        63 => ENAMETOOLONG,
        66 => ENOTEMPTY,
        70 => ESTALE,
        10004 => EOPNOTSUPP,
        _ => EIO,
    }
}
