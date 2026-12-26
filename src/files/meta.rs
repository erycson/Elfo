//! The guest's `stat` and the attributes of a RAM node.

use crate::shape::shared;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const S_IFMT: u32 = 0o170000;
pub const S_IFCHR: u32 = 0o020000;
pub const S_IFIFO: u32 = 0o010000;
pub const S_IFDIR: u32 = 0o040000;
pub const S_IFREG: u32 = 0o100000;
pub const S_IFLNK: u32 = 0o120000;

// A distinct `st_dev` per mount: df finds the mount point by comparing this number.
pub const DEV_RAM: u64 = 2;
pub const DEV_PROC: u64 = 3;
/// The first `tmpfs` mount; the others follow.
pub const DEV_TMPFS: u64 = 0x100;

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Time {
    pub seg: i64,
    pub nano: i64,
}
shared!(Time { seg, nano });

impl Time {
    pub fn now() -> Time {
        let d = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Time {
            seg: d.as_secs() as i64,
            nano: i64::from(d.subsec_nanos()),
        }
    }

    pub fn for_system(self) -> SystemTime {
        UNIX_EPOCH + Duration::new(self.seg.max(0) as u64, self.nano.max(0) as u32)
    }
}

/// What the guest sees in `struct stat`.
#[derive(Clone, Copy, Default)]
pub struct Stat {
    /// Filesystem: 1 disk, `DEV_RAM`, `DEV_PROC` (0 means 1).
    pub dev: u64,
    pub mode: u32,
    pub nlink: u64,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub ino: u64,
    pub rdev: u64,
    pub blocks: u64,
    pub atime: Time,
    pub mtime: Time,
    pub ctime: Time,
}

impl Stat {
    pub fn is_dir(&self) -> bool {
        self.mode & S_IFMT == S_IFDIR
    }

    /// Synthetic object (/proc, devices, stdio).
    pub fn simple(mode: u32, size: u64, ino: u64) -> Stat {
        Stat {
            mode,
            nlink: 1,
            size,
            ino,
            ..Stat::default()
        }
    }
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct Attr {
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub nlink: u64,
    pub atime: Time,
    pub mtime: Time,
    pub ctime: Time,
}
shared!(Attr {
    mode,
    uid,
    gid,
    nlink,
    atime,
    mtime,
    ctime
});

impl Attr {
    /// `mode` with the type (`S_IFREG`, `S_IFDIR`...).
    pub fn new(mode: u32) -> Attr {
        let t = Time::now();
        Attr {
            mode,
            uid: crate::cred::fsuid(),
            gid: crate::cred::fsgid(),
            nlink: 1,
            atime: t,
            mtime: t,
            ctime: t,
        }
    }

    /// The `stat` of the RAM object of inode `ino`.
    pub fn stat(&self, ino: u64, size: u64) -> Stat {
        Stat {
            dev: DEV_RAM,
            mode: self.mode,
            nlink: self.nlink,
            uid: self.uid,
            gid: self.gid,
            size,
            ino,
            rdev: 0,
            blocks: size.div_ceil(4096) * 8,
            atime: self.atime,
            mtime: self.mtime,
            ctime: self.ctime,
        }
    }
}

/// The attributes of a RAM object, kept in shared memory. The inode belongs to the object, not the name:
/// it survives `rename` and `link`.
pub struct Meta {
    pub ino: u64,
    a: u64,
}

impl Meta {
    /// `a`: address of the `Attr` in shared memory.
    pub fn from(ino: u64, a: u64) -> Meta {
        Meta { ino, a }
    }

    fn with<R>(&self, f: impl FnOnce(&mut Attr) -> R) -> R {
        let (_t, a) = crate::ram::attributes(self.a);
        // SAFETY: the `Attr` lives with the node, which the owner of this `Meta` holds.
        f(unsafe { &mut *a })
    }

    pub fn attr(&self) -> Attr {
        self.with(|a| *a)
    }

    pub fn change(&self, f: impl FnOnce(&mut Attr)) {
        self.with(|a| {
            f(a);
            a.ctime = Time::now();
        });
    }

    /// Takes the attributes a server says the file has.
    pub fn set(&self, mode: u32, nlink: u64, owner: (u32, u32), times: [Time; 3]) {
        self.with(|a| {
            a.mode = mode;
            a.nlink = nlink;
            (a.uid, a.gid) = owner;
            [a.atime, a.mtime, a.ctime] = times;
        });
    }

    /// Content changed.
    pub fn touched(&self) {
        let t = Time::now();
        self.with(|a| {
            a.mtime = t;
            a.ctime = t;
        });
    }

    /// `stat` of a RAM object.
    pub fn stat(&self, size: u64) -> Stat {
        self.attr().stat(self.ino, size)
    }
}
