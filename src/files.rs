//! The guest's file descriptor table.
//! Guest paths are resolved inside the image folder (the guest's "/" root); the
//! resolution of "..", the current directory and links lives in `ops`. /proc is virtual (src/procfs.rs).
//! Files are written to the real disk: RAM only keeps what the guest mapped.

pub mod cache;
pub mod console;
pub(crate) mod disk;
mod dns;
pub mod etc;
pub mod fifo;
pub mod follow;
mod hostwatch;
pub mod inotify;
pub mod locks;
mod memory;
mod meta;
pub mod mounts;
pub mod netlink;
mod objects;
pub mod ops;
pub mod overlay;
pub mod permissions;
pub mod pipe;
pub mod pty;
pub mod scm_rights;
pub mod sigio;
pub mod socket;
pub mod wait;

pub use meta::{Attr, Meta, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG, Stat, Time};
pub use objects::Object;
pub use pipe::{adopt, create_pipe};

use crate::hostfs::{Open as OpenOptions, Way};
use crate::maps::Behind;
use crate::procfs;
pub use crate::ram::RamEntry;
use crate::ram::{Cursor, RamNode, Space, common};
use crate::sys::errno::ENXIO;
use crate::sys::errno::*;
use crate::{bell, signals, threads};
use meta::{S_IFCHR, S_IFIFO};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::FileExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Console::{STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

/// Descriptor table size: the `RLIMIT_NOFILE` soft limit (ulimits), at most this many.
fn max_fds() -> usize {
    crate::limits::nofile().min(1 << 20)
}

const O_WRONLY: u64 = 1;
const O_RDWR: u64 = 2;
const O_ACCMODE: u64 = 3;
const O_CREAT: u64 = 0o100;
const O_EXCL: u64 = 0o200;
const O_TRUNC: u64 = 0o1000;
pub const O_APPEND: u64 = 0o2000;
/// Also set in `O_SYNC`: each write returns only after reaching the disk.
const O_DSYNC: u64 = 0o10000;
/// The Windows handle flag with that meaning.
const FILE_FLAG_WRITE_THROUGH: u32 = 0x8000_0000;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const O_DIRECTORY: u64 = 0o200000;
/// With `O_DIRECTORY`, a file without a name in the directory.
const O_TMPFILE: u64 = 0o20000000 | O_DIRECTORY;
pub const O_PATH: u64 = 0o10000000;
pub const O_NOFOLLOW: u64 = 0o400000;
pub const O_NONBLOCK: u64 = 0o4000;
pub const O_ASYNC: u64 = 0o20000;
pub const O_LARGEFILE: u64 = 0o100000;
pub const O_CLOEXEC: u64 = 0o2000000;

const DT_CHR: u8 = 2;
pub const DT_DIR: u8 = 4;
pub const DT_REG: u8 = 8;
pub const DT_LNK: u8 = 10;

/// Characters NTFS does not accept in names; on disk they become U+F000+c, as in WSL.
const FORBIDDEN: &[char] = &['<', '>', ':', '"', '|', '?', '*', '\\'];

/// /dev devices that the loader simulates.
#[derive(Clone, Copy, PartialEq)]
pub enum Dev {
    Null,
    Zero,
    Full,
    Random,
    /// `/dev/dxg`, in a container with the card of a host that has its Linux libraries.
    Dxg,
}

const DEVICES: &[(&str, Dev, u64)] = &[
    ("full", Dev::Full, 0x107),
    ("null", Dev::Null, 0x103),
    ("random", Dev::Random, 0x108),
    ("urandom", Dev::Random, 0x109),
    ("zero", Dev::Zero, 0x105),
    ("dxg", Dev::Dxg, 10 << 8 | 125),
];

/// The devices this container has.
fn devices() -> impl Iterator<Item = &'static (&'static str, Dev, u64)> {
    DEVICES
        .iter()
        .filter(|d| d.1 != Dev::Dxg || crate::limits::get("dxg").is_some())
}

/// A disk file as its descriptors hold it.
pub struct Opened {
    f: File,
    /// Whose turn it is to use the position, which the duplicates share. Windows moves it even in
    /// a read or a write at a given place, which then has to put it back. Taken last of all locks.
    turn: Arc<Mutex<()>>,
    /// The same between the processes that have the description.
    id: u64,
}

/// The turn, among the threads of this process and then among the processes.
struct OpenedTurn<'a>(
    common::PositionTurn,
    #[allow(dead_code)] std::sync::MutexGuard<'a, ()>,
);

impl std::ops::Deref for Opened {
    type Target = File;

    fn deref(&self) -> &File {
        &self.f
    }
}

impl Opened {
    fn new(f: File) -> Arc<Opened> {
        Opened::received(f, common::position_id())
    }

    /// The handle of the description that other processes know as `id`.
    fn received(f: File, id: u64) -> Arc<Opened> {
        Arc::new(Opened {
            f,
            turn: Arc::default(),
            id,
        })
    }

    /// Another handle of the same open file, with the same position.
    pub fn duplicate(&self) -> io::Result<Arc<Opened>> {
        Ok(Arc::new(Opened {
            f: self.f.try_clone()?,
            turn: Arc::clone(&self.turn),
            id: self.id,
        }))
    }

    fn turn(&self) -> io::Result<OpenedTurn<'_>> {
        let own = self.turn.lock().expect("position mutex poisoned");
        let turn = common::position_turn(self.id);
        if let Some(back) = turn.lost() {
            (&self.f).seek(SeekFrom::Start(back))?;
            turn.is_back();
        }
        Ok(OpenedTurn(turn, own))
    }

    /// Moves the position past `len` bytes that are read or written at the place this gives. With
    /// `inside`, no further than the end of the file.
    fn claim(&self, len: u64, inside: bool) -> io::Result<u64> {
        let _turn = self.turn()?;
        let mut file = &self.f;
        let at = file.stream_position()?;
        let mut end = at.saturating_add(len);
        if inside {
            end = end.min(file.metadata()?.len()).max(at);
        }
        file.seek(SeekFrom::Start(end))?;
        Ok(at)
    }

    fn position(&self) -> io::Result<u64> {
        let _turn = self.turn()?;
        (&self.f).stream_position()
    }

    fn seek(&self, to: SeekFrom) -> io::Result<u64> {
        let _turn = self.turn()?;
        (&self.f).seek(to)
    }

    fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        let _turn = self.turn()?;
        (&self.f).read(buf)
    }

    fn write(&self, data: &[u8]) -> io::Result<usize> {
        let _turn = self.turn()?;
        (&self.f).write(data)
    }

    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.in_place(|f| f.seek_read(buf, off))
    }

    fn write_at(&self, off: u64, data: &[u8]) -> io::Result<usize> {
        self.in_place(|f| f.seek_write(data, off))
    }

    /// Runs `f`, which moves the position, and puts it back.
    fn in_place(&self, f: impl FnOnce(&File) -> io::Result<usize>) -> io::Result<usize> {
        let turn = self.turn()?;
        let mut file = &self.f;
        let before = file.stream_position()?;
        turn.0.leaves(before);
        let n = f(file);
        file.seek(SeekFrom::Start(before))?;
        turn.0.is_back();
        n
    }
}

pub enum Fd {
    /// End of an anonymous NT pipe. `without_wait` (O_NONBLOCK) is shared by duplicates.
    Pipe {
        f: Arc<pipe::PipeFile>,
        write: bool,
        without_wait: Arc<AtomicBool>,
        ino: u64,
    },
    Socket(Arc<socket::Socket>),
    /// The set of an epoll.
    Epoll(wait::Set),
    /// signalfd: mask and O_NONBLOCK are shared by duplicates.
    Signals(Arc<AtomicU64>, Arc<AtomicBool>),
    /// eventfd, timerfd or pidfd.
    Object(Arc<Object>),
    Stdin,
    Stdout,
    Stderr,
    /// Host file.
    File {
        /// Before `f`: released while the handle is still valid.
        mark: locks::Mark,
        f: Arc<Opened>,
        /// Guest path (normalized) used for /proc/<pid>/fd/N.
        name: String,
        append: bool,
        readable: bool,
        writable: bool,
    },
    /// Directory. Duplicates share what was listed; `pos` (see [`Place`]) is also shared with the
    /// processes that have the same open file description.
    Dir {
        mark: locks::Mark,
        /// Locked only with the table.
        listing: Arc<Mutex<Listing>>,
        pos: Arc<Cursor>,
        name: String,
        /// The directory itself, which `name` follows through renames.
        anchor: follow::Anchor,
    },
    /// RAM file (prefix configured in ELFO_TMPFS). `pos` and `mark` are shared
    /// between duplicates, as in the Linux open file description.
    Ram {
        node: Node,
        pos: Arc<Cursor>,
        mark: locks::Mark,
        readable: bool,
        writable: bool,
        append: bool,
        name: String,
    },
    /// Virtual /proc file: content generated at open time. `pos` is shared as that of `Ram`.
    Mem {
        data: Arc<Vec<u8>>,
        pos: Arc<Cursor>,
        name: String,
    },
    /// Either side of a pseudo-terminal.
    Pty(Arc<pty::End>),
    /// /dev device.
    Dev {
        dev: Dev,
        name: String,
    },
    /// O_PATH descriptor of what has nothing to open: a symbolic link, a FIFO, a socket or a
    /// device node. Files and directories opened with O_PATH are `File`, `Ram` and `Dir`.
    Path {
        name: String,
        /// What F_GETFL answers: O_PATH and the flags of that open it keeps.
        flags: u64,
        /// The credentials of the open (`cred::stamp`).
        cred: u64,
        anchor: follow::Anchor,
    },
}

/// Contents of a RAM file. Shared by all descriptors that opened it.
pub type Node = Arc<RamNode>;

/// What a name is looked up with. A call takes hold of it and goes to the disk without the table:
/// the other threads of the process open, read and close meanwhile.
#[derive(Clone)]
struct Names {
    root: PathBuf,
    /// Guest prefixes (normalized, e.g. "/tmp") served from RAM.
    tmpfs: Vec<String>,
    /// Temp FS, keyed by the normalized guest path.
    ram: Space,
    /// Root of the `chroot`, as a guest path without the trailing slash ("" = no chroot). The
    /// paths circulating inside are always the full ones; only the guest sees them without it.
    jail: String,
    umask: u32,
}

struct Table {
    names: Arc<Names>,
    fds: Vec<Option<Fd>>,
    /// Per sized `tmpfs`: bytes in use when last added up, and `ram::growth` at that moment.
    usage: BTreeMap<String, (u64, u64)>,
    cwd: String,
    /// The directory itself, which `cwd` follows through renames.
    cwd_anchor: follow::Anchor,
    /// Descriptors with FD_CLOEXEC: closed on execve.
    cloexec: BTreeSet<usize>,
}

impl std::ops::Deref for Table {
    type Target = Names;

    fn deref(&self) -> &Names {
        &self.names
    }
}

static TABLE: Mutex<Option<Table>> = Mutex::new(None);

fn new_table(root: PathBuf, tmpfs: &[String]) -> Table {
    let tmpfs: Vec<String> = tmpfs.iter().filter_map(|p| norm(p)).collect();
    let ram = Space::new();
    for p in &tmpfs {
        // The first files there are.
        RamNode::with_mode(S_IFDIR | 0o1777)
            .and_then(|n| ram.insert(p.clone(), RamEntry::Dir(n)))
            .expect("an empty temp FS");
    }
    Table {
        names: Arc::new(Names {
            root,
            tmpfs,
            ram,
            jail: String::new(),
            umask: 0o022,
        }),
        fds: vec![Some(Fd::Stdin), Some(Fd::Stdout), Some(Fd::Stderr)],
        usage: BTreeMap::new(),
        cwd: "/".to_string(),
        cwd_anchor: follow::Anchor::default(),
        cloexec: BTreeSet::new(),
    }
}

/// Initializes the table with stdin/stdout/stderr, the guest root and the RAM prefixes.
pub fn init(root: PathBuf, tmpfs: &[String]) {
    let _ = HOST_ROOT.set(root.clone());
    // With everything in RAM there is no disk file at the root: no permissions to load.
    if !tmpfs.iter().any(|p| p == "/") {
        permissions::register_root(&root);
    }
    *TABLE.lock().expect("files mutex poisoned") = Some(new_table(root, tmpfs));
}

/// Takes part in the IPC namespace the container asked to share (no-op for a private one). The
/// limits are already loaded: the size of the namespace's /dev/shm comes from them.
pub fn share_ipc() {
    if crate::ram::common::join() {
        with(|t| t.ram.share_shm(crate::limits::shm_size()));
        crate::ram::adopt(crate::ram::common::bases()[0]);
        crate::sysv::adopt_queues();
    }
}

/// Mounts the `tmpfs` volumes `(mount point, volume, nocopy)`: the memory of each is the one the
/// other running containers that use it have. The first of them fills it with what the image
/// has there.
pub fn share_volumes(
    volumes: &[(String, String, bool)],
    nfs: &[crate::compose::NfsMount],
) -> Result<(), String> {
    if volumes.is_empty() && nfs.is_empty() {
        return Ok(());
    }
    // Another `ELFO_HOME` is another host: its volumes are apart.
    let home = std::env::var("ELFO_HOME")
        .unwrap_or_default()
        .to_lowercase();
    let keys: Vec<u64> = volumes
        .iter()
        .map(|(_, name, _)| {
            format!("{home}\n{name}")
                .bytes()
                .fold(0xcbf2_9ce4_8422_2325u64, |h, c| {
                    (h ^ u64::from(c)).wrapping_mul(0x0100_0000_01b3)
                })
        })
        .collect();
    let bases = crate::ram::common::attach(&keys)?;
    let _t = crate::ram::common::lock();
    let mut mounted = Vec::new();
    for ((guest, _, nocopy), base) in volumes.iter().zip(bases) {
        let Some(guest) = norm(guest) else { continue };
        let (volume, fresh) = Space::volume(base);
        with(|t| fill_volume(t, &guest, volume, fresh, *nocopy))
            .map_err(|e| format!("volume {guest}: errno {}", -e))?;
        crate::ram::adopt(base);
        mounted.push((guest, volume));
    }
    // Each NFS volume has a namespace of its own, which mirrors the server's.
    let mut remote = Vec::new();
    let mut images = Vec::new();
    for v in nfs {
        let Some(guest) = norm(&v.guest) else {
            continue;
        };
        let (index, version, transport) = crate::nfs::client::index_of(&v.name)
            .map_err(|_| format!("nfs volume {}: not mounted", v.name))?;
        let space = Space::new();
        let prefix = format!("{guest}/");
        // What the image has there, which an empty volume receives.
        with(|t| {
            let mut entries = Vec::new();
            for path in std::iter::once(guest.clone()).chain(t.ram.paths(&prefix)) {
                if let Some(entry) = t.ram.remove(&path) {
                    entries.push((path, entry));
                }
            }
            if !v.nocopy && !v.read_only && entries.len() > 1 {
                images.push((prefix.clone(), entries));
            }
        });
        mounted.push((guest.clone(), space));
        remote.push(crate::nfs::client::Mount {
            guest: guest.clone(),
            index,
            space,
            read_only: v.read_only,
        });
        crate::nfs::client::register_mount(
            &guest,
            &v.source,
            (version, transport),
            v.read_only,
            &v.address,
        );
    }
    Space::mount(mounted);
    let _ = NFS_SOURCES.set(
        nfs.iter()
            .filter_map(|v| Some((norm(&v.guest)?, format!("{}{}", v.address, v.source))))
            .collect(),
    );
    let points: Vec<String> = remote.iter().map(|m| m.guest.clone()).collect();
    crate::nfs::client::register(remote);
    for point in points {
        crate::nfs::client::refresh(&point);
    }
    for (prefix, entries) in images {
        with(|t| copy_up(t, &prefix, &entries)).map_err(|e| {
            let error = std::io::Error::from_raw_os_error(-e as i32).kind();
            format!("copying the image's files to the volume at {prefix}: {error}")
        })?;
    }
    Ok(())
}

/// Sends the image's files of a mount point to the server, if its export is empty.
fn copy_up(t: &mut Table, prefix: &str, entries: &[(String, RamEntry)]) -> Result<(), i64> {
    use crate::nfs::client;
    if !t.ram.children(prefix).is_empty() {
        return Ok(());
    }
    // The names already sent, so that two names of one file stay two names of one.
    let mut sent: BTreeMap<u64, &str> = BTreeMap::new();
    for (i, (path, entry)) in entries.iter().enumerate() {
        let attr = entry.no().meta.attr();
        // The first is the mount point itself, which exists.
        if i > 0 {
            if let Some(first) = sent.get(&entry.no().address()) {
                client::link(first, path)?;
                continue;
            }
            let target = match entry {
                RamEntry::Link(_, target) => target.as_str(),
                _ => "",
            };
            client::create(path, attr.mode, target)?;
            sent.insert(entry.no().address(), path);
        }
        let node = Arc::clone(t.ram.get(path).ok_or(-EIO)?.no());
        if let RamEntry::File(from) = entry {
            let mut buf = vec![0; 1 << 17];
            let mut at = 0;
            loop {
                let n = from.read_local(at, &mut buf);
                if n == 0 {
                    break;
                }
                client::write(&node, at, &buf[..n])?;
                at += n as u64;
            }
        }
        // A link has no mode of its own.
        let mode = (!matches!(entry, RamEntry::Link(..))).then_some(attr.mode & 0o7777);
        let owner = (Some(attr.uid), Some(attr.gid));
        client::set(&node, mode, owner, None, (None, Some(attr.mtime)))?;
    }
    Ok(())
}

/// Moves what the image has at `guest` into the volume if it is new, and hides it otherwise.
fn fill_volume(
    t: &mut Table,
    guest: &str,
    volume: Space,
    fresh: bool,
    nocopy: bool,
) -> Result<(), i64> {
    let prefix = format!("{guest}/");
    let inside = t.ram.paths(&prefix);
    if fresh {
        // The files copied so far, so that two names of one stay two names of one.
        let mut copies: BTreeMap<u64, Node> = BTreeMap::new();
        for path in std::iter::once(guest.to_string()).chain(inside.iter().cloned()) {
            if nocopy && path != guest {
                break;
            }
            let Some(entry) = t.ram.get(&path) else {
                continue;
            };
            let key = match &path[guest.len()..] {
                "" => "/".to_string(),
                rest => rest.to_string(),
            };
            let old = entry.no();
            let new = if let Some(new) = copies.get(&old.meta.ino) {
                Arc::clone(new)
            } else {
                let attr = old.meta.attr();
                let new = volume.file(attr.mode)?;
                if let RamEntry::File(_) = entry {
                    copy_contents(old, &new);
                }
                if let RamEntry::Link(_, target) = &entry {
                    new.define_target(target)?;
                }
                new.meta.change(|a| {
                    let nlink = a.nlink;
                    *a = attr;
                    a.nlink = nlink;
                });
                copies.insert(old.meta.ino, Arc::clone(&new));
                new
            };
            let entry = match entry {
                RamEntry::Dir(_) => RamEntry::Dir(new),
                RamEntry::Link(_, target) => RamEntry::Link(new, target),
                RamEntry::File(_) => RamEntry::File(new),
            };
            volume.insert(key, entry)?;
        }
    }
    for path in inside {
        t.ram.remove(&path);
    }
    Ok(())
}

fn copy_contents(from: &RamNode, to: &RamNode) {
    let mut buffer = vec![0u8; 1 << 20];
    let mut at = 0;
    loop {
        let n = from.read_at(at, &mut buffer);
        if n == 0 || to.write_at(at, &buffer[..n]).is_err() {
            return;
        }
        at += n as u64;
    }
}

/// RAM prefixes from ELFO_TMPFS (comma-separated). Absent = everything on disk.
pub fn tmpfs_from_env() -> Vec<String> {
    std::env::var("ELFO_TMPFS")
        .map(|v| {
            v.split(',')
                .map(str::to_string)
                .filter(|p| !p.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Normalized guest path ("/a/b"), without "." and repeated slashes.
/// Returns None if there is ".." (`ops` resolves "..").
fn norm(guest: &str) -> Option<String> {
    clean(guest).map(Cow::into_owned)
}

/// The same, without a copy of what is already so: every call on a name asks several times.
fn clean(guest: &str) -> Option<Cow<'_, str>> {
    let mut names = guest.split('/');
    if names.next() == Some("") && names.all(|n| !matches!(n, "" | "." | "..")) {
        return Some(Cow::Borrowed(guest));
    }
    let mut out = String::with_capacity(guest.len() + 1);
    for comp in guest.split('/') {
        match comp {
            "" | "." => {}
            ".." => return None,
            name => {
                out.push('/');
                out.push_str(name);
            }
        }
    }
    if out.is_empty() {
        out.push('/');
    }
    Some(Cow::Owned(out))
}

impl Names {
    /// The path as the guest sees it: without the `chroot` root.
    fn root_outside(&self, global: &str) -> String {
        if self.jail.is_empty() {
            return global.to_string();
        }
        match global.strip_prefix(self.jail.as_str()) {
            Some("") => "/".to_string(),
            Some(rest) if rest.starts_with('/') => rest.to_string(),
            // Outside the root (the current directory from before the chroot): as Linux shows it.
            _ if global.starts_with('/') => format!("(unreachable){global}"),
            _ => global.to_string(),
        }
    }
}

/// A volume: a host folder mounted at a guest path (step 7).
pub struct Volume {
    pub guest: String,
    pub host: PathBuf,
    pub only_read: bool,
    /// The volume's write cache (an Elfo extension), if requested.
    pub cache: Option<Arc<cache::Cache>>,
}

static VOLUMES: std::sync::OnceLock<Vec<Volume>> = std::sync::OnceLock::new();

/// Registers the volumes of this run. Each mount point becomes a directory in the RAM
/// namespace, so it shows up in the parent's listing. Only valid once per process.
pub fn mount_volumes(volumes: Vec<Volume>) -> Result<(), String> {
    let mut vs = Vec::new();
    for v in volumes {
        let guest = norm(&v.guest).ok_or_else(|| format!("volume {}: invalid path", v.guest))?;
        if guest == "/" {
            return Err("a volume at / is not supported".to_string());
        }
        // A single file (`-v ./nginx.conf:/etc/nginx/nginx.conf`) is mounted as it is: its own
        // mount point is not a directory.
        let single = crate::hostfs::size(&v.host).is_some() && !crate::hostfs::is_dir(&v.host);
        if !single {
            crate::hostfs::mount(&v.host)
                .map_err(|e| format!("volume {guest}: {}: {e}", v.host.display()))?;
        }
        // A single file has its own log of owners and modes too.
        permissions::register_root(&v.host);
        with(|t| -> Result<(), i64> {
            let mut acc = String::new();
            let parts = guest.split('/').filter(|c| !c.is_empty()).count();
            for (n, comp) in guest.split('/').filter(|c| !c.is_empty()).enumerate() {
                acc.push('/');
                acc.push_str(comp);
                if single && n + 1 == parts {
                    break;
                }
                if !t.ram.contains_key(&acc) {
                    let dir = RamNode::with_mode(S_IFDIR | 0o755)?;
                    t.ram.insert(acc.clone(), RamEntry::Dir(dir))?;
                }
            }
            Ok(())
        })
        .map_err(|e| format!("volume {guest}: errno {}", -e))?;
        vs.push(Volume { guest, ..v });
    }
    cache::register(vs.iter().filter_map(|v| v.cache.clone()).collect());
    VOLUMES
        .set(vs)
        .map_err(|_| "volumes already mounted".to_string())
}

/// The volume containing `guest` (the one with the longest path) and the rest of the path inside it.
fn volume_of(guest: &str) -> Option<(&'static Volume, String)> {
    let key = clean(guest)?;
    VOLUMES
        .get()?
        .iter()
        .filter(|v| {
            key == v.guest.as_str()
                || (key.starts_with(v.guest.as_str())
                    && key.as_bytes().get(v.guest.len()) == Some(&b'/'))
        })
        .max_by_key(|v| v.guest.len())
        .map(|v| (v, key[v.guest.len()..].to_string()))
}

/// Whether the guest path is a file of a volume, which the machine sees too.
pub fn in_volume(guest: &str) -> bool {
    volume_of(guest).is_some()
}

/// Whether a volume is mounted exactly at `guest`: Linux answers EBUSY to removing or moving
/// the mount point itself.
fn is_volume_target(guest: &str) -> bool {
    volume_of(guest).is_some_and(|(_, rest)| rest.is_empty())
}

/// With `read_only: true` the root is read-only except for these prefixes (the `tmpfs` mounts).
static READ_ONLY: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// Makes the root read-only (`read_only: true`). Volumes keep their own mode; `tmpfs`
/// mounts, the devices, `/proc`, `/sys` and the files Docker mounts (`/etc/hosts`...) stay writable.
pub fn set_read_only(writable: &[String]) {
    let mut w: Vec<String> = writable.iter().filter_map(|p| norm(p)).collect();
    for p in [
        "/dev",
        "/proc",
        "/sys",
        "/etc/hosts",
        "/etc/resolv.conf",
        "/etc/hostname",
    ] {
        w.push(p.to_string());
    }
    let _ = READ_ONLY.set(w);
}

/// Is the path on a volume mounted read-only, or on a read-only root?
fn volume_ro(guest: &str) -> bool {
    if norm(guest).is_some_and(|g| crate::nfs::client::read_only(&g)) {
        return true;
    }
    if let Some((v, _)) = volume_of(guest) {
        return v.only_read;
    }
    READ_ONLY.get().is_some_and(|w| {
        norm(guest).is_some_and(|k| {
            !w.iter().any(|p| {
                k == *p || (k.starts_with(p.as_str()) && k.as_bytes().get(p.len()) == Some(&b'/'))
            })
        })
    })
}

/// RAM key if `guest` is under a configured prefix; None if it is on disk.
fn ram_key(t: &Names, guest: &str) -> Option<String> {
    let key = clean(guest)?;
    let inside = t.tmpfs.iter().any(|pre| {
        pre == "/"
            || key == pre.as_str()
            || (key.starts_with(pre.as_str()) && key.as_bytes().get(pre.len()) == Some(&b'/'))
    });
    (inside && volume_of(&key).is_none()).then(|| key.into_owned())
}

#[cfg(test)]
fn ram_is_dir(t: &Names, key: &str) -> bool {
    matches!(t.ram.get(key), Some(RamEntry::Dir(_)))
}

/// The mount that `guest` is on, as far as the volumes go: where it is mounted.
fn mount_of(guest: &str) -> &'static str {
    volume_of(guest).map_or("", |(v, _)| v.guest.as_str())
}

/// The folder of Windows that the mount of the disk file `guest` is, and where it is mounted.
fn top_of(t: &Names, guest: &str) -> (PathBuf, &'static str) {
    match volume_of(guest) {
        Some((v, _)) => (v.host.clone(), v.guest.as_str()),
        None => (t.root.clone(), ""),
    }
}

/// Whether something is mounted below the directory `key` of the temp FS.
fn mounted_below(t: &Names, key: &str) -> bool {
    let below = |p: &str| p.strip_prefix(key).is_some_and(|r| r.starts_with('/'));
    Space::mount_below(key)
        || t.tmpfs.iter().any(|p| below(p))
        || VOLUMES
            .get()
            .is_some_and(|vs| vs.iter().any(|v| below(&v.guest)))
}

/// What a listing says of a name.
#[derive(Clone)]
pub struct Listed {
    name: String,
    /// `d_type`.
    kind: u8,
    /// The inode that `stat` gives, 0 while the listing does not know it (see [`number`]).
    ino: u64,
}

impl From<(String, u8)> for Listed {
    fn from((name, kind): (String, u8)) -> Listed {
        Listed { name, kind, ino: 0 }
    }
}

fn listed(entries: Vec<(String, u8)>) -> Vec<Listed> {
    entries.into_iter().map(Listed::from).collect()
}

/// Direct entries of a RAM directory.
fn ram_list(t: &Names, key: &str) -> Vec<Listed> {
    let prefix = format!("{}/", key.trim_end_matches('/'));
    let mut entries = listed(points());
    for (name, entry) in t.ram.children(&prefix) {
        let ino = entry.no().meta.ino;
        let kind = match entry {
            RamEntry::File(_) => DT_REG,
            RamEntry::Dir(_) => DT_DIR,
            RamEntry::Link(..) => DT_LNK,
        };
        entries.push(Listed { name, kind, ino });
    }
    entries
}

/// When the entries of an open directory were read.
#[derive(Clone, Copy, Default)]
pub struct Seen {
    /// [`follow::changes`] by then: what the guests did.
    changes: u64,
    /// [`disk::listing_time`] by then: what the programs of Windows did too.
    time: i64,
}

impl Seen {
    fn after(changes: u64) -> Self {
        Self { changes, time: 0 }
    }
}

/// What an open directory was found to have.
pub struct Listing {
    entries: Vec<Listed>,
    /// When they were read. None: they are still to be.
    read: Option<Seen>,
    /// The round of the position (see [`Place`]) they are for.
    round: u32,
}

/// What the position of an open directory says to all that share it, packed in its number: the
/// entry that comes next, and the round, which changes when the reading starts over and when
/// somebody lists the directory again. A process whose entries are of another round reads them
/// again, as the place is one in those of somebody else.
#[derive(Clone, Copy, PartialEq)]
struct Place {
    next: u32,
    round: u32,
}

impl Place {
    fn of(pos: u64) -> Self {
        Self {
            next: pos as u32,
            round: (pos >> 32) as u32,
        }
    }

    fn number(self) -> u64 {
        u64::from(self.round) << 32 | u64::from(self.next)
    }

    fn now(pos: &Cursor) -> Self {
        Self::of(*pos.lock().expect("no error"))
    }
}

/// A descriptor of the directory `name`, listed at `read`; None: it is still to be.
fn folder(
    name: String,
    entries: Vec<Listed>,
    read: Option<Seen>,
    anchor: follow::Anchor,
) -> Result<Fd, i64> {
    Ok(Fd::Dir {
        mark: locks::Mark::name(&name),
        listing: Arc::new(Mutex::new(Listing {
            entries,
            read,
            round: 0,
        })),
        pos: Cursor::new()?,
        name,
        anchor,
    })
}

/// Puts a generated file in the table.
fn put_generated(data: Vec<u8>, name: String) -> i64 {
    match Cursor::new() {
        Ok(pos) => put(Fd::Mem {
            data: Arc::new(data),
            pos,
            name,
        }),
        Err(e) => e,
    }
}

fn points() -> Vec<(String, u8)> {
    vec![(".".to_string(), DT_DIR), ("..".to_string(), DT_DIR)]
}

/// The number of the current directory, for a reader of another process to follow it.
pub fn cwd_number() -> u64 {
    let g = TABLE.lock().expect("files mutex poisoned");
    g.as_ref().map_or(0, |t| t.cwd_anchor.ino())
}

/// The name now of the current directory another process published as `name`.
pub fn published_cwd(name: &str, number: u64) -> String {
    with(|t| follow::Anchor::published(number).current(t, name))
}

/// The current directory and the root of this process, outside any `chroot`.
pub fn cwd_and_root() -> (String, String) {
    let g = TABLE.lock().expect("files mutex poisoned");
    let (cwd, jail) = g
        .as_ref()
        .map_or(("/", ""), |t| (t.cwd.as_str(), t.jail.as_str()));
    let root = if jail.is_empty() { "/" } else { jail };
    (cwd.to_string(), root.to_string())
}

/// A name from outside any `chroot` as this process sees it.
pub fn seen_as(global: &str) -> String {
    with(|t| t.root_outside(global))
}

fn with<T>(f: impl FnOnce(&mut Table) -> T) -> T {
    let mut g = TABLE.lock().expect("files mutex poisoned");
    let t = g.as_mut().expect("files::init was not called");
    overlay::input(t);
    f(t)
}

/// What names are looked up with, to use without the table.
fn names() -> Arc<Names> {
    with(|t| Arc::clone(&t.names))
}

/// Whether a volume has the cache. What it holds of the files, new ones among them, goes with the
/// descriptors, so the calls then keep the table to the end.
fn cached() -> bool {
    cache::active()
}

/// Runs `f`, which looks names up, without the table. `f` does not come back to the table.
fn apart<T>(f: impl FnOnce(&Names) -> T) -> T {
    looking(|t, _| f(t))
}

/// The same for an `f` that may need the table: it gets the one there is, and without one can
/// take it for a moment.
fn looking<T>(f: impl FnOnce(&Names, Option<&Table>) -> T) -> T {
    if cached() {
        with(|t| f(&t.names, Some(t)))
    } else {
        f(&names(), None)
    }
}

/// Puts what `make` opened in the table. It opens without the table, as in [`apart`].
fn installed(make: impl FnOnce(&Names) -> Result<Fd, i64>) -> i64 {
    if cached() {
        return with(|t| match make(&t.names) {
            Ok(entry) => install(&mut t.fds, entry),
            Err(e) => e,
        });
    }
    match make(&names()) {
        Ok(entry) => put(entry),
        Err(e) => e,
    }
}

fn put(entry: Fd) -> i64 {
    with(|t| install(&mut t.fds, entry))
}

/// A regular file taken out of its descriptor, to be used without the table. The file stays open
/// until this is dropped, whoever closes the descriptor meanwhile, as on Linux.
struct Held {
    what: Regular,
    readable: bool,
    writable: bool,
    append: bool,
    name: String,
    names: Arc<Names>,
}

enum Regular {
    Disk(Arc<Opened>),
    Ram(Node, Arc<Cursor>),
}

/// Runs `f` on the regular file of `fd`, without the table as in [`apart`]. None for anything else.
fn on_file<T>(fd: u64, f: impl FnOnce(&Held) -> T) -> Option<T> {
    let mut f = Some(f);
    let mut run = |h: &Held| f.take().expect("runs once")(h);
    let done = with(|t| {
        let h = Held::of(t.fds.get(fd as usize)?.as_ref()?, &t.names)?;
        Some(if cached() { Ok(run(&h)) } else { Err(h) })
    })?;
    Some(done.unwrap_or_else(|h| run(&h)))
}

impl Held {
    fn of(entry: &Fd, names: &Arc<Names>) -> Option<Held> {
        let (what, readable, writable, append, name) = match entry {
            Fd::File {
                f,
                readable,
                writable,
                append,
                name,
                ..
            } => {
                let what = Regular::Disk(Arc::clone(f));
                (what, readable, writable, append, name)
            }
            Fd::Ram {
                node,
                pos,
                readable,
                writable,
                append,
                name,
                ..
            } => {
                let what = Regular::Ram(Arc::clone(node), Arc::clone(pos));
                (what, readable, writable, append, name)
            }
            _ => return None,
        };
        Some(Held {
            what,
            readable: *readable,
            writable: *writable,
            append: *append,
            name: name.clone(),
            names: Arc::clone(names),
        })
    }

    /// `at`: where, without moving the position. None: at the position.
    fn read(&self, at: Option<u64>, buf: &mut [u8]) -> Result<usize, i64> {
        if !self.readable {
            return Err(-EBADF);
        }
        let n = match &self.what {
            Regular::Disk(f) => {
                cache_drain(&self.name)?;
                let read = match at {
                    Some(off) => f.read_at(off, buf),
                    None => f.read(buf),
                };
                read.map_err(|e| io_errno(&e))?
            }
            Regular::Ram(node, pos) => {
                let n = match at {
                    Some(off) => node.read_checked(off, buf)?,
                    None => {
                        node.prepare(0, false);
                        ram_read(node, pos, buf)?
                    }
                };
                if sized_tmpfs(&self.name).is_some() {
                    return Ok(n);
                }
                n
            }
        };
        disk_read(n);
        Ok(n)
    }

    /// The same for a write. On Linux one with O_APPEND goes to the end, wherever it is asked to.
    fn write(&self, at: Option<u64>, data: &[u8]) -> Result<usize, i64> {
        if !self.writable {
            return Err(-EBADF);
        }
        let place = at.filter(|_| !self.append);
        match &self.what {
            Regular::Disk(f) => {
                disk_gate(f, self.append, at, data.len())?;
                let cached = write_in_cache(f, &self.name, self.append, place, data);
                let wrote = cached.unwrap_or_else(|| match place {
                    Some(off) => f.write_at(off, data),
                    None => f.write(data),
                });
                wrote.map_err(|e| io_errno(&e))
            }
            Regular::Ram(node, pos) => {
                crate::limits::throttle(data.len() as u64, true);
                if let Some(off) = place {
                    return node.write_at(off, data);
                }
                if at.is_some() {
                    return node.append(data).map(|(_, n)| n);
                }
                node.prepare(0, true);
                let mut p = pos.lock().expect("no error");
                let (from, n) = if self.append {
                    node.append(data)?
                } else {
                    (*p, node.write_at(*p, data)?)
                };
                *p = from + n as u64;
                Ok(n)
            }
        }
    }

    fn resize(&self, len: u64) -> Result<(), i64> {
        if !self.writable {
            return Err(-EINVAL);
        }
        let f = match &self.what {
            Regular::Ram(node, _) => return node.set_len(len),
            Regular::Disk(f) => f,
        };
        cache_drain(&self.name)?;
        // The append handle has no access to change the size.
        let r = if self.append {
            self.open_again(OpenOptions::new().write(true))
                .and_then(|f| crate::mm::with_disk_loose(|| f.set_len(len)))
        } else {
            crate::mm::with_disk_loose(|| f.set_len(len))
        };
        r.map_err(|e| io_errno(&e))
    }

    /// The disk file by its name, with what the handle at hand does not allow.
    fn open_again(&self, how: &OpenOptions) -> io::Result<File> {
        how.open(self.host()?)
    }

    fn host(&self) -> io::Result<PathBuf> {
        resolve(&self.names.root, &self.name).map_err(|_| io::ErrorKind::PermissionDenied.into())
    }

    fn flush(&self, data_only: bool) -> Result<(), i64> {
        match &self.what {
            // Without write access Windows does not flush; what there is to write went out through
            // another descriptor.
            Regular::Disk(f) if self.writable => {
                cache_drain(&self.name)?;
                flush(f, data_only).map_err(|e| io_errno(&e))
            }
            Regular::Ram(node, _) if node.remote() != 0 => crate::nfs::client::flush_node(node),
            _ => Ok(()),
        }
    }

    /// `fallocate`: returns the memory of the range with `punch`; otherwise the file reaches its
    /// end, with `grow`.
    fn reserve(&self, punch: bool, grow: bool, off: u64, len: u64) -> Result<(), i64> {
        if !self.writable {
            return Err(-EBADF);
        }
        let end = off.saturating_add(len);
        match &self.what {
            Regular::Ram(node, _) if punch => node.punch(off, len),
            Regular::Ram(node, _) if grow && end > node.size() => node.set_len(end),
            Regular::Ram(..) => Ok(()),
            // On disk NTFS returns the blocks (sparse file); the size does not change.
            Regular::Disk(_) if punch => self
                .host()
                .and_then(|p| crate::mm::with_disk_loose(|| disk::punch(&p, off, len)))
                .map_err(|e| io_errno(&e)),
            Regular::Disk(f) => {
                cache_drain(&self.name)?;
                let size = f.metadata().map_err(|e| io_errno(&e))?.len();
                if grow && end > size {
                    f.set_len(end).map_err(|e| io_errno(&e))?;
                }
                Ok(())
            }
        }
    }

    fn seek(&self, off: i64, whence: u64) -> Result<u64, i64> {
        match &self.what {
            Regular::Disk(f) => {
                let to = match whence {
                    0 => SeekFrom::Start(off.max(0) as u64),
                    1 => SeekFrom::Current(off),
                    2 => {
                        cache_drain(&self.name)?;
                        SeekFrom::End(off)
                    }
                    _ => return Err(-EINVAL),
                };
                f.seek(to).map_err(|_| -EINVAL)
            }
            Regular::Ram(node, pos) => {
                let mut p = pos.lock().expect("no error");
                let base = match whence {
                    0 => 0,
                    1 => *p as i64,
                    2 => node.size() as i64,
                    _ => return Err(-EINVAL),
                };
                *p = u64::try_from(base + off).map_err(|_| -EINVAL)?;
                Ok(*p)
            }
        }
    }

    /// See [`claim`].
    fn claim(&self, len: u64, write: bool) -> Result<Option<u64>, i64> {
        if !(if write { self.writable } else { self.readable }) {
            return Err(-EBADF);
        }
        if write && self.append {
            return Ok(None);
        }
        match &self.what {
            Regular::Disk(f) => {
                cache_drain(&self.name)?;
                f.claim(len, !write).map_err(|e| io_errno(&e))
            }
            Regular::Ram(node, pos) => {
                node.prepare(0, write);
                let mut p = pos.lock().expect("no error");
                let at = *p;
                *p = at.saturating_add(len);
                if !write {
                    *p = (*p).min(node.size()).max(at);
                }
                Ok(at)
            }
        }
        .map(Some)
    }

    /// What a mapping of it maps.
    fn source(&self, shared: bool, writable: bool) -> Result<MapSrc, i64> {
        if !self.readable || (shared && writable && !self.writable) {
            return Err(-EACCES);
        }
        let f = match &self.what {
            Regular::Ram(node, _) => return Ok(MapSrc::Ram(Arc::clone(node))),
            Regular::Disk(f) => f,
        };
        cache_release(&self.name)?;
        // The append handle does not work for a writable section.
        let own = if self.append && self.writable {
            self.open_again(OpenOptions::new().read(true).write(true))
                .map(Opened::new)
        } else {
            f.duplicate()
        };
        own.map(MapSrc::File).map_err(|e| io_errno(&e))
    }

    /// None: its handle does not allow the query, which is left to the name.
    fn stat(&self) -> Result<Option<Stat>, i64> {
        Ok(match &self.what {
            Regular::Disk(f) => {
                cache_drain(&self.name)?;
                disk::stat_handle(f).ok()
            }
            Regular::Ram(node, _) if overlay::eh(node) => Some(overlay::stat(node)),
            Regular::Ram(node, _) => {
                let size = node.size();
                Some(node.meta.stat(size))
            }
        })
    }
}

/// Windows also cuts dots and spaces off the end of a name ("..  " would even be ".."), so
/// those are replaced too.
const TRAILING: &[char] = &['.', ' '];

/// Whether Windows takes the name as it is.
fn plain(name: &str) -> bool {
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_');
    name.bytes().all(plain) && !name.ends_with('.')
}

fn name_host(name: &str) -> String {
    // "." and ".." are not names: they come in the targets of relative links.
    if matches!(name, "." | "..") {
        return name.to_string();
    }
    if plain(name) {
        return name.to_string();
    }
    let last = name.char_indices().next_back().map(|(i, _)| i);
    name.char_indices()
        .map(|(i, c)| {
            if FORBIDDEN.contains(&c) || (Some(i) == last && TRAILING.contains(&c)) {
                char::from_u32(0xF000 + c as u32).unwrap_or(c)
            } else {
                c
            }
        })
        .collect()
}

fn host_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            let low = (c as u32).checked_sub(0xF000).and_then(char::from_u32);
            low.filter(|b| FORBIDDEN.contains(b) || TRAILING.contains(b))
                .unwrap_or(c)
        })
        .collect()
}

/// The mount points of the NFS volumes and what each mounts.
static NFS_SOURCES: std::sync::OnceLock<Vec<(String, String)>> = std::sync::OnceLock::new();

/// The name other containers give the file at `guest` too, if they can see it: in a volume, a
/// bind, or the /dev/shm of a shared IPC namespace. None for what only this container sees.
pub fn shared_name(guest: &str) -> Option<String> {
    let key = norm(guest)?;
    let under = |point: &str| {
        let rest = key.strip_prefix(point)?;
        (rest.is_empty() || rest.starts_with('/')).then(|| rest.to_string())
    };
    if let Some((v, rest)) = volume_of(&key) {
        return Some(format!("{}{rest}", disk_name(&v.host)));
    }
    if let Some((base, rest)) = Space::shared(&key) {
        return Some(format!("v{base:x}{rest}"));
    }
    let nfs = NFS_SOURCES.get().map_or(&[][..], Vec::as_slice);
    if let Some((source, rest)) = nfs.iter().find_map(|(p, s)| Some((s, under(p)?))) {
        return Some(format!("n{source}{rest}"));
    }
    let namespace = crate::ram::common::ipc_namespace()?;
    under("/dev/shm").map(|rest| format!("s{namespace}{rest}"))
}

/// The name of the volume's folder `host` in [`shared_name`].
fn disk_name(host: &std::path::Path) -> String {
    let host = std::path::absolute(host).unwrap_or_else(|_| host.to_path_buf());
    let host = host.to_string_lossy().replace('\\', "/");
    format!("d{}", host.trim_end_matches('/'))
}

/// What tells the file at `guest`, of inode `ino`, apart from any other, the same in every
/// container that sees it: what a FIFO or a socket there meets at.
pub fn identity(guest: &str, ino: u64) -> u64 {
    // Each container mirrors an NFS volume with inodes of its own: the name is what they share.
    match shared_name(guest).filter(|n| n.starts_with('n')) {
        Some(name) => name.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, c| {
            (h ^ u64::from(c)).wrapping_mul(0x0100_0000_01b3)
        }),
        None => ino,
    }
}

static HOST_ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Where an absolute Windows link target is for the guest: inside a volume or the root, its path
/// there; anywhere else, `/mnt/host/<drive>/...` (which does not exist in the container, so the
/// link is broken, as in Docker).
pub fn guest_of_host(target: &str) -> String {
    let fold = |s: &str| {
        let s = s.strip_prefix(r"\\?\").unwrap_or(s);
        s.replace('\\', "/").trim_end_matches('/').to_string()
    };
    let target = fold(target);
    let folders = VOLUMES
        .get()
        .into_iter()
        .flatten()
        .map(|v| (v.host.as_path(), v.guest.as_str()))
        .chain(HOST_ROOT.get().map(|r| (r.as_path(), "")));
    let inside = folders
        .filter_map(|(host, guest)| {
            let host = std::path::absolute(host).ok()?;
            let host = fold(&host.to_string_lossy());
            let head = target.get(..host.len())?;
            let rest = &target[host.len()..];
            (head.eq_ignore_ascii_case(&host) && (rest.is_empty() || rest.starts_with('/')))
                .then(|| (host.len(), format!("{guest}{}", name_in_guest_path(rest))))
        })
        .max_by_key(|(len, _)| *len);
    match inside {
        Some((_, p)) if p.is_empty() => "/".to_string(),
        Some((_, p)) => p,
        None => format!(
            "/mnt/host/{}",
            name_in_guest_path(&target.replacen(':', "", 1))
        ),
    }
}

fn name_in_guest_path(p: &str) -> String {
    p.split('/').map(host_name).collect::<Vec<_>>().join("/")
}

/// Whether the host path behind `guest` goes through a link that Windows would follow by itself.
pub fn crosses_link(root: &Path, guest: &str, follow: bool) -> bool {
    let Some(clean) = norm(guest) else {
        return false;
    };
    let (base, rest) = match volume_of(&clean) {
        Some((v, rest)) => (v.host.clone(), rest),
        None => (root.to_path_buf(), clean.clone()),
    };
    join(PathBuf::new(), &rest).is_ok_and(|rest| crate::hostfs::crosses_link(&base, &rest, follow))
}

/// Whether it is certain that `guest`, an absolute path without "..", has no link in it: then
/// looking for one name at a time would end at the same path. `false` also when only that walk
/// can tell.
fn link_free(t: &Names, guest: &str, follow: bool) -> bool {
    way(t, guest, follow) != Way::Unsure
}

fn way(t: &Names, guest: &str, follow: bool) -> Way {
    if is_proc(guest) || ram_key(t, guest).is_some() {
        return Way::Unsure;
    }
    let Some(clean) = norm(guest) else {
        return Way::Unsure;
    };
    let ask = |base: &Path, rest: &str, follow| {
        join(PathBuf::new(), rest).map_or(Way::Unsure, |r| crate::hostfs::way(base, &r, follow))
    };
    match volume_of(&clean) {
        // The names above the mount point are in the container's layer, or in an outer volume.
        Some((v, rest)) => {
            let above = v.guest.rsplit_once('/').map_or("", |(d, _)| d);
            if ram_link_free(t, above).unwrap_or_else(|| link_free(t, above, true)) {
                ask(&v.host, &rest, follow)
            } else {
                Way::Unsure
            }
        }
        None => ask(&t.root, &clean, follow),
    }
}

/// Whether a ".." may leave the directory `dir`, already without the links of /proc and of the RAM
/// layer, for the name above it: no link on disk leads to it.
fn way_up(t: &Names, dir: &str) -> Way {
    if is_proc(dir) || ram_key(t, dir).is_some() {
        Way::Clear
    } else {
        way(t, dir, true)
    }
}

/// Whether no name of the directory `dir` of the RAM layer is a link. `None`: the layer is not in
/// RAM there, and only the disk can tell.
fn ram_link_free(t: &Names, dir: &str) -> Option<bool> {
    let ends = dir.match_indices('/').map(|(i, _)| i).chain([dir.len()]);
    for end in ends.filter(|&end| end != 0) {
        let key = ram_key(t, &dir[..end])?;
        if t.ram.link(&key).is_some() {
            return Some(false);
        }
    }
    Some(true)
}

/// `dest` plus the names of `rel` (from an archive or an image), as they go to the host disk:
/// never out of `dest`, neither by ".." or separators in a name nor through a link under it.
pub fn host_join(dest: &Path, rel: &str) -> Result<PathBuf, String> {
    let mut out = dest.to_path_buf();
    let mut names = rel
        .split('/')
        .filter(|c| !matches!(*c, "" | "."))
        .peekable();
    while let Some(name) = names.next() {
        if name == ".." {
            return Err(format!("{rel}: the path leaves the destination"));
        }
        out.push(name_host(name));
        if names.peek().is_some() && out.is_symlink() {
            return Err(format!("{}: will not write through a link", out.display()));
        }
    }
    Ok(out)
}

/// Converts a guest path, already free of "..", into a Windows path inside the root.
pub fn resolve(root: &Path, guest: &str) -> Result<PathBuf, i64> {
    let out = match volume_of(guest) {
        Some((v, rest)) => join(v.host.clone(), &rest)?,
        None => join(root.to_path_buf(), guest)?,
    };
    // A new file that exists only in RAM must be on disk before looking at the path.
    overlay::before(&out)?;
    // What the volume cache has not yet written must be on disk before looking at the path.
    if let Err(c) = cache::path_before(&out) {
        return Err(io_errno(&io::Error::from_raw_os_error(c)));
    }
    Ok(out)
}

fn join(out: PathBuf, rest: &str) -> Result<PathBuf, i64> {
    // Written as one text: `PathBuf::push` reads all of it again for each name.
    let mut out = out.into_os_string();
    out.reserve(rest.len() + 1);
    for comp in rest.split('/') {
        match comp {
            "" | "." => {}
            ".." => return Err(-EACCES),
            name => {
                if !matches!(out.as_encoded_bytes().last(), None | Some(b'\\' | b'/')) {
                    out.push("\\");
                }
                if plain(name) {
                    out.push(name);
                } else {
                    out.push(name_host(name));
                }
            }
        }
    }
    Ok(out.into())
}

/// Write cache of the volume containing file `guest`, with its host path.
fn cache_of(guest: &str) -> Option<(&'static Arc<cache::Cache>, PathBuf)> {
    // The cache goes by the names, and what `O_TMPFILE` made has none.
    let unnamed = |name: &str| {
        name.strip_prefix('#')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    if !cache::active() || guest.rsplit('/').next().is_some_and(unnamed) {
        return None;
    }
    let (v, rest) = volume_of(guest)?;
    let c = v.cache.as_ref()?;
    Some((c, join(v.host.clone(), &rest).ok()?))
}

/// Writes through the volume's cache, if the file is on one. `None`: writes directly.
fn write_in_cache(
    f: &Opened,
    guest: &str,
    append: bool,
    off: Option<u64>,
    data: &[u8],
) -> Option<io::Result<usize>> {
    let (c, host) = cache_of(guest)?;
    // It moves the position, in two steps.
    let _turn = match (!append && off.is_none()).then(|| f.turn()) {
        Some(Err(e)) => return Some(Err(e)),
        turn => turn,
    };
    c.write(&host, f, append, off, data).transpose()
}

/// Before looking at the data of file `guest` on disk (read, size, mapping...).
fn cache_drain(guest: &str) -> Result<(), i64> {
    match cache_of(guest) {
        Some((c, host)) => c
            .before_of(&host)
            .map_err(|e| io_errno(&io::Error::from_raw_os_error(e))),
        None => Ok(()),
    }
}

/// The file is about to be mapped: from then on it is written directly, so the mapping sees everything.
fn cache_release(guest: &str) -> Result<(), i64> {
    if let Some((c, host)) = cache_of(guest) {
        c.release(&host);
    }
    Ok(())
}

/// Name of a host file as the guest sees it (undoes the substitution of Windows characters).
pub fn name_in_guest(host: &str) -> String {
    host_name(host)
}

/// Mode (with the type) and, for a symbolic link, the target of a host path. Serves the build.
pub fn host_info(path: &Path) -> io::Result<(u32, Option<String>)> {
    let st = disk::stat(path)?;
    let target = if st.mode & S_IFMT == S_IFLNK {
        Some(disk::read_link(path)?)
    } else {
        None
    };
    Ok((st.mode, target))
}

type Baseline = (std::collections::BTreeSet<String>, (i64, i64));
static BASELINE: Mutex<Option<Baseline>> = Mutex::new(None);

/// Whether `docker diff` speaks of the name.
pub fn shown(c: &str) -> bool {
    !(c == "/" || c == "/dev" || c == "/proc" || c.starts_with("/dev/") || c.starts_with("/proc/"))
}

/// Remembers what the image put in RAM, so `docker diff` can tell what the container changed.
pub fn mark_baseline() {
    let set: std::collections::BTreeSet<String> =
        with(|t| t.ram.paths("/").into_iter().filter(|c| shown(c)).collect());
    *BASELINE.lock().expect("baseline mutex poisoned") = Some((set, {
        let t = meta::Time::now();
        (t.seg, t.nano)
    }));
}

/// When `mark_baseline` was.
pub fn baseline_since() -> Option<(i64, i64)> {
    BASELINE
        .lock()
        .expect("baseline mutex poisoned")
        .as_ref()
        .map(|b| b.1)
}

/// Where the list of the names in RAM is (see `ram::foreign`).
pub fn names_at() -> u64 {
    with(|t| t.ram.at())
}

/// `docker diff`: `A` added, `C` changed, `D` deleted, against what the image brought.
pub fn changes() -> Vec<(char, String)> {
    let Some((base, since)) = BASELINE.lock().expect("baseline mutex poisoned").clone() else {
        return Vec::new();
    };
    let mut now = Vec::new();
    with(|t| {
        for c in t.ram.paths("/") {
            if !shown(&c) {
                continue;
            }
            let Some(e) = t.ram.get(&c) else { continue };
            let no = e.no();
            let st = no.meta.stat(no.size());
            let changed = (st.mtime.seg, st.mtime.nano).max((st.ctime.seg, st.ctime.nano));
            now.push((c, changed));
        }
    });
    diff(&base, since, now.into_iter())
}

/// The list of `changes`: `base` are the names there were at `since`, `now` those there are and
/// when each last changed.
pub fn diff(
    base: &std::collections::BTreeSet<String>,
    since: (i64, i64),
    names: impl Iterator<Item = (String, (i64, i64))>,
) -> Vec<(char, String)> {
    let mut out: Vec<(char, String)> = Vec::new();
    let mut now = std::collections::BTreeSet::new();
    for (c, changed) in names {
        now.insert(c.clone());
        if !base.contains(&c) {
            out.push(('A', c));
        } else if changed > since {
            out.push(('C', c));
        }
    }
    for c in base.iter().filter(|c| !now.contains(*c)) {
        out.push(('D', c.clone()));
    }
    // A parent of something added or deleted shows up as changed, as Docker lists it.
    let extra: Vec<String> = out
        .iter()
        .filter_map(|(_, p)| p.rsplit_once('/').map(|(d, _)| d.to_string()))
        .filter(|d| !d.is_empty() && base.contains(d) && now.contains(d))
        .filter(|d| !out.iter().any(|(_, p)| p == d))
        .collect();
    for d in extra {
        if !out.iter().any(|(_, p)| *p == d) {
            out.push(('C', d));
        }
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out
}

/// The names of the entire RAM layer (except /dev and /proc), so `build` keeps what a `RUN` did.
pub fn all_names() -> Vec<String> {
    with(|t| t.ram.paths("/").into_iter().filter(|c| shown(c)).collect())
}

/// An entry of the container's own filesystem taken out bit by bit: a file is not copied whole.
/// Between two reads nothing of it is open here, so a `fork` in the middle inherits nothing.
pub struct Taken {
    /// What it is, with no content if it is a file.
    pub node: crate::image::Node,
    /// The bytes it had when it was taken: `read` gives this many, whatever happens to it.
    pub size: u64,
    /// The file (0 = not a file), kept as one on its way in a socket is.
    file: u64,
    at: u64,
}

/// The entry at `path`, if it is still there.
pub fn take(path: &str) -> Option<Taken> {
    with(|t| {
        let e = t.ram.get(path)?;
        let no = e.no();
        let st = no.meta.stat(no.size());
        let (size, file, data) = match &e {
            RamEntry::File(n) => (n.size(), n.in_flight(), Vec::new()),
            RamEntry::Link(_, target) => (0, 0, target.clone().into_bytes()),
            RamEntry::Dir(_) => (0, 0, Vec::new()),
        };
        Some(Taken {
            node: crate::image::Node {
                path: path.to_string(),
                mode: st.mode,
                uid: st.uid,
                gid: st.gid,
                data: data.into(),
            },
            size,
            file,
            at: 0,
        })
    })
}

impl io::Read for Taken {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = (self.size - self.at).min(buf.len() as u64) as usize;
        if n > 0 {
            let read = RamNode::safe(self.file).read_at(self.at, &mut buf[..n]);
            // Cut short in the meantime: zeros.
            buf[read..n].fill(0);
            self.at += n as u64;
        }
        Ok(n)
    }
}

impl Drop for Taken {
    fn drop(&mut self) {
        if self.file != 0 {
            RamNode::release_in_flight(self.file);
        }
    }
}

/// What the container changed against its image: the `docker diff` list without the entries
/// `skip` refuses. With the content of the added and changed ones, this is the writable layer.
pub fn layer_changes(skip: &dyn Fn(&str) -> bool) -> Vec<(char, String)> {
    changes().into_iter().filter(|(_, p)| !skip(p)).collect()
}

/// A number that changes whenever the writable layer does (paths, sizes and times).
pub fn changes_signature(skip: &dyn Fn(&str) -> bool) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let list = layer_changes(skip);
    with(|t| {
        for (k, p) in &list {
            (k, p).hash(&mut h);
            if let Some(e) = t.ram.get(p) {
                let no = e.no();
                let st = no.meta.stat(no.size());
                (st.size, st.mtime.seg, st.mtime.nano, st.mode).hash(&mut h);
            }
        }
    });
    h.finish()
}

/// Applies a writable layer saved before on top of the image: the deleted entries go away, the
/// added and changed ones come back. The parents come first, as the list is sorted.
pub fn import_changes(list: &[(char, String)], nodes: &BTreeMap<String, crate::image::Node>) {
    with(|t| {
        for (k, p) in list {
            if *k != 'D' {
                continue;
            }
            let prefix = format!("{p}/");
            for q in t.ram.paths(p) {
                if q == *p || q.starts_with(&prefix) {
                    t.ram.remove(&q);
                }
            }
        }
    });
    for (k, p) in list {
        if *k == 'D' {
            continue;
        }
        if let Some(n) = nodes.get(p) {
            let target = (n.mode & S_IFMT == S_IFLNK).then(|| String::from_utf8_lossy(&n.data));
            let _ = seed(p, n.mode, n.uid, n.gid, &n.data, target.as_deref());
        }
    }
}

/// A regular file of the image whose bytes stay mapped: nothing is copied until it changes.
pub fn seed_mapped(
    path: &str,
    mode: u32,
    uid: u32,
    gid: u32,
    data: &'static [u8],
) -> Result<(), String> {
    seed(path, mode, uid, gid, &[], None)?;
    // /dev/shm is shared with other containers, which do not have this image mapped.
    match own_file(path) {
        Some(no) if !path.starts_with("/dev/") => no.set_image(data),
        Some(no) => drop(
            no.write_at(0, data)
                .map_err(|e| format!("{path}: errno {}", -e))?,
        ),
        None => {}
    }
    Ok(())
}

/// Puts an entry in the RAM namespace (the image layer). The parents already exist.
pub fn seed(
    path: &str,
    mode: u32,
    uid: u32,
    gid: u32,
    data: &[u8],
    target: Option<&str>,
) -> Result<(), String> {
    let key = norm(path).ok_or_else(|| format!("invalid path in image: {path}"))?;
    let failed = |e: i64| format!("{path}: errno {}", -e);
    let no = RamNode::with_mode(mode).map_err(failed)?;
    no.define_cached(crate::ram::on_disk(&key));
    no.meta.change(|a| {
        a.uid = uid;
        a.gid = gid;
    });
    let input = match mode & S_IFMT {
        S_IFDIR => RamEntry::Dir(no),
        S_IFLNK => {
            let target = target.unwrap_or("");
            no.define_target(target).map_err(failed)?;
            RamEntry::Link(no, target.to_string())
        }
        _ => {
            if !data.is_empty() {
                no.write_at(0, data).map_err(failed)?;
            }
            RamEntry::File(no)
        }
    };
    with(|t| t.ram.insert(key, input)).map_err(failed)
}

/// Whether the container's filesystem has something at `path` itself (a link is not followed).
pub fn present(path: &str) -> bool {
    with(|t| ram_key(t, path).is_none_or(|key| t.ram.get(&key).is_some()))
}

/// The file at `path` of the container's own filesystem, unless a volume took its place.
fn own_file(path: &str) -> Option<std::sync::Arc<RamNode>> {
    with(|t| {
        let key = ram_key(t, path)?;
        match t.ram.get(&key) {
            Some(RamEntry::File(no)) => Some(no.clone()),
            _ => None,
        }
    })
}

pub fn contents_of(path: &str) -> Option<Vec<u8>> {
    let no = own_file(path)?;
    let mut data = vec![0; no.size() as usize];
    let n = no.read_at(0, &mut data);
    data.truncate(n);
    Some(data)
}

/// Rewrites a file in place (open descriptors see the new contents).
pub fn replace_contents(path: &str, data: &[u8]) {
    if let Some(no) = own_file(path) {
        let _ = no.set_len(0).and_then(|()| no.write_at(0, data));
    }
}

/// Puts a file of the container runtime over the image's (not over a volume).
pub fn mount_file(path: &str, data: &[u8]) -> Result<(), String> {
    if with(|t| ram_key(t, path).is_none()) {
        return Ok(());
    }
    seed(path, S_IFREG | 0o644, 0, 0, data, None)
}

fn io_errno(e: &io::Error) -> i64 {
    // Windows codes that `ErrorKind` does not separate.
    let code = match e.raw_os_error() {
        Some(17) => Some(EXDEV),
        Some(32 | 33 | 1224) => Some(EBUSY),
        Some(39 | 112) => Some(ENOSPC),
        Some(123) => Some(ENOENT),
        Some(145) => Some(ENOTEMPTY),
        Some(206) => Some(ENAMETOOLONG),
        Some(267) => Some(ENOTDIR),
        // Reparse point that Windows does not follow (symbolic link in the middle of the path).
        Some(1920 | 1921) => Some(ELOOP),
        Some(1314) => Some(EPERM),
        _ => None,
    };
    -code.unwrap_or(match e.kind() {
        io::ErrorKind::NotFound => ENOENT,
        io::ErrorKind::PermissionDenied => EACCES,
        io::ErrorKind::AlreadyExists => EEXIST,
        io::ErrorKind::Unsupported => EOPNOTSUPP,
        _ => EINVAL,
    })
}

/// true if the guest path is in /proc (virtual).
fn is_proc(guest: &str) -> bool {
    // Asked of every name of every path.
    if !guest.starts_with("/proc") && !guest.starts_with("/sys/") {
        return false;
    }
    guest == "/proc"
        || guest.starts_with("/proc/")
        || guest == "/sys/devices/system/cpu"
        || guest.starts_with("/sys/devices/system/cpu/")
        || guest == "/sys/class/net"
        || guest.starts_with("/sys/class/net/")
        || (crate::input::enabled()
            && ["input", "leds", "power_supply"].iter().any(|class| {
                guest
                    .strip_prefix("/sys/class/")
                    .and_then(|r| r.strip_prefix(class))
                    .is_some_and(|r| r.is_empty() || r.starts_with('/'))
            }))
        || (crate::audio::alsa::enabled()
            && (guest == "/sys/class/sound" || guest.starts_with("/sys/class/sound/")))
        || guest == "/sys/fs/cgroup"
        || guest.starts_with("/sys/fs/cgroup/")
}

/// Stable identity of a file (st_ino): FNV-1a hash of the host path, never zero.
/// musl compares st_dev/st_ino so as not to load the same library twice.
pub fn ident(path: &Path) -> u64 {
    let s = path.to_string_lossy().to_lowercase();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h | 1
}

/// Metadata of /dev and the simulated devices.
fn dev_stat(guest: &str) -> Option<Stat> {
    if guest == "/dev" {
        return Some(Stat::simple(S_IFDIR | 0o755, 4096, ident(Path::new(guest))));
    }
    let name = guest.strip_prefix("/dev/")?;
    if guest == "/dev/pts" {
        return Some(Stat::simple(S_IFDIR | 0o755, 0, ident(Path::new(guest))));
    }
    if matches!(name, "ptmx" | "pts/ptmx") {
        return Some(pty_stat(0, true));
    }
    if let Some(n) = name.strip_prefix("pts/") {
        let n = n.parse().ok().filter(|&n| pty::exists(n))?;
        return Some(pty_stat(n, false));
    }
    if let Some(node) = crate::audio::alsa::node(guest) {
        return Some(sound_stat(guest, node.rdev()));
    }
    let rdev = match name {
        _ if name.starts_with("input/") => input_rdev(crate::input::device(guest)?),
        // Without a terminal it is there, but opening it answers ENXIO.
        "tty" => 5 << 8,
        _ => devices().find(|d| d.0 == name)?.2,
    };
    let mut s = Stat::simple(S_IFCHR | 0o666, 0, ident(Path::new(guest)));
    s.rdev = rdev;
    Some(s)
}

/// A device of the sound card (major 116), for its owner and group.
fn sound_stat(path: &str, rdev: u64) -> Stat {
    let mut s = Stat::simple(S_IFCHR | 0o660, 0, ident(Path::new(path)));
    s.gid = crate::audio::alsa::GROUP;
    s.rdev = rdev;
    s
}

/// Character device 13:n, the number of a node of `/dev/input`.
fn input_rdev(node: crate::input::Node) -> u64 {
    u64::from(13 << 8 | node.minor())
}

/// What the folder `guest` of /dev has. `None`: it is none.
fn device_folder(guest: &str) -> Option<Vec<Listed>> {
    let mut entries = points();
    if guest == "/dev/pts" {
        entries.push(("ptmx".to_string(), DT_CHR));
        for n in pty::numbers() {
            entries.push((n.to_string(), DT_CHR));
        }
    } else if guest == "/dev/input" && crate::input::enabled() {
        entries.extend(crate::input::nodes().iter().map(|n| (n.name(), DT_CHR)));
    } else if guest == "/dev/snd" && crate::audio::alsa::enabled() {
        let nodes = crate::audio::alsa::nodes();
        entries.extend(nodes.map(|n| (n.name().to_string(), DT_CHR)));
    } else if guest == "/dev" {
        let mut names: BTreeMap<String, u8> =
            devices().map(|d| (d.0.to_string(), DT_CHR)).collect();
        names.insert("tty".to_string(), DT_CHR);
        names.insert("ptmx".to_string(), DT_CHR);
        names.insert("pts".to_string(), DT_DIR);
        // What the container has in /dev besides the devices: shm and the links.
        apart(|t| {
            for p in t.ram.paths("/dev/") {
                let name = &p["/dev/".len()..];
                if !name.contains('/') {
                    let kind = match t.ram.get(&p) {
                        Some(RamEntry::Dir(_)) => DT_DIR,
                        Some(RamEntry::Link(..)) => DT_LNK,
                        _ => DT_REG,
                    };
                    names.insert(name.to_string(), kind);
                }
            }
        });
        entries.extend(names);
    } else {
        return None;
    }
    Some(listed(entries))
}

fn open_device(guest: &str, flags: u64) -> Option<i64> {
    let changes = follow::changes();
    let input = if let Some(entries) = device_folder(guest) {
        if flags & O_ACCMODE != 0 {
            return Some(-EISDIR);
        }
        let read = Some(Seen::after(changes));
        match folder(guest.to_string(), entries, read, follow::Anchor::default()) {
            Ok(f) => f,
            Err(e) => return Some(e),
        }
    } else if let Some(n) = crate::audio::alsa::node(guest) {
        return Some(crate::audio::alsa::open(n, flags));
    } else if let Some(n) = crate::input::device(guest) {
        return Some(crate::input::open(n, flags));
    } else {
        let name = guest.strip_prefix("/dev/")?;
        match name {
            "stdin" => return Some(dup(0, 0)),
            "stdout" => return Some(dup(1, 0)),
            "stderr" => return Some(dup(2, 0)),
            "tty" => return Some(-ENXIO),
            _ => {}
        }
        let &(_, dev, _) = devices().find(|d| d.0 == name)?;
        if flags & O_DIRECTORY != 0 {
            return Some(-ENOTDIR);
        }
        Fd::Dev {
            dev,
            name: guest.to_string(),
        }
    };
    Some(put(input))
}

pub fn is_dxg(fd: u64) -> bool {
    with_fd(fd, |e| matches!(e, Fd::Dev { dev: Dev::Dxg, .. })).unwrap_or(false)
}

/// true if `fd` is /dev/zero (its mmap is anonymous memory).
pub fn is_zero(fd: u64) -> bool {
    with_fd(fd, |e| matches!(e, Fd::Dev { dev: Dev::Zero, .. })).unwrap_or(false)
}

/// open with the default creation mode (0666).
pub fn open(guest: &str, flags: u64) -> i64 {
    open_mode(guest, flags, 0o666)
}

/// openat(dirfd, path, flags, mode).
pub fn open_at(dirfd: u64, path: &str, flags: u64, mode: u32) -> i64 {
    // O_PATH takes no other flag: nothing is created, truncated or read.
    let flags = if flags & O_PATH != 0 {
        flags & (O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
    } else {
        flags
    };
    // Linux creates no file under a name that ends in "/".
    if flags & O_CREAT != 0 && path.ends_with('/') {
        return -EISDIR;
    }
    let exclusive = flags & O_CREAT != 0 && flags & O_EXCL != 0;
    let follow = flags & O_NOFOLLOW == 0 && !exclusive || path.ends_with('/');
    let fd = ops::with_path(dirfd, path, follow, |g| match open_mode(g, flags, mode) {
        r if r < 0 => Err(r),
        r => Ok(r),
    })
    .unwrap_or_else(|e| e);
    if fd >= 0 && flags & O_CLOEXEC != 0 {
        mark_cloexec(fd as u64, true);
    }
    fd
}

/// open of an already-resolved absolute path: file, directory (read-only), device or
/// /proc file.
fn open_mode(guest: &str, flags: u64, mode: u32) -> i64 {
    // Linux reports no IN_OPEN for an O_PATH open.
    if !inotify::active() || flags & O_PATH != 0 {
        return open_path(guest, flags, mode);
    }
    let existed = flags & O_CREAT == 0 || ops::stat_guest(guest).is_ok();
    let plan = (!existed).then(|| inotify::plan(&[(guest, inotify::CREATED)]));
    let r = open_path(guest, flags, mode);
    if r >= 0 {
        if !existed {
            inotify::event(inotify::IN_CREATE, guest, false);
        }
        watch_fd(r as u64, inotify::IN_OPEN);
    }
    drop(plan);
    r
}

fn open_path(guest: &str, flags: u64, mode: u32) -> i64 {
    let r = open_kind(guest, flags, mode);
    if flags & O_PATH != 0 && r >= 0 {
        without_access(r as u64, flags & (O_PATH | O_DIRECTORY | O_NOFOLLOW));
    }
    r
}

/// Takes from a new descriptor the access that O_PATH does not give.
fn without_access(fd: u64, flags: u64) {
    let _ = with_fd(fd, |entry| match entry {
        Fd::File {
            mark,
            readable,
            writable,
            append,
            ..
        }
        | Fd::Ram {
            mark,
            readable,
            writable,
            append,
            ..
        } => {
            (*readable, *writable, *append) = (false, false, false);
            mark.set_path(flags);
        }
        Fd::Dir { mark, .. } => mark.set_path(flags),
        // A /proc file: its name is all the descriptor keeps.
        Fd::Mem { name, .. } if is_proc(name) => {
            let name = std::mem::take(name);
            let cred = crate::cred::stamp();
            let anchor = follow::Anchor::default();
            *entry = Fd::Path {
                name,
                flags,
                cred,
                anchor,
            };
        }
        _ => {}
    });
}

/// Whether `e` was opened with O_PATH.
/// The credentials `e` was opened with, for what a name can be given to.
fn opened_with(e: &Fd) -> Option<u64> {
    match e {
        Fd::Path { cred, .. } => Some(*cred),
        e => description(e).map(locks::Mark::cred),
    }
}

fn path_fd(e: &Fd) -> bool {
    matches!(e, Fd::Path { .. }) || description(e).is_some_and(locks::Mark::path)
}

/// Whether `fd` was opened with O_PATH, which the calls on the file itself refuse with EBADF.
pub fn is_path(fd: u64) -> bool {
    with_fd(fd, |e| path_fd(e)) == Ok(true)
}

fn open_kind(guest: &str, flags: u64, mode: u32) -> i64 {
    if (flags & O_ACCMODE != 0 || flags & (O_CREAT | O_TRUNC) != 0) && volume_ro(guest) {
        return -EROFS;
    }
    if is_proc(guest) {
        return open_proc(guest, flags);
    }
    if flags & O_TMPFILE == O_TMPFILE
        && let Some(r) = open_unnamed(guest, flags, mode)
    {
        return r;
    }
    if flags & O_PATH != 0
        && let Some(r) = open_path_only(guest, flags)
    {
        return r;
    }
    if let Some(r) = open_pty(guest, flags) {
        return r;
    }
    if let Some(r) = open_device(guest, flags) {
        return r;
    }
    if flags & (O_CREAT | O_EXCL | O_PATH) == O_CREAT
        && let Err(e) = crate::cred::sticky_open(guest)
    {
        return e;
    }
    if flags & O_PATH == 0
        && !crate::cred::root()
        && let Err(e) = crate::cred::open(guest, flags, || ops::stat_guest(guest).ok())
    {
        return e;
    }
    // A FIFO waits for the other end once it is in the table.
    let mut fifo = None;
    let r = installed(|t| {
        let perm = mode & 0o7777 & !t.umask;
        if let Some(key) = ram_key(t, guest) {
            return open_ram(t, &key, flags, perm, &mut fifo);
        }
        // A synchronous file goes straight to disk: it is neither born in the RAM layer nor cached
        // (`resolve` writes out what is already pending).
        let sync = flags & O_DSYNC != 0 && flags & O_ACCMODE != 0;
        if !sync && let Some(r) = overlay::open(guest, flags, perm) {
            return r;
        }
        let path = resolve(&t.root, guest)?;
        // The native Windows link would be followed by the open; Linux refuses with ELOOP.
        if flags & O_NOFOLLOW != 0 && disk::stat(&path).is_ok_and(|s| s.mode & S_IFMT == S_IFLNK) {
            return Err(-ELOOP);
        }
        if sync {
            cache_release(guest)?;
        }
        match ops::unless_replaced(&path, || open_disk(&path, flags, perm)) {
            Ok(f) => {
                let acc = flags & O_ACCMODE;
                // A write-only handle does not allow reading attributes: then query by path.
                let st = disk::stat_handle(&f).or_else(|_| disk::stat(&path));
                if st.as_ref().is_ok_and(|st| st.is_dir()) {
                    return open_folder(t, guest, flags, &path, Some(&f));
                }
                if flags & O_DIRECTORY != 0 {
                    return Err(-ENOTDIR);
                }
                if let Ok(st) = st
                    && st.mode & S_IFMT == S_IFIFO
                {
                    drop(f);
                    return open_fifo(st.ino, None, guest, flags, &mut fifo);
                }
                Ok(Fd::File {
                    mark: locks::Mark::disk(&f),
                    f: Opened::new(f),
                    name: name_guest(guest),
                    append: flags & O_APPEND != 0,
                    readable: acc != O_WRONLY,
                    writable: acc != 0,
                })
            }
            // To write, a directory does not open on Windows: is_dir is only queried after the
            // failure, to avoid paying an extra stat on every regular-file open.
            Err(e) if e.kind() != io::ErrorKind::NotFound && crate::hostfs::is_dir(&path) => {
                open_folder(t, guest, flags, &path, None)
            }
            Err(e) => Err(io_errno(&e)),
        }
    });
    if let Some((o, gens)) = fifo
        && r >= 0
        && let Err(e) = o.wait_rendezvous(gens)
    {
        close(r as u64);
        return e;
    }
    match etc::generated(guest) {
        Some(data) if r == -crate::sys::errno::ENOENT && flags & O_ACCMODE == 0 => {
            put_generated(data, name_guest(guest))
        }
        _ => r,
    }
}

/// A descriptor of the directory `guest`, at `path` on disk; `open`: its handle, if it opened to
/// read.
fn open_folder(
    t: &Names,
    guest: &str,
    flags: u64,
    path: &Path,
    open: Option<&File>,
) -> Result<Fd, i64> {
    if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
        return Err(-EEXIST);
    }
    if flags & O_ACCMODE != 0 || flags & O_CREAT != 0 {
        return Err(-EISDIR);
    }
    let name = name_guest(guest);
    let anchor = follow::Anchor::found(t, &name)?;
    let read = Seen {
        time: disk::listing_time(path),
        ..Seen::after(follow::changes())
    };
    let entries = list_dir(t, guest, path, open).map_err(|e| io_errno(&e))?;
    folder(name, entries, Some(read), anchor)
}

/// O_TMPFILE: a file no name leads to, gone with its last descriptor unless `linkat` names it.
/// None on an NFS server: the directory is then refused as one, as by a filesystem that lacks it.
fn open_unnamed(guest: &str, flags: u64, mode: u32) -> Option<i64> {
    let acc = flags & O_ACCMODE;
    if acc == 0 || flags & O_CREAT != 0 {
        return Some(-EINVAL);
    }
    let in_memory = apart(|t| ram_key(t, guest));
    if in_memory
        .as_deref()
        .is_some_and(crate::nfs::client::is_remote)
    {
        return None;
    }
    let inside = |key: &str, name: &str| format!("{}/{name}", key.trim_end_matches('/'));
    let made = ops::stat_guest(guest).and_then(|s| match s.mode & S_IFMT {
        S_IFDIR => crate::cred::folder(&inside(guest, "#")),
        // Only seen now: it is followed on the second attempt.
        S_IFLNK => Err(-ELOOP),
        _ => Err(-ENOTDIR),
    });
    if let Err(e) = made {
        return Some(e);
    }
    Some(installed(|t| {
        if in_memory.is_none() {
            return open_unnamed_disk(t, guest, flags, mode & 0o7777 & !t.umask);
        }
        let key = ram_key(t, guest).ok_or(-ENOENT)?;
        let _step = ops::step(t, &key)?;
        t.ram.look(&key).ok_or(-ENOENT)?;
        let node = t
            .ram
            .node(&inside(&key, "#"), S_IFREG | mode & 0o7777 & !t.umask)?;
        node.meta.change(|a| a.nlink = 0);
        node.define_unnamed(flags & O_EXCL == 0);
        Ok(Fd::Ram {
            mark: locks::Mark::ram(node.meta.ino),
            pos: node.cursor()?,
            readable: acc != O_WRONLY,
            writable: true,
            append: flags & O_APPEND != 0,
            name: inside(&key, &format!("#{}", node.meta.ino)),
            node,
        })
    }))
}

/// The same on disk. Windows has no file without a name: it is one at the top of the volume that
/// the guest is not shown, which Windows itself removes once nobody has it open, however the
/// processes ended.
fn open_unnamed_disk(t: &Names, guest: &str, flags: u64, perm: u32) -> Result<Fd, i64> {
    let error = |e: io::Error| io_errno(&e);
    resolve(&t.root, guest)?;
    let what = disk::Use::Write {
        read: flags & O_ACCMODE != O_WRONLY,
        append: flags & O_APPEND != 0,
    };
    let through = if flags & O_DSYNC != 0 {
        FILE_FLAG_WRITE_THROUGH
    } else {
        0
    };
    let place = disk::unnamed_place(&top_of(t, guest).0, flags & O_EXCL == 0);
    let f = disk::create_unnamed(&place, &what, through).map_err(error)?;
    let (uid, gid) = (crate::cred::fsuid(), crate::cred::fsgid());
    disk::write_attributes(&place, &f, S_IFREG | perm, uid, gid).map_err(error)?;
    let ino = disk::stat_handle(&f).map_err(error)?.ino;
    Ok(Fd::File {
        mark: locks::Mark::disk(&f),
        f: Opened::new(f),
        name: format!("{}/#{ino}", name_guest(guest).trim_end_matches('/')),
        append: flags & O_APPEND != 0,
        readable: flags & O_ACCMODE != O_WRONLY,
        writable: true,
    })
}

/// O_PATH: needs no permission on the file itself. None for a file or a directory, which open as
/// usual.
fn open_path_only(guest: &str, flags: u64) -> Option<i64> {
    let kind = match ops::stat_guest(guest) {
        Ok(s) => s.mode & S_IFMT,
        Err(e) => return Some(e),
    };
    match kind {
        S_IFDIR => None,
        // Only met with O_NOFOLLOW; otherwise the link is followed on the second attempt.
        S_IFLNK if flags & O_NOFOLLOW == 0 => Some(-ELOOP),
        _ if flags & O_DIRECTORY != 0 => Some(-ENOTDIR),
        S_IFREG => None,
        _ => {
            let name = name_guest(guest);
            let flags = flags & (O_PATH | O_DIRECTORY | O_NOFOLLOW);
            let cred = crate::cred::stamp();
            Some(installed(|t| {
                let anchor = follow::Anchor::of(t, &name);
                Ok(Fd::Path {
                    name,
                    flags,
                    cred,
                    anchor,
                })
            }))
        }
    }
}

/// Guest path behind an O_PATH descriptor of kind `Fd::Path`.
pub fn path_only(fd: u64) -> Option<String> {
    follow::settle_fd(fd);
    with(|t| match t.fds.get(fd as usize) {
        Some(Some(Fd::Path { name, .. })) => Some(name.clone()),
        _ => None,
    })
}

/// The last `O_CREAT` found no file: whoever creates one file usually creates the next, and
/// asking first is then a wasted lookup.
static CREATING: AtomicBool = AtomicBool::new(false);

/// Opens a disk file; what gets created receives the requested mode.
fn open_disk(path: &Path, flags: u64, perm: u32) -> io::Result<File> {
    // Between a creation that finds the name taken and the open that then finds nothing, another
    // process removed the file: it is to be created again.
    let (mut tries, mut there) = (0, None);
    loop {
        let mut taken = false;
        match open_disk_once(path, flags, perm, &mut taken) {
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    && tries < 100
                    && crate::hostfs::recover_missing(path) =>
            {
                tries += 1;
            }
            Err(e) if taken && e.kind() == io::ErrorKind::NotFound && tries < 100 => tries += 1,
            // Windows refuses everything of a file from its removal to the end of the call that
            // removes it. What is there afterwards may be another file: the refusal is its own
            // only if it was there before too.
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied && tries < 100 => {
                match disk::stat(path) {
                    Ok(_) if flags & O_CREAT != 0 && flags & O_EXCL != 0 => {
                        return Err(io::ErrorKind::AlreadyExists.into());
                    }
                    Ok(s) if s.is_dir() || there == Some(s.ino) => return Err(e),
                    Ok(s) => {
                        there = Some(s.ino);
                        tries += 1;
                    }
                    Err(_) => {
                        tries += 2;
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                }
            }
            r => return r,
        }
    }
}

fn open_disk_once(path: &Path, flags: u64, perm: u32, taken: &mut bool) -> io::Result<File> {
    // A file that is already there takes one open; creating first would make it two. A failed open
    // costs as much as one, so a name that is not there goes straight to the creation.
    if flags & O_CREAT != 0 {
        if flags & O_EXCL == 0
            && !crate::hostfs::found_absent()
            && !CREATING.load(Ordering::Relaxed)
            && !disk::missing(path)
        {
            match open_existing(path, flags) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                r => return r,
            }
        }
        let creation = permissions::Creation::start();
        let acc = flags & O_ACCMODE;
        let what = match acc {
            0 => disk::Use::Read,
            acc => disk::Use::Write {
                read: acc != O_WRONLY,
                append: flags & O_APPEND != 0,
            },
        };
        let through = if acc != 0 && flags & O_DSYNC != 0 {
            FILE_FLAG_WRITE_THROUGH
        } else {
            0
        };
        let made = disk::create_new_to(path, &what, through);
        CREATING.store(made.is_ok(), Ordering::Relaxed);
        if made.is_ok() {
            creation.named();
        }
        match made {
            Ok(f) => {
                let _ = if crate::cred::makes_roots() {
                    disk::write_mode(path, &f, S_IFREG | perm)
                } else {
                    disk::write_attributes(
                        path,
                        &f,
                        S_IFREG | perm,
                        crate::cred::fsuid(),
                        crate::cred::fsgid(),
                    )
                };
                return Ok(f);
            }
            // Someone else created it in between.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && flags & O_EXCL == 0 => {
                *taken = true;
            }
            Err(e) => return Err(e),
        }
    }
    open_existing(path, flags)
}

fn open_existing(path: &Path, flags: u64) -> io::Result<File> {
    let acc = flags & O_ACCMODE;
    if acc != 0 && flags & O_TRUNC != 0 && flags & O_APPEND != 0 {
        // The standard library does not accept append with truncate in a single open.
        crate::mm::with_disk_loose(|| OpenOptions::new().write(true).truncate(true).open(path))?;
    }
    let mut o = OpenOptions::new();
    o.read(acc != O_WRONLY);
    if acc == 0 {
        // A directory opens too, in the same call. Without this Windows refuses it as it does a
        // file with other permissions, and in a container the broker would be asked about each.
        o.custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    } else {
        if flags & O_DSYNC != 0 {
            o.custom_flags(FILE_FLAG_WRITE_THROUGH);
        }
        if flags & O_APPEND != 0 {
            o.append(true);
        } else {
            o.write(true).truncate(flags & O_TRUNC != 0);
        }
    }
    crate::mm::with_disk_loose(|| o.open(path))
}

/// A FIFO descriptor; the caller waits for the other end once it is in the table.
fn open_fifo(
    key: u64,
    no: Option<Node>,
    name: &str,
    flags: u64,
    wait: &mut Option<(Arc<Object>, [u64; 2])>,
) -> Result<Fd, i64> {
    let (o, gens) = Object::fifo(
        key,
        no,
        name.to_string(),
        flags & O_ACCMODE,
        flags & O_NONBLOCK != 0,
    )?;
    *wait = Some((Arc::clone(&o), gens));
    Ok(Fd::Object(o))
}

/// Creates the file of a RAM path that had none; EEXIST if another process was first.
/// On a server the look and the creation are not one step.
fn create_ram(t: &Names, key: &str, flags: u64, perm: u32) -> Result<Arc<RamNode>, i64> {
    ops::require_parent(t, key)?;
    if flags & O_CREAT == 0 {
        return Err(-ENOENT);
    }
    if crate::nfs::client::is_remote(key) {
        let made = crate::nfs::client::create(key, S_IFREG | perm, "");
        return match (made, t.ram.get(key)) {
            (Err(e), _) if e != -EEXIST || flags & O_EXCL != 0 => Err(e),
            (_, Some(RamEntry::File(n))) => Ok(n),
            _ => Err(-EIO),
        };
    }
    let n = t.ram.node(key, S_IFREG | perm)?;
    t.ram.add(key.to_string(), RamEntry::File(Arc::clone(&n)))?;
    Ok(n)
}

/// Open of a RAM path (see `ram_key`).
fn open_ram(
    t: &Names,
    key: &str,
    flags: u64,
    perm: u32,
    fifo: &mut Option<(Arc<Object>, [u64; 2])>,
) -> Result<Fd, i64> {
    let acc = flags & O_ACCMODE;
    let writing = acc != 0;
    let step = ops::step(t, key)?;
    let (mut found, mut made) = (t.ram.get(key), None);
    while found.is_none() && made.is_none() {
        match create_ram(t, key, flags, perm) {
            Ok(n) => made = Some(n),
            // Another process created it in between.
            Err(e) if e == -EEXIST && flags & O_EXCL == 0 => found = t.ram.get(key),
            Err(e) => return Err(e),
        }
    }
    let node = match found {
        Some(e) => {
            if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
                return Err(-EEXIST);
            }
            match e {
                RamEntry::Link(..) => return Err(-ELOOP),
                RamEntry::Dir(_) => {
                    if writing || flags & O_CREAT != 0 {
                        return Err(-EISDIR);
                    }
                    let changes = follow::changes();
                    let entries = ram_list(t, key);
                    let anchor = follow::Anchor::of(t, key);
                    let read = Seen::after(changes);
                    return folder(key.to_string(), entries, Some(read), anchor);
                }
                RamEntry::File(n) => n,
            }
        }
        None => made.expect("one of the two"),
    };
    // From here on it is the file, whatever becomes of the name.
    drop(step);
    if flags & O_DIRECTORY != 0 {
        return Err(-ENOTDIR);
    }
    if node.meta.stat(0).mode & S_IFMT == S_IFIFO {
        let id = identity(key, node.meta.ino);
        return open_fifo(id, Some(Arc::clone(&node)), key, flags, fifo);
    }
    if writing && flags & O_TRUNC != 0 {
        node.set_len(0)?;
    }
    Ok(Fd::Ram {
        mark: locks::Mark::ram(node.meta.ino),
        pos: node.cursor()?,
        node,
        readable: acc != O_WRONLY,
        writable: writing,
        append: flags & O_APPEND != 0,
        name: key.to_string(),
    })
}

/// Reads from a RAM file starting at `*pos` and advances the cursor.
fn ram_read(node: &Node, pos: &Cursor, buf: &mut [u8]) -> Result<usize, i64> {
    let mut p = pos.lock().expect("no error");
    let n = node.read_checked(*p, buf)?;
    *p += n as u64;
    Ok(n)
}

/// Lists a disk directory with "." and ".." first (like Linux), then by name. The
/// virtual mount points appear even if they do not exist on disk.
fn list_dir(t: &Names, guest: &str, path: &Path, open: Option<&File>) -> io::Result<Vec<Listed>> {
    // New files that exist only in RAM must show up.
    overlay::before_dir(path).map_err(|_| io::Error::other("overlay layer"))?;
    cache::path_before(path).map_err(io::Error::from_raw_os_error)?;
    let mut names = BTreeMap::new();
    let top = top_of(t, guest).0 == path;
    let read = || match open {
        Some(f) => crate::hostfs::list_open(f),
        None => crate::hostfs::read_dir(path),
    };
    let mut items = read()?;
    // An exchange or a move that a process ended in the middle of is seen to before it is shown.
    let mut recovered = false;
    for e in &items {
        let name = e.name.to_string_lossy();
        if name.starts_with(crate::renames::JOURNAL) {
            recovered |= crate::hostfs::recover(&path.join(&e.name));
        }
    }
    if recovered {
        items = read()?;
    }
    for e in items {
        let name = e.name.to_string_lossy();
        if cache::hide(path, &name)
            || top && name.starts_with(crate::renames::HIDDEN)
            || name.starts_with(crate::renames::JOURNAL)
        {
            continue;
        }
        let kind = if e.link {
            DT_LNK
        } else if e.dir {
            DT_DIR
        } else {
            DT_REG
        };
        names.insert(host_name(&name), (kind, e.ino));
    }
    let parent = name_guest(guest);
    let mounts = t.tmpfs.iter().map(String::as_str).chain(["/dev", "/proc"]);
    for m in mounts {
        if let Some((dir, name)) = m.rsplit_once('/')
            && !name.is_empty()
            && (if dir.is_empty() { "/" } else { dir }) == parent
        {
            names.insert(name.to_string(), (DT_DIR, 0));
        }
    }
    let names = names.into_iter();
    let mut entries = listed(points());
    entries.extend(names.map(|(name, (kind, ino))| Listed { name, kind, ino }));
    Ok(entries)
}

/// Puts `entry` in the lowest free descriptor (or at the end of the table, up to MAX_FDS).
fn install(fds: &mut Vec<Option<Fd>>, entry: Fd) -> i64 {
    let socket = matches!(entry, Fd::Socket(_));
    let n = if let Some(i) = fds.iter().position(Option::is_none) {
        fds[i] = Some(entry);
        i as i64
    } else if fds.len() < max_fds() {
        fds.push(Some(entry));
        (fds.len() - 1) as i64
    } else {
        return -EMFILE;
    };
    if socket {
        announce_sockets(fds);
    }
    n
}

/// Tells the other processes which descriptors are sockets, for their `/proc/<pid>/fd`.
fn announce_sockets(fds: &[Option<Fd>]) {
    let mine: Vec<(u64, u64, u64)> = fds
        .iter()
        .enumerate()
        .filter_map(|(n, e)| match e {
            Some(Fd::Socket(s)) => Some((n as u64, s.ino, s.handle() as u64)),
            _ => None,
        })
        .collect();
    socket::table::set_descriptors(std::process::id(), &mine);
}

/// Lists the directory at `fd` once more, if a listing that starts now may say other than the one
/// there is: Linux reads a directory as it is asked for, not when it opens.
fn read_again(fd: u64) -> Result<(), i64> {
    // The name now, the place and when it was read, if it has to be again; with a time, only if it
    // is not the one on disk.
    let to_read = |changes| {
        follow::settle_fd(fd);
        let found = with_fd(fd, |entry| match entry {
            Fd::Dir { anchor, .. } if anchor.gone() => None,
            Fd::Dir {
                listing, pos, name, ..
            } => {
                let listing = listing.lock().expect("listing");
                let place = Place::now(pos);
                let time = match listing.read {
                    None => 0,
                    Some(r) if place.round != listing.round => {
                        if r.changes == changes {
                            r.time
                        } else {
                            0
                        }
                    }
                    Some(_) if place.next != 0 => return None,
                    Some(r) if r.changes != changes && !is_proc(name) => 0,
                    Some(_) => return None,
                };
                Some((name.clone(), place, time))
            }
            _ => None,
        });
        found.ok().flatten()
    };
    loop {
        let changes = follow::changes();
        let Some((name, place, known)) = to_read(changes) else {
            return Ok(());
        };
        let read = Seen {
            time: time_of(&name),
            ..Seen::after(changes)
        };
        let listed = if known != 0 && known == read.time {
            None
        } else {
            Some(ops::again_if_moved(|| list_name(&name)))
        };
        // Renamed meanwhile: that was the listing of nothing, or of what took its name.
        if to_read(changes).is_some_and(|(now, ..)| now != name) {
            continue;
        }
        let listed = listed.transpose()?;
        let taken = with_fd(fd, |entry| {
            let Fd::Dir { listing, pos, .. } = entry else {
                return true;
            };
            let mut listing = listing.lock().expect("listing");
            let mut pos = pos.lock().expect("no error");
            let mut now = Place::of(*pos);
            // Somebody started over, or listed it, meanwhile.
            if now.round != place.round {
                return false;
            }
            if let Some(listed) = listed {
                // The entries of the others are no longer those of the place.
                if listing.round == now.round {
                    now.round = now.round.wrapping_add(1);
                    *pos = now.number();
                }
                listing.entries = listed;
            }
            listing.read = Some(read);
            listing.round = now.round;
            true
        });
        if taken != Ok(false) {
            return Ok(());
        }
    }
}

/// [`disk::listing_time`] of the directory `name`; 0 if it is not on disk.
fn time_of(name: &str) -> i64 {
    if is_proc(name) || name.starts_with("/dev") {
        return 0;
    }
    apart(|t| match resolve(&t.root, name) {
        Ok(path) if ram_key(t, name).is_none() => disk::listing_time(&path),
        _ => 0,
    })
}

/// The entries of the directory `name`, wherever it is.
fn list_name(name: &str) -> Result<Vec<Listed>, i64> {
    if is_proc(name) {
        return match procfs::lookup(name) {
            Some(procfs::Entry::Dir(entries)) => Ok(proc_folder(entries)),
            _ => Err(-ENOENT),
        };
    }
    if let Some(entries) = device_folder(name) {
        return Ok(entries);
    }
    apart(|t| {
        if let Some(key) = ram_key(t, name) {
            return Ok(ram_list(t, &key));
        }
        let path = resolve(&t.root, name)?;
        list_dir(t, name, &path, None).map_err(|e| io_errno(&e))
    })
}

/// Gives the entries of the directory at `fd` the inodes that its listing did not tell.
fn number(fd: u64) {
    let unknown = with_fd(fd, |entry| match entry {
        Fd::Dir {
            listing,
            name,
            anchor,
            ..
        } => {
            let entries = &mut listing.lock().expect("listing").entries;
            if let Some(own) = entries.iter_mut().find(|e| e.name == "." && e.ino == 0) {
                own.ino = anchor.ino();
            }
            let inside = name.trim_end_matches('/');
            let unknown = entries.iter().enumerate().filter(|(_, e)| e.ino == 0);
            let path = |of: &str| match of {
                "." => name.clone(),
                ".." => inside
                    .rsplit_once('/')
                    .map_or("", |(above, _)| above)
                    .into(),
                of => format!("{inside}/{of}"),
            };
            unknown.map(|(i, e)| (i, path(&e.name))).collect()
        }
        _ => Vec::new(),
    });
    let unknown: Vec<(usize, u64)> = unknown
        .unwrap_or_default()
        .into_iter()
        .map(|(i, path)| {
            let path = if path.is_empty() { "/" } else { &path };
            // Of a link of /proc, `stat` would tell of what it leads to.
            let made_up = is_proc(path).then(|| ident(Path::new(path)));
            let ino = made_up.or_else(|| ops::stat_guest(path).ok().map(|s| s.ino));
            (i, ino.unwrap_or_else(|| ident(Path::new(path))))
        })
        .collect();
    let _ = with_fd(fd, |entry| {
        if let Fd::Dir { listing, .. } = entry {
            let entries = &mut listing.lock().expect("listing").entries;
            for (i, ino) in unknown {
                if let Some(e) = entries.get_mut(i) {
                    e.ino = ino;
                }
            }
        }
    });
}

/// The size of the linux_dirent64 record of an entry.
fn record_size(e: &Listed) -> usize {
    (19 + e.name.len() + 1 + 7) & !7
}

/// getdents64: writes linux_dirent64 records starting at the descriptor's position.
pub fn getdents64(fd: u64, buf: &mut [u8]) -> i64 {
    loop {
        if let Err(e) = read_again(fd) {
            return e;
        }
        number(fd);
        match with_fd(fd, |entry| records(entry, buf)) {
            Ok(None) => {}
            Ok(Some(r)) | Err(r) => return r,
        }
    }
}

/// The records of the next entries of an open directory, as many as `buf` takes. None: the entries
/// have to be read again, as another process started over or listed them.
fn records(entry: &Fd, buf: &mut [u8]) -> Option<i64> {
    let (listing, pos) = match entry {
        // As Linux answers for a directory that was removed.
        Fd::Dir { anchor, .. } if anchor.gone() => return Some(-ENOENT),
        Fd::Dir { listing, pos, .. } => (listing.lock().expect("listing"), pos),
        _ => return Some(-ENOTDIR),
    };
    // Whoever else reads at the same time gets those that follow.
    let (first, taken) = {
        let mut pos = pos.lock().expect("no error");
        let mut place = Place::of(*pos);
        if place.round != listing.round {
            return None;
        }
        let first = listing.entries.len().min(place.next as usize);
        let mut room = buf.len();
        let fits = |e: &&Listed| {
            let left = room.checked_sub(record_size(e));
            room = left.unwrap_or(0);
            left.is_some()
        };
        let taken = listing.entries[first..].iter().take_while(fits).count();
        // Not even the first record fits.
        if taken == 0 && first < listing.entries.len() {
            return Some(-EINVAL);
        }
        if taken > 0 {
            place.next = (first + taken) as u32;
            *pos = place.number();
        }
        (first, taken)
    };
    let mut off = 0;
    for (i, e) in listing.entries.iter().enumerate().skip(first).take(taken) {
        let size = record_size(e);
        let rec = &mut buf[off..off + size];
        rec.fill(0);
        rec[0..8].copy_from_slice(&e.ino.to_le_bytes()); // d_ino
        rec[8..16].copy_from_slice(&((i + 1) as i64).to_le_bytes()); // d_off
        rec[16..18].copy_from_slice(&(size as u16).to_le_bytes());
        rec[18] = e.kind;
        rec[19..19 + e.name.len()].copy_from_slice(e.name.as_bytes());
        off += size;
    }
    Some(off as i64)
}

/// Notifies inotify of `bits` about the file or directory open at `fd`.
fn watch_fd(fd: u64, bits: u32) {
    if !inotify::active() {
        return;
    }
    let target = with_fd(fd, |e| match e {
        Fd::File { name, .. } | Fd::Ram { name, .. } => Some((name.clone(), false)),
        Fd::Dir { name, .. } => Some((name.clone(), true)),
        _ => None,
    });
    if let Ok(Some((name, dir))) = target {
        inotify::event(bits, &name, dir);
    }
}

/// The file on disk open at `fd` is about to be written.
fn plan_write(fd: u64) -> Option<inotify::Plan> {
    if !inotify::active() {
        return None;
    }
    let name = with_fd(fd, |e| match e {
        Fd::File { name, .. } => Some(name.clone()),
        _ => None,
    });
    Some(inotify::plan(&[(&name.ok()??, inotify::MODIFIED)]))
}

/// The mark of the open file description of a file or folder.
fn description(e: &Fd) -> Option<&locks::Mark> {
    match e {
        Fd::File { mark, .. } | Fd::Ram { mark, .. } | Fd::Dir { mark, .. } => Some(mark),
        _ => None,
    }
}

/// The close event of `e`, if the `here` descriptors of this process that share its
/// description are all that is left of it.
fn closing(e: &Fd, here: usize) -> Option<(u32, String, bool)> {
    // Linux reports nothing for an O_PATH descriptor.
    if path_fd(e) {
        return None;
    }
    let (bits, name, dir) = match e {
        Fd::File { writable, name, .. } | Fd::Ram { writable, name, .. } => {
            let bits = if *writable {
                inotify::IN_CLOSE_WRITE
            } else {
                inotify::IN_CLOSE_NOWRITE
            };
            (bits, name, false)
        }
        Fd::Dir { name, .. } => (inotify::IN_CLOSE_NOWRITE, name, true),
        _ => return None,
    };
    (description(e)?.closing(here) && inotify::active()).then(|| (bits, name.clone(), dir))
}

/// Lets go of descriptors taken out of the table, telling inotify of those that were the last.
fn released(entries: impl IntoIterator<Item = Fd>) {
    for e in entries {
        let event = closing(&e, 1);
        let _plan = (event.as_ref())
            .filter(|e| e.0 == inotify::IN_CLOSE_WRITE)
            .map(|e| inotify::plan(&[(&e.1, inotify::MODIFIED)]));
        drop(e);
        if let Some((bits, name, dir)) = event {
            inotify::event(bits, &name, dir);
        }
    }
}

/// The process is ending, and with it its descriptors.
pub fn report_closed() {
    if !inotify::active() {
        return;
    }
    let events: Vec<_> = with(|t| {
        let mut here = BTreeMap::new();
        for e in t.fds.iter().flatten() {
            if let Some(m) = description(e) {
                here.entry(m.local_id()).or_insert((e, 0)).1 += 1;
            }
        }
        here.values().filter_map(|&(e, n)| closing(e, n)).collect()
    });
    for (bits, name, dir) in events {
        inotify::event(bits, &name, dir);
    }
}

/// Before a fork: the child will hold the descriptions of the table too.
pub fn share_descriptions() -> Vec<u64> {
    with(|t| {
        let mut seen = BTreeSet::new();
        t.fds
            .iter()
            .flatten()
            .filter_map(description)
            .filter(|m| seen.insert(m.local_id()))
            .map(locks::Mark::hand)
            .collect()
    })
}

pub fn close(fd: u64) -> i64 {
    let flushed = with_fd(fd, |e| match e {
        Fd::Ram { node, .. } if node.remote() != 0 => crate::nfs::client::flush_node(node),
        _ => Ok(()),
    })
    .and_then(|r| r);
    let gone = with(|t| match t.fds.get_mut(fd as usize) {
        Some(slot @ Some(_)) => {
            let socket = matches!(slot, Some(Fd::Socket(_)));
            let e = slot.take();
            if socket {
                announce_sockets(&t.fds);
            }
            t.cloexec.remove(&(fd as usize));
            wait::forget(t, fd);
            e
        }
        _ => None,
    });
    let closed = if gone.is_some() { 0 } else { -EBADF };
    released(gone);
    match flushed {
        Err(e) if closed == 0 => e,
        _ => closed,
    }
}

/// Entire contents of a guest file.
/// The first `len` bytes of a file that can be mapped from the image, as it is there: what an
/// executable too large to be copied on every execve needs read. `None` for any other file.
pub fn mappable_head(dirfd: u64, path: &str, len: usize) -> Option<Vec<u8>> {
    let fd = open_at(dirfd, path, 0, 0);
    if fd < 0 {
        return None;
    }
    let untouched =
        matches!(source(fd as u64), Ok(Source::Ram(node)) if node.image_bytes().is_some());
    let mut head = vec![0; len];
    let n = if untouched {
        read(fd as u64, &mut head)
    } else {
        0
    };
    close(fd as u64);
    head.truncate(n.max(0) as usize);
    (n > 0).then_some(head)
}

pub fn read_everything(dirfd: u64, path: &str) -> Result<Vec<u8>, i64> {
    let fd = open_at(dirfd, path, 0, 0);
    if fd < 0 {
        return Err(fd);
    }
    // One allocation of the file's size (programs of megabytes are read on every exec); one byte
    // more, so that the end is seen without growing. /proc files say 0 and grow as they are read.
    let size = ops::stat_at(dirfd, path, true).map_or(0, |s| s.size as usize);
    let mut everything = vec![0; if size == 0 { 4096 } else { size + 1 }];
    let mut done = 0;
    let r = loop {
        if done == everything.len() {
            everything.resize(done * 2, 0);
        }
        match read(fd as u64, &mut everything[done..]) {
            0 => break Ok(()),
            n if n < 0 => break Err(n),
            n => done += n as usize,
        }
    };
    close(fd as u64);
    everything.truncate(done);
    r.map(|()| everything)
}

/// FD_CLOEXEC of the descriptor.
pub fn cloexec(fd: u64) -> Result<bool, i64> {
    with(|t| match t.fds.get(fd as usize) {
        Some(Some(_)) => Ok(t.cloexec.contains(&(fd as usize))),
        _ => Err(-EBADF),
    })
}

pub fn mark_cloexec(fd: u64, yes: bool) {
    with(|t| {
        if yes {
            t.cloexec.insert(fd as usize);
        } else {
            t.cloexec.remove(&(fd as usize));
        }
    });
}

/// In a process forked for `exec` or a health check: `from` becomes its input, output and error,
/// and it has nothing else of the descriptors of the first process, which may have closed some of
/// the first three.
pub fn only_stdio(from: [u64; 3]) {
    // Out of the way first: one of them may be where another is to go.
    let high = from.map(|fd| dup(fd, 3));
    let open: Vec<u64> = with(|t| {
        (0..t.fds.len())
            .filter(|&i| t.fds[i].is_some())
            .map(|i| i as u64)
            .collect()
    });
    for fd in open {
        if !high.contains(&(fd as i64)) {
            close(fd);
        }
    }
    for (to, fd) in (0..).zip(high) {
        if let Ok(fd) = u64::try_from(fd) {
            dup2(fd, to);
        }
    }
    for fd in high {
        if let Ok(fd) = u64::try_from(fd) {
            close(fd);
        }
    }
}

/// This container's network was left alone (`ports::detach`): the host ports it publishes are
/// for whoever starts in it next.
pub fn leave_published() {
    let sockets: Vec<Arc<socket::Socket>> = with(|t| {
        t.fds
            .iter()
            .filter_map(|e| match e {
                Some(Fd::Socket(s)) => Some(Arc::clone(s)),
                _ => None,
            })
            .collect()
    });
    for s in sockets {
        s.leave_published();
    }
}

/// execve: closes what has FD_CLOEXEC.
pub fn close_in_exec() {
    let gone = with(|t| {
        let mut sockets = false;
        let mut gone = Vec::new();
        for i in std::mem::take(&mut t.cloexec) {
            if let Some(slot) = t.fds.get_mut(i) {
                sockets |= matches!(slot, Some(Fd::Socket(_)));
                gone.extend(slot.take());
                sigio::forget(i as u64);
                wait::forget(t, i as u64);
            }
        }
        let masters: Vec<u32> = t
            .fds
            .iter()
            .filter_map(|e| match e {
                Some(Fd::Pty(p)) if p.master => Some(p.n),
                _ => None,
            })
            .collect();
        pty::on_exec(&masters);
        // The program that starts is the same process: what it keeps is listed again.
        if sockets {
            announce_sockets(&t.fds);
        }
        gone
    });
    released(gone);
}

/// FIONREAD: bytes a read delivers without waiting (pipes and sockets).
pub fn available(fd: u64) -> Result<u32, i64> {
    if let Some(s) = socket(fd) {
        return s.available();
    }
    if let Some(n) = object(fd).and_then(|o| o.bytes_read()) {
        return Ok(n as u32);
    }
    with_fd(fd, |entry| match entry {
        Fd::Pipe { f, .. } => Ok(pipe::available(
            std::os::windows::io::AsRawHandle::as_raw_handle(&***f),
        )
        .unwrap_or(0)),
        _ => Err(-crate::sys::errno::ENOTTY),
    })?
}

/// F_SETFL: only O_APPEND, O_NONBLOCK and O_ASYNC change after opening.
pub fn setfl(fd: u64, flags: u64) -> i64 {
    let signals = with_fd(fd, |entry| {
        matches!(entry, Fd::Pipe { .. } | Fd::Socket(_) | Fd::Object(_))
    });
    if signals == Ok(true) {
        sigio::set_async(fd, flags & O_ASYNC != 0);
    }
    with_fd(fd, |entry| match entry {
        Fd::Pipe { without_wait, .. } | Fd::Signals(_, without_wait) => {
            without_wait.store(flags & O_NONBLOCK != 0, Ordering::Relaxed);
        }
        Fd::Socket(s) => s
            .without_wait
            .store(flags & O_NONBLOCK != 0, Ordering::Relaxed),
        Fd::Ram { append, .. } => *append = flags & O_APPEND != 0,
        Fd::Pty(p) => p
            .without_wait
            .store(flags & O_NONBLOCK != 0, Ordering::Relaxed),
        Fd::Object(o) => o
            .without_wait
            .store(flags & O_NONBLOCK != 0, Ordering::Relaxed),
        _ => {}
    })
    .map_or_else(|e| e, |()| 0)
}

/// Runs `f` on descriptor `fd`. Error -EBADF if the descriptor does not exist.
pub fn with_fd<T>(fd: u64, f: impl FnOnce(&mut Fd) -> T) -> Result<T, i64> {
    with(|t| match t.fds.get_mut(fd as usize) {
        Some(Some(entry)) => Ok(f(entry)),
        _ => Err(-EBADF),
    })
}

/// The inode of `fd`, if it is an end of a pipe.
pub fn pipe_ino(fd: u64) -> Option<u64> {
    with_fd(fd, |entry| match entry {
        Fd::Pipe { ino, .. } => Some(*ino),
        _ => None,
    })
    .ok()
    .flatten()
}

/// A pipe whose other end is closed and has nothing left.
pub fn pipe_broken(fd: u64) -> bool {
    use std::os::windows::io::AsRawHandle;
    with_fd(fd, |entry| match entry {
        Fd::Pipe { f, .. } => pipe::available(f.as_raw_handle()).is_none(),
        _ => false,
    })
    .unwrap_or(false)
}

/// The pseudo-terminal side of `fd`, if it is one.
pub fn pty_of(fd: u64) -> Option<Arc<pty::End>> {
    with_fd(fd, |entry| match entry {
        Fd::Pty(p) => Some(Arc::clone(p)),
        _ => None,
    })
    .ok()
    .flatten()
}

/// The terminal of `-t`, as the descriptors 0, 1 and 2 of this process.
pub fn on_terminal(end: &Arc<pty::End>) {
    let before: Vec<_> = with(|t| {
        if t.fds.len() < 3 {
            t.fds.resize_with(3, || None);
        }
        let ours = t.fds[..3].iter_mut();
        ours.map(|slot| slot.replace(Fd::Pty(Arc::clone(end))))
            .collect()
    });
    drop(before);
}

/// The masters open here, each once: those of the descriptors and of what the epolls carry.
fn each_master(t: &Table, carried: &[Arc<Fd>], mut f: impl FnMut(&pty::End)) {
    let mut seen: Vec<*const pty::End> = Vec::new();
    for e in t
        .fds
        .iter()
        .flatten()
        .chain(carried.iter().map(Arc::as_ref))
    {
        if let Fd::Pty(p) = e
            && p.master
            && !seen.contains(&Arc::as_ptr(p))
        {
            seen.push(Arc::as_ptr(p));
            f(p);
        }
    }
}

/// Before a fork: the child holds the masters from its first moment. `no_child`: there was none.
pub fn share_masters(no_child: bool) {
    with(|t| {
        let carried = wait::carried(&t.fds);
        each_master(t, &carried, |p| p.shared(no_child));
    });
}

/// The slave of pty `n` this process already has open.
fn held_slave(n: u32) -> Option<Arc<pty::End>> {
    with(|t| {
        t.fds.iter().flatten().find_map(|e| match e {
            Fd::Pty(p) if !p.master && p.n == n => Some(Arc::clone(p)),
            _ => None,
        })
    })
}

fn pty_stat(n: u32, master: bool) -> Stat {
    let (path, rdev) = if master {
        ("/dev/ptmx".to_string(), 5 << 8 | 2)
    } else {
        (format!("/dev/pts/{n}"), 136 << 8 | u64::from(n))
    };
    let mut s = Stat::simple(S_IFCHR | 0o620, 0, ident(Path::new(&path)));
    s.rdev = rdev;
    s
}

/// `/dev/ptmx`, `/dev/pts/N` and the controlling terminal; `None` for other paths.
fn open_pty(guest: &str, flags: u64) -> Option<i64> {
    let slave = |n: u32| pty::open_slave(n, flags, held_slave(n));
    let end = match guest {
        "/dev/ptmx" | "/dev/pts/ptmx" => pty::open_master(flags & O_NONBLOCK != 0),
        "/dev/tty" => slave(pty::controlling()?),
        _ => {
            let n: u32 = guest.strip_prefix("/dev/pts/")?.parse().ok()?;
            slave(n)
        }
    };
    Some(match end {
        Ok(end) => {
            let fd = with(|t| install(&mut t.fds, Fd::Pty(end)));
            if fd >= 0 {
                mark_cloexec(fd as u64, flags & O_CLOEXEC != 0);
            }
            fd
        }
        Err(e) => e,
    })
}

/// The socket of `fd`, if it is one. Whoever uses it does not hold the descriptor table while waiting.
pub fn socket(fd: u64) -> Option<Arc<socket::Socket>> {
    with_fd(fd, |entry| match entry {
        Fd::Socket(s) => Some(Arc::clone(s)),
        _ => None,
    })
    .ok()
    .flatten()
}

pub fn install_socket(s: Arc<socket::Socket>, cloexec: bool) -> i64 {
    with(|t| {
        let fd = install(&mut t.fds, Fd::Socket(s));
        if fd >= 0 {
            if cloexec {
                t.cloexec.insert(fd as usize);
            } else {
                t.cloexec.remove(&(fd as usize));
            }
        }
        fd
    })
}

/// On process exit: closes the sockets, so the other side sees an end and not a drop.
pub fn close_sockets() {
    scm_rights::end();
    with(|t| {
        for slot in &mut t.fds {
            // And the terminals, so their numbers are free again; the pipes, to ring their bells.
            if matches!(slot, Some(Fd::Socket(_) | Fd::Pty(_) | Fd::Pipe { .. })) {
                *slot = None;
            }
        }
        socket::table::set_descriptors(std::process::id(), &[]);
    });
}

/// A forked process that ends closes what is left before its parent is told (`close_sockets` went
/// first): pipes, files and locks must not outlive what `wait` reports.
pub fn close_all() {
    with(|t| t.fds.iter_mut().for_each(|slot| *slot = None));
}

enum End {
    Input,
    /// Pipe file, write end, O_NONBLOCK, inode.
    Pipe(Arc<pipe::PipeFile>, bool, bool, u64),
}

fn pipe_end(fd: u64) -> Option<End> {
    with_fd(fd, |entry| match entry {
        Fd::Stdin => Some(End::Input),
        Fd::Pipe {
            f,
            write,
            without_wait,
            ino,
        } => Some(End::Pipe(
            Arc::clone(f),
            *write,
            without_wait.load(Ordering::Relaxed),
            *ino,
        )),
        _ => None,
    })
    .ok()
    .flatten()
}

/// In the fork child only the table's references remain: those that other threads had in use
/// would keep the pipe or socket open forever.
pub fn in_child() {
    fn adjust<T>(refs: Vec<&Arc<T>>) {
        let mut seen: Vec<*const T> = Vec::new();
        for r in &refs {
            let p = Arc::as_ptr(r);
            if seen.contains(&p) {
                continue;
            }
            seen.push(p);
            let in_table = refs.iter().filter(|x| Arc::as_ptr(x) == p).count();
            for _ in in_table..Arc::strong_count(r) {
                // SAFETY: reference of a thread that does not exist in this process; the ones in the
                // table remain counted.
                unsafe { Arc::decrement_strong_count(p) };
            }
        }
    }
    with(|t| {
        // The child's table is made for what is open (`dup_fd`).
        let end = t.fds.iter().rposition(Option::is_some).map_or(0, |i| i + 1);
        t.fds.truncate(end);
        // What the epolls carry is open too, held once by its set and once by this list.
        let carried = wait::carried(&t.fds);
        for file in &carried {
            for _ in 2..Arc::strong_count(file) {
                // SAFETY: reference of a thread that does not exist in this process.
                unsafe { Arc::decrement_strong_count(Arc::as_ptr(file)) };
            }
        }
        let files = || {
            t.fds
                .iter()
                .flatten()
                .chain(carried.iter().map(Arc::as_ref))
        };
        let ptys: Vec<&Arc<pty::End>> = files()
            .filter_map(|e| match e {
                Fd::Pty(p) => Some(p),
                _ => None,
            })
            .collect();
        adjust(ptys);
        let pipes = files().filter_map(|e| match e {
            Fd::Pipe { f, .. } => Some(f),
            _ => None,
        });
        adjust(pipes.collect());
        let sockets = files().filter_map(|e| match e {
            Fd::Socket(s) => Some(s),
            _ => None,
        });
        let sockets: Vec<&Arc<socket::Socket>> = sockets.collect();
        // One-to-many SCTP sockets have a thread of their own, once however many descriptors.
        let mut hubs: Vec<*const socket::sctp::Hub> = Vec::new();
        for hub in sockets.iter().filter_map(|s| s.sctp_hub()) {
            if !hubs.contains(&Arc::as_ptr(hub)) {
                hubs.push(Arc::as_ptr(hub));
                hub.in_child();
            }
        }
        adjust(sockets);
        announce_sockets(&t.fds);
    });
    crate::nfs::client::in_child();
    inotify::follow_host();
}

/// The one-to-many SCTP sockets of the descriptor table, which a fork hands to the child.
pub fn sctp_hubs() -> Vec<Arc<socket::sctp::Hub>> {
    with(|t| {
        let mut hubs: Vec<Arc<socket::sctp::Hub>> = Vec::new();
        for e in t.fds.iter().flatten() {
            if let Fd::Socket(s) = e
                && let Some(hub) = s.sctp_hub()
                && !hubs.iter().any(|h| Arc::ptr_eq(h, hub))
            {
                hubs.push(hub.clone());
            }
        }
        hubs
    })
}

/// `SCM_RIGHTS`: this thread's next send carries descriptors `fds`.
pub fn attach_descriptors(fds: &[u64], to: u32) -> Result<(), i64> {
    with(|t| {
        // The other process only reaches what is on disk.
        overlay::everything_in_table(t);
        let inputs: Vec<&Fd> = fds
            .iter()
            .map(|&fd| {
                t.fds
                    .get(fd as usize)
                    .and_then(Option::as_ref)
                    .ok_or(-EBADF)
            })
            .collect::<Result<_, _>>()?;
        scm_rights::attach(&t.fds, &inputs, to)
    })
}

/// Installs what this thread's reads reached, up to `fit` descriptors; the rest are closed,
/// as on Linux. Returns the numbers and whether any was left out.
pub fn install_received(fit: usize, cloexec: bool) -> (Vec<u64>, bool) {
    let mut new = Vec::new();
    let mut cut = false;
    for entry in scm_rights::collect() {
        let fd = if new.len() < fit {
            install_with(entry, cloexec)
        } else {
            drop(entry);
            -1
        };
        match u64::try_from(fd) {
            Ok(fd) => new.push(fd),
            Err(_) => cut = true,
        }
    }
    (new, cut)
}

/// A read with no room for descriptors closes those that arrived.
pub fn discard_received() {
    drop(scm_rights::collect());
}

/// The eventfd, timerfd or pidfd of `fd`, if it is one.
pub fn object(fd: u64) -> Option<Arc<Object>> {
    with_fd(fd, |e| match e {
        Fd::Object(o) => Some(Arc::clone(o)),
        _ => None,
    })
    .ok()
    .flatten()
}

/// The descriptor of a device of the sound card just opened.
pub fn open_sound(sound: crate::audio::alsa::Sound, flags: u64) -> i64 {
    let o = Object::sound(sound, flags & O_NONBLOCK != 0);
    with(|t| install(&mut t.fds, Fd::Object(o)))
}

pub fn install_object(o: Arc<Object>, cloexec: bool) -> i64 {
    install_with(Fd::Object(o), cloexec)
}

fn install_with(entry: Fd, cloexec: bool) -> i64 {
    with(|t| {
        let fd = install(&mut t.fds, entry);
        if fd >= 0 {
            if cloexec {
                t.cloexec.insert(fd as usize);
            } else {
                t.cloexec.remove(&(fd as usize));
            }
        }
        fd
    })
}

/// memfd_create: an unnamed RAM file.
pub fn memfd(name: &str, cloexec: bool, sealable: bool) -> i64 {
    let made = RamNode::passable().and_then(|n| n.cursor().map(|c| (n, c)));
    let (node, node_cursor) = match made {
        Ok(made) => made,
        Err(e) => return e,
    };
    node.meta.change(|a| a.mode = S_IFREG | 0o777);
    if sealable {
        node.define_seals(0);
    }
    let entry = Fd::Ram {
        mark: locks::Mark::ram(node.meta.ino),
        node,
        pos: node_cursor,
        readable: true,
        writable: true,
        append: false,
        name: format!("/memfd:{name} (deleted)"),
    };
    install_with(entry, cloexec)
}

/// fcntl F_ADD_SEALS and F_GET_SEALS: only on a RAM file.
pub fn seals(fd: u64, new: Option<u64>) -> i64 {
    const SEAL: u32 = 1;
    with_fd(fd, |e| {
        let Fd::Ram { node, writable, .. } = e else {
            return -EINVAL;
        };
        let current = node.seals();
        let Some(new) = new else {
            return i64::from(current);
        };
        if new & !0x1f != 0 {
            return -EINVAL;
        }
        if !*writable || current & SEAL != 0 {
            return -EPERM;
        }
        node.define_seals(current | new as u32);
        0
    })
    .unwrap_or_else(|e| e)
}

/// signalfd/signalfd4(fd, mask, flags): `fd` -1 creates, otherwise swaps the mask.
pub fn signalfd(fd: u64, mask: u64, flags: u64) -> i64 {
    if flags & !(O_NONBLOCK | O_CLOEXEC) != 0 {
        return -EINVAL;
    }
    // SAFETY: 8-byte sigset_t of the guest.
    let m = unsafe { crate::mem::read(mask, 8) };
    if fd as i32 != -1 {
        return with_fd(fd, |e| match e {
            Fd::Signals(current, _) => {
                current.store(m, Ordering::Relaxed);
                fd as i64
            }
            _ => -EINVAL,
        })
        .unwrap_or_else(|e| e);
    }
    with(|t| {
        let new = Fd::Signals(
            Arc::new(AtomicU64::new(m)),
            Arc::new(AtomicBool::new(flags & O_NONBLOCK != 0)),
        );
        let fd = install(&mut t.fds, new);
        if fd >= 0 {
            if flags & O_CLOEXEC != 0 {
                t.cloexec.insert(fd as usize);
            } else {
                t.cloexec.remove(&(fd as usize));
            }
        }
        fd
    })
}

/// One struct signalfd_siginfo (128 bytes) per pending signal; with none, waits.
fn read_signals(mask: &AtomicU64, without_wait: bool, buf: &mut [u8]) -> i64 {
    if buf.len() < 128 {
        return -EINVAL;
    }
    loop {
        let mut n = 0;
        while n + 128 <= buf.len() {
            let Some(i) = signals::consume(mask.load(Ordering::Relaxed)) else {
                break;
            };
            registry(&i, &mut buf[n..n + 128]);
            n += 128;
        }
        if n > 0 {
            return n as i64;
        }
        if without_wait {
            return -EAGAIN;
        }
        if signals::delivery() || threads::dying() {
            return -ERESTART;
        }
        signals::sleep(Duration::from_millis(100));
    }
}

fn registry(i: &signals::Info, r: &mut [u8]) {
    const SI_TIMER: i32 = -2;
    r.fill(0);
    let mut put = |off: usize, v: &[u8]| r[off..off + v.len()].copy_from_slice(v);
    put(0, &i.signal.to_le_bytes());
    put(8, &i.code.to_le_bytes());
    if i.code == SI_TIMER {
        put(24, &i.pid.to_le_bytes());
    } else {
        put(12, &crate::tree::virt(i.pid).to_le_bytes());
    }
    if i.signal == signals::SIGCHLD {
        put(40, &(i.value as i32).to_le_bytes());
    } else {
        put(44, &(i.value as u32).to_le_bytes());
        put(48, &i.value.to_le_bytes());
    }
}

/// read(fd, buf, n).
/// The I/O limits of what was read from the disk.
fn disk_read(n: usize) {
    if n > 0 {
        crate::limits::throttle(n as u64, false);
    }
}

pub fn read(fd: u64, buf: &mut [u8]) -> i64 {
    let r = read_fd(fd, buf);
    if r > 0 {
        watch_fd(fd, inotify::IN_ACCESS);
    }
    r
}

fn read_fd(fd: u64, buf: &mut [u8]) -> i64 {
    if let Some(r) = on_file(fd, |h| h.read(None, buf)) {
        return r.map_or_else(|e| e, |n| n as i64);
    }
    let signals_of = with_fd(fd, |e| match e {
        Fd::Signals(m, n) => Some((Arc::clone(m), n.load(Ordering::Relaxed))),
        _ => None,
    });
    if let Ok(Some((m, without_wait))) = signals_of {
        return read_signals(&m, without_wait, buf);
    }
    if let Some(o) = object(fd) {
        return o.read(buf);
    }
    if let Some(p) = pty_of(fd) {
        return p.read(buf);
    }
    if let Some(s) = socket(fd) {
        let r = s.recv(buf, 0);
        discard_received();
        return r.map_or_else(|e| e, |r| r.0 as i64);
    }
    // Pipes and host input can wait: without the table locked.
    match pipe_end(fd) {
        Some(End::Input) => return pipe::read_input(buf),
        Some(End::Pipe(f, false, without_wait, ino)) => {
            let r = pipe::read(&f, ino, without_wait, buf);
            // A controller that was unplugged.
            if r == 0 && !buf.is_empty() && crate::input::Node::of_ino(ino).is_some() {
                return -ENODEV;
            }
            return r;
        }
        _ => {}
    }
    with_fd(fd, |entry| match entry {
        Fd::Mem { data, pos, .. } => {
            let part = {
                let mut pos = pos.lock().expect("no error");
                let from = data.len().min(*pos as usize);
                let part = &data[from..data.len().min(from + buf.len())];
                *pos += part.len() as u64;
                part
            };
            buf[..part.len()].copy_from_slice(part);
            part.len() as i64
        }
        Fd::Dev { dev, .. } => read_device(*dev, buf) as i64,
        Fd::Dir { mark, .. } if !mark.path() => -EISDIR,
        _ => -EBADF,
    })
    .unwrap_or_else(|e| e)
}

fn read_device(dev: Dev, buf: &mut [u8]) -> usize {
    match dev {
        Dev::Null => return 0,
        Dev::Zero | Dev::Full => buf.fill(0),
        Dev::Random => crate::sys::random(buf),
        // Only ioctls.
        Dev::Dxg => return 0,
    }
    buf.len()
}

fn write_device(dev: Dev, len: usize) -> Result<usize, i64> {
    if dev == Dev::Full {
        Err(-ENOSPC)
    } else {
        Ok(len)
    }
}

/// write(fd, data) for files (stdout/stderr are handled in sys::io).
pub fn write(fd: u64, data: &[u8]) -> i64 {
    let _plan = plan_write(fd);
    let r = write_fd(fd, data);
    if r > 0 {
        watch_fd(fd, inotify::IN_MODIFY);
    }
    r
}

/// Size limits of a write to a RAM file (outside the table lock: /dev/shm adds up the others).
fn ram_gate(fd: u64, off: Option<u64>, len: usize) -> Result<(), i64> {
    let info = with_fd(fd, |e| match e {
        Fd::Ram {
            node,
            pos,
            append,
            name,
            ..
        } => {
            let at = off.unwrap_or_else(|| {
                if *append {
                    node.size()
                } else {
                    *pos.lock().expect("no error")
                }
            });
            Some((name.clone(), at, node.size()))
        }
        _ => None,
    });
    match info {
        Ok(Some((name, at, size))) => check_size(&name, at + len as u64, size),
        _ => Ok(()),
    }
}

fn write_fd(fd: u64, data: &[u8]) -> i64 {
    if let Err(e) = ram_gate(fd, None, data.len()) {
        return e;
    }
    if let Some(r) = on_file(fd, |h| h.write(None, data)) {
        return r.map_or_else(|e| e, |n| n as i64);
    }
    if let Some(o) = object(fd) {
        return o.write(data);
    }
    if let Some(p) = pty_of(fd) {
        return p.write(data);
    }
    if let Some(s) = socket(fd) {
        return s.send(data, 0, None).map_or_else(|e| e, |n| n as i64);
    }
    if let Some(End::Pipe(f, true, without_wait, _)) = pipe_end(fd) {
        return f.write(without_wait, data);
    }
    // A game controller takes force feedback through the descriptor it reports events on.
    if let Some(ino) = pipe_ino(fd).filter(|&i| crate::input::Node::of_ino(i).is_some()) {
        return crate::input::write(ino, data);
    }
    // Outside the table lock: the name of a process is published with its directory.
    let comm = with_fd(fd, |e| match e {
        Fd::Mem { name, .. } if name.starts_with("/proc/") && name.ends_with("/comm") => {
            Some(name.clone())
        }
        _ => None,
    });
    if let Ok(Some(name)) = comm {
        return procfs::set_comm(&name, data);
    }
    with_fd(fd, |entry| match entry {
        Fd::Dev { dev, .. } => write_device(*dev, data.len()).map_or_else(|e| e, |n| n as i64),
        Fd::Mem { name, .. } if name.starts_with("/proc/sys/") => {
            let key = name.trim_start_matches("/proc/sys/").replace('/', ".");
            let value = String::from_utf8_lossy(data).trim().to_string();
            crate::limits::put(&format!("sysctl.{key}"), &value);
            match key.as_str() {
                "kernel.hostname" => crate::sysv::init_uts(false, &value),
                "kernel.domainname" => crate::sysv::init_uts(true, &value),
                _ => {}
            }
            data.len() as i64
        }
        Fd::Mem { name, .. } if name.starts_with("/sys/class/leds/") => {
            crate::input::set(name.trim_start_matches("/sys/class/"), data)
        }
        Fd::Mem { name, .. } if name.ends_with("/oom_score_adj") || name.ends_with("/oom_adj") => {
            let text = String::from_utf8_lossy(data);
            let Ok(mut v) = text.trim().parse::<i64>() else {
                return -EINVAL;
            };
            if name.ends_with("/oom_adj") {
                // Legacy scale: -17..15 maps to -1000..1000.
                v = if v == -17 { -1000 } else { v * 1000 / 17 };
            }
            let Some(real) = procfs::process_of(name) else {
                return -ESRCH;
            };
            match crate::limits::set_oom_score_adj(real, v) {
                Ok(()) => data.len() as i64,
                Err(e) => -e,
            }
        }
        _ => -EBADF,
    })
    .unwrap_or_else(|e| e)
}

/// pwrite: writes at `off` without touching the descriptor's position.
pub fn pwrite(fd: u64, off: u64, data: &[u8]) -> Result<usize, i64> {
    let _plan = plan_write(fd);
    let mut r = pwrite_fd(fd, off, data);
    if r == Err(-EBADF)
        && let Some(o) = object(fd)
        && let Some(m) = o.memory()
    {
        r = m.write_at(off, data);
    }
    if matches!(r, Ok(n) if n > 0) {
        watch_fd(fd, inotify::IN_MODIFY);
    }
    r
}

fn pwrite_fd(fd: u64, off: u64, data: &[u8]) -> Result<usize, i64> {
    ram_gate(fd, Some(off), data.len())?;
    if let Some(r) = on_file(fd, |h| h.write(Some(off), data)) {
        return r;
    }
    with_fd(fd, |entry| match entry {
        Fd::Dev { dev, .. } => write_device(*dev, data.len()),
        _ => Err(-EBADF),
    })?
}

/// ftruncate: resizes a file open for writing.
pub fn truncate(fd: u64, len: u64) -> i64 {
    let _plan = plan_write(fd);
    let r = truncate_fd(fd, len);
    if r == 0 {
        watch_fd(fd, inotify::IN_MODIFY);
    }
    r
}

fn truncate_fd(fd: u64, len: u64) -> i64 {
    let resized = on_file(fd, |h| h.resize(len));
    // Anything else has no size to change.
    let none = || with_fd(fd, |_| ()).and(Err(-EINVAL));
    resized.unwrap_or_else(none).map_or_else(|e| e, |()| 0)
}

/// `FLUSH_FLAGS_FILE_DATA_SYNC_ONLY`: the data and the metadata needed to read it back, then the
/// drive's cache. What `fdatasync` promises.
const FLUSH_DATA_ONLY: u32 = 4;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtFlushBuffersFileEx(
        file: HANDLE,
        flags: u32,
        parameters: *mut std::ffi::c_void,
        size: u32,
        io: *mut IO_STATUS_BLOCK,
    ) -> i32;
}

fn flush(f: &File, data_only: bool) -> io::Result<()> {
    if data_only {
        // SAFETY: open file; the status block lives during the call, which is synchronous.
        let status = unsafe {
            let mut done: IO_STATUS_BLOCK = std::mem::zeroed();
            NtFlushBuffersFileEx(
                f.as_raw_handle() as HANDLE,
                FLUSH_DATA_ONLY,
                std::ptr::null_mut(),
                0,
                &mut done,
            )
        };
        // Only NTFS has it: anything else takes the full flush.
        if status == 0 {
            return Ok(());
        }
    }
    f.sync_all()
}

/// fsync and, with `data_only`, fdatasync.
pub fn fsync(fd: u64, data_only: bool) -> i64 {
    // A new file still only in RAM: fsync is the request to write it out.
    if let Err(e) = overlay::ensure(fd) {
        return e;
    }
    if let Some(r) = on_file(fd, |h| h.flush(data_only)) {
        return r.map_or_else(|e| e, |()| 0);
    }
    with_fd(fd, |entry| match entry {
        // They have nothing to persist.
        Fd::Dir { .. } | Fd::Dev { .. } => 0,
        _ => -EINVAL,
    })
    .unwrap_or_else(|e| e)
}

const FALLOC_KEEP_SIZE: u64 = 1;
const FALLOC_PUNCH_HOLE: u64 = 2;

/// fallocate: mode 0 extends the file; `PUNCH_HOLE|KEEP_SIZE` returns the memory of the range (file
/// only). `KEEP_SIZE` alone is an advance reservation, which changes nothing here.
pub fn fallocate(fd: u64, mode: u64, off: u64, len: u64) -> i64 {
    if (off as i64) < 0 || (len as i64) <= 0 {
        return -EINVAL;
    }
    let remote = with_fd(
        fd,
        |e| matches!(e, Fd::Ram { node, .. } if node.remote() != 0),
    );
    if remote == Ok(true) {
        return -EOPNOTSUPP;
    }
    let punch = mode == FALLOC_PUNCH_HOLE | FALLOC_KEEP_SIZE;
    if !(punch || mode == 0 || mode == FALLOC_KEEP_SIZE) {
        return -EOPNOTSUPP;
    }
    on_file(fd, |h| h.reserve(punch, mode == 0, off, len))
        .unwrap_or(Err(-EBADF))
        .map_or_else(|e| e, |()| 0)
}

/// Normalized guest name (without "." or repeated slashes), for /proc/<pid>/fd.
fn name_guest(guest: &str) -> String {
    norm(guest).unwrap_or_else(|| guest.to_string())
}

/// Guest name of an open descriptor (what readlink of /proc/<pid>/fd/N shows).
fn name_of(e: &Fd) -> String {
    match e {
        Fd::Stdin => "/dev/stdin".into(),
        Fd::Stdout => "/dev/stdout".into(),
        Fd::Stderr => "/dev/stderr".into(),
        Fd::Pipe { ino, .. } => match crate::input::Node::of_ino(*ino) {
            Some(n) => format!("/dev/input/{}", n.name()),
            None => format!("pipe:[{ino}]"),
        },
        Fd::Epoll(_) => "anon_inode:[eventpoll]".into(),
        Fd::Signals(..) => "anon_inode:[signalfd]".into(),
        Fd::Object(o) => o.name(),
        Fd::Socket(s) => format!("socket:[{}]", s.ino),
        Fd::Pty(p) if p.master => "/dev/ptmx".into(),
        Fd::Pty(p) => format!("/dev/pts/{}", p.n),
        Fd::File { name, .. }
        | Fd::Dir { name, .. }
        | Fd::Ram { name, .. }
        | Fd::Mem { name, .. }
        | Fd::Dev { name, .. }
        | Fd::Path { name, .. } => name.clone(),
    }
}

/// Guest name of descriptor `n`; None if it is not open.
pub fn fd_guest_name(n: u64) -> Option<String> {
    follow::settle_fd(n);
    let gone = on_file(n, |h| match &h.what {
        Regular::Disk(f) => disk::stat_handle(f).is_ok_and(|s| s.nlink == 0),
        Regular::Ram(node, _) => node.meta.attr().nlink == 0,
    }) == Some(true);
    with(|t| match t.fds.get(n as usize) {
        Some(Some(Fd::Dir { name, anchor, .. })) if anchor.gone() => {
            Some(format!("{} (deleted)", t.root_outside(name)))
        }
        Some(Some(Fd::File { name, .. } | Fd::Ram { name, .. })) if gone => {
            Some(format!("{} (deleted)", t.root_outside(name)))
        }
        Some(Some(e)) => Some(t.root_outside(&name_of(e))),
        _ => None,
    })
}

/// The name of what is open at `n`, for a mapping of it. A `chroot` does not show in it.
pub fn mapped_name(n: u64) -> Option<String> {
    with_fd(n, |e| name_of(e)).ok()
}

/// Device, inode and links of the file of a mapping, called `name`: what `stat` gives.
pub fn mapped_identity(name: &str, behind: &Behind) -> Option<(u64, u64, u64)> {
    let node = |n: &Arc<RamNode>| {
        // The memory of a device is not its file.
        dev_stat(name).or_else(|| {
            Some(if overlay::eh(n) {
                overlay::stat(n)
            } else {
                n.meta.stat(n.size())
            })
        })
    };
    let s = match behind {
        Behind::Nothing | Behind::Shared(_) => None,
        Behind::Disk(f) => disk::stat_handle(f).ok(),
        Behind::Ram(n) => node(n),
        Behind::Copy(source) => match &**source {
            Source::Disk(f) => disk::stat_handle(f).ok(),
            Source::Ram(n) => node(n),
            Source::Generated(_) => ops::stat_guest(name).ok(),
        },
        Behind::Name => ops::stat_guest(name).ok(),
    }?;
    let dev = match mounts::dev(name) {
        0 => s.dev,
        dev => dev,
    };
    // As `stat` tells the guest.
    Some((dev.max(1), s.ino, s.nlink))
}

/// Numbers of the open descriptors, in order (entries of /proc/<pid>/fd).
pub fn fd_numbers() -> Vec<u64> {
    with(|t| {
        t.fds
            .iter()
            .enumerate()
            .filter(|(_, e)| e.is_some())
            .map(|(i, _)| i as u64)
            .collect()
    })
}

/// The room in the table of descriptors (`FDSize`): 64, and past that the step Linux grows it by
/// (`alloc_fdtable`). The table does not shrink while the process lives; a fork makes one that fits
/// what is open (see [`in_child`]).
pub fn table_size() -> usize {
    with(|t| fdtable_size(t.fds.len()))
}

fn fdtable_size(end: usize) -> usize {
    if end <= 64 {
        64
    } else {
        ((end - 1) / 128 + 1).next_power_of_two() * 128
    }
}

/// Host folder that is the guest's root (for mountinfo).
pub fn guest_root_host() -> PathBuf {
    with(|t| t.root.clone())
}

/// Guest prefixes served from RAM (for mountinfo).
pub fn tmpfs_prefixes() -> Vec<String> {
    with(|t| t.tmpfs.clone())
}

/// The sized `tmpfs` that holds `name`: its path and size. /dev/shm always has one.
fn sized_tmpfs(name: &str) -> Option<(&str, u64)> {
    let mut at = name;
    loop {
        if let Some(n) = crate::limits::num(&format!("tmpfs:{at}")) {
            return Some((at, n as u64));
        }
        // Without `size=` a `tmpfs` holds up to half of the physical memory, as on Linux.
        if at != "/dev/shm" && crate::limits::get(&format!("tmpfsown:{at}")).is_some() {
            return Some((at, mounts::physical() / 2));
        }
        if at == "/dev/shm" {
            let size = crate::ram::shared_shm_size().unwrap_or_else(crate::limits::shm_size);
            return Some((at, size));
        }
        at = &at[..at.rfind('/')?];
        if at.is_empty() {
            return None;
        }
    }
}

/// Size and free space of the sized `tmpfs` that holds `name` (for `statfs`).
pub fn tmpfs_space(name: &str) -> Option<(u64, u64)> {
    let (root, size) = sized_tmpfs(name)?;
    Some((size, size.saturating_sub(used_under(root))))
}

/// Bytes in use under a folder (RAM files).
fn used_under(root: &str) -> u64 {
    sum_under(root, RamNode::size)
}

fn sum_under(root: &str, bytes: impl Fn(&Arc<RamNode>) -> u64) -> u64 {
    apart(|t| {
        t.ram
            .paths(&format!("{root}/"))
            .iter()
            .filter_map(|k| match t.ram.get(k) {
                Some(RamEntry::File(n)) => Some(bytes(&n)),
                _ => None,
            })
            .sum()
    })
}

/// Whether `more` bytes still fit in the `tmpfs` at `root`. Adding up every file on each write
/// made creating files quadratic: the last sum plus everything added anywhere since is an upper
/// bound, and the files are only added up again when that bound reaches the size.
fn fits(root: &str, size: u64, more: u64) -> bool {
    let now = crate::ram::growth();
    let known = with(|t| t.usage.get(root).copied());
    if let Some((sum, at)) = known
        && sum.saturating_add(now - at).saturating_add(more) <= size
    {
        return true;
    }
    let sum = used_under(root);
    with(|t| t.usage.insert(root.to_string(), (sum, now)));
    sum.saturating_add(more) <= size
}

/// A write that ends at `end` in a file now `current` bytes long: `RLIMIT_FSIZE` and the
/// size of its `tmpfs` (`size=`, or `shm_size` for /dev/shm) apply.
fn check_size(name: &str, end: u64, current: u64) -> Result<(), i64> {
    if end > crate::limits::fsize() {
        return Err(-EFBIG);
    }
    if end > current
        && let Some((root, size)) = sized_tmpfs(name)
        && !fits(root, size, end - current)
    {
        return Err(-ENOSPC);
    }
    if end > current && sized_tmpfs(name).is_some() {
        charge_files(end - current);
    }
    Ok(())
}

/// Change of the files in memory the OOM killer is told of at once.
const STEP: u64 = 4 << 20;

/// Bytes the writes of this process added to files in memory, and those it took out of them, since it
/// last said what they hold.
static TOOK: AtomicU64 = AtomicU64::new(0);
static GAVE: AtomicU64 = AtomicU64::new(0);
/// Those added since it last waited to be heard.
static UNHEARD: AtomicU64 = AtomicU64::new(0);

/// tmpfs pages are memory of the cgroup, but a file that nobody maps is in no working set: tells
/// the OOM killer, which runs outside, how much the files in memory hold each time a write of
/// `more` bytes makes them grow by a few MiB. A write past what the container may still take is
/// heard before it is done, with all that its process has: Linux kills at that page.
fn charge_files(more: u64) {
    let took = TOOK.load(Ordering::Relaxed).saturating_add(more);
    if took < STEP.min(crate::charge::room()) || !crate::limits::oom_killer_counts() {
        return;
    }
    // Not at every step, which costs, but often enough for the limit.
    let limit = crate::limits::num("memory").unwrap_or(0) as u64;
    let often = (limit / 8).max(2 * STEP).min(crate::charge::room());
    let unheard = UNHEARD.load(Ordering::Relaxed);
    say_files(more, unheard.saturating_add(more) >= often);
}

fn say_files(more: u64, wait: bool) {
    let at = crate::charge::now();
    GAVE.store(0, Ordering::Relaxed);
    TOOK.store(0, Ordering::Relaxed);
    if wait {
        UNHEARD.store(0, Ordering::Relaxed);
    }
    let bytes = crate::ram::written();
    crate::trace!("the files in memory hold {bytes} bytes, and {more} to come");
    crate::charge::files(bytes, at, more, wait);
}

/// A write took `bytes` of memory for a file that is not cache.
pub fn took(bytes: u64) {
    TOOK.fetch_add(bytes, Ordering::Relaxed);
    UNHEARD.fetch_add(bytes, Ordering::Relaxed);
}

/// Bytes the writes of this process added and the OOM killer was not told of.
pub fn unsaid() -> u64 {
    TOOK.load(Ordering::Relaxed)
}

/// A file in memory lost `bytes`, or its last name. Says nothing by itself: the caller may hold
/// the lock of the files.
pub fn gave_back(bytes: u64) {
    GAVE.fetch_add(bytes, Ordering::Relaxed);
}

/// Tells the OOM killer what the files in memory hold, if this process changed it: by a few MiB,
/// or by anything at all when it is the `last` time it can.
pub fn tell_files(last: bool) {
    let step = if last { 1 } else { STEP };
    let changed = [&GAVE, &TOOK].map(|n| n.load(Ordering::Relaxed) >= step);
    if changed.contains(&true) && crate::limits::oom_killer_counts() {
        say_files(0, false);
    }
}

/// Limits of a write to a host file: `RLIMIT_FSIZE`, then the I/O rate.
fn disk_gate(f: &Opened, append: bool, off: Option<u64>, len: usize) -> Result<(), i64> {
    if crate::limits::fsize() != crate::limits::INFINITY {
        let at = match off {
            Some(o) => o,
            None if append => f.metadata().map_or(0, |m| m.len()),
            None => f.position().unwrap_or(0),
        };
        if at + len as u64 > crate::limits::fsize() {
            return Err(-EFBIG);
        }
    }
    crate::limits::throttle(len as u64, true);
    Ok(())
}

/// Metadata of a /proc node. A link follows the target; a descriptor uses the descriptor itself.
fn stat_proc(guest: &str) -> Result<Stat, i64> {
    let ino = ident(Path::new(guest));
    let proc = |mode, size| {
        let (perm, uid, gid) = procfs::permission(guest).unwrap_or((mode & 0o7777, 0, 0));
        Stat {
            dev: meta::DEV_PROC,
            uid,
            gid,
            ..Stat::simple(mode & S_IFMT | perm, size, ino)
        }
    };
    match procfs::lookup(guest) {
        Some(procfs::Entry::File(d)) => {
            // The executable can be executed again through /proc/self/exe.
            if guest.ends_with("/exe") {
                return Ok(Stat {
                    dev: meta::DEV_PROC,
                    ..Stat::simple(S_IFREG | 0o755, d.len() as u64, ino)
                });
            }
            Ok(proc(S_IFREG | 0o444, d.len() as u64))
        }
        // A link for each folder inside: `self/task` has 2 and one more per thread, by which
        // programs know whether they are alone.
        Some(procfs::Entry::Dir(entries)) => Ok(Stat {
            nlink: 2 + entries.iter().filter(|(_, kind)| *kind == DT_DIR).count() as u64,
            ..proc(S_IFDIR | 0o555, 0)
        }),
        Some(procfs::Entry::Link(target)) if !is_proc(&target) => ops::stat_guest(&target),
        Some(procfs::Entry::Fd(n)) => fstat(n),
        _ => Err(-ENOENT),
    }
}

fn proc_folder(entries: Vec<(String, u8)>) -> Vec<Listed> {
    listed([points(), entries].concat())
}

/// Open of a /proc node: generated file, directory, link target or duplicate of
/// /proc/<pid>/fd/N (the same object as the original descriptor, as on Linux).
fn open_proc(guest: &str, flags: u64) -> i64 {
    let name = name_guest(guest);
    if procfs::open_denied(guest) {
        return -EACCES;
    }
    if name.ends_with("/mem") && flags & O_PATH == 0 {
        let Some(real) = procfs::process_of(guest) else {
            return -ENOENT;
        };
        if real != std::process::id() && !procfs::may_attach(real) {
            return -EACCES;
        }
        let o = Object::of_memory(memory::Memory::new(real, name, flags));
        return with(|t| install(&mut t.fds, Fd::Object(o)));
    }
    match procfs::lookup(guest) {
        Some(procfs::Entry::File(data)) => {
            let settable = ["/comm", "/oom_score_adj", "/oom_adj"]
                .iter()
                .any(|f| name.ends_with(f));
            if flags & O_ACCMODE != 0 && name.starts_with("/proc/sys/") {
                // Docker mounts /proc/sys read-only, except for a privileged container.
                if crate::limits::get("privileged").as_deref() != Some("1") {
                    return -EROFS;
                }
            } else if flags & O_ACCMODE != 0 && name.starts_with("/sys/class/leds/") {
                // Docker mounts /sys read-only too.
                if crate::limits::get("privileged").as_deref() != Some("1") {
                    return -EROFS;
                }
                if !crate::input::writable(name.trim_start_matches("/sys/class/")) {
                    return -EACCES;
                }
            } else if flags & O_ACCMODE != 0
                && !(settable && procfs::may_change(guest))
                // A thread's `comm` is for its process whatever its mode says
                // (`proc_tid_comm_permission`).
                && !(guest.contains("/task/") && procfs::own_comm(guest).is_some())
            {
                return -EACCES;
            }
            put_generated(data, name)
        }
        Some(procfs::Entry::Dir(_)) => {
            if flags & O_ACCMODE != 0 {
                return -EISDIR;
            }
            // Read when it is asked for: `/proc/self/fd` has the descriptor opened here.
            folder(name, Vec::new(), None, follow::Anchor::default()).map_or_else(|e| e, put)
        }
        Some(procfs::Entry::Link(target)) if !is_proc(&target) => open(&target, flags),
        // Reopening an O_PATH descriptor opens what it names; a link cannot be opened.
        Some(procfs::Entry::Fd(n)) if flags & O_PATH == 0 && is_path(n) => {
            follow::settle_fd(n);
            let name = with(|t| t.fds.get(n as usize).and_then(Option::as_ref).map(name_of))
                .unwrap_or_default();
            match ops::stat_guest(&name) {
                Ok(s) if s.mode & S_IFMT == S_IFLNK => -ELOOP,
                Ok(_) => open_mode(&name, flags, 0),
                Err(e) => e,
            }
        }
        Some(procfs::Entry::Fd(n)) => reopen(n, flags),
        _ => -ENOENT,
    }
}

/// Open of the file behind descriptor `n`: a description of its own, with the access and the
/// position this open asks for, even if the file has no name any more. What is not a regular
/// file (a pipe, a socket, a terminal) is the same object under another number.
fn reopen(n: u64, flags: u64) -> i64 {
    let node = with(|t| match t.fds.get(n as usize) {
        Some(Some(Fd::Ram { node, name, .. })) if !overlay::eh(node) => {
            Some((Arc::clone(node), name.clone()))
        }
        _ => None,
    });
    if let Some((node, name)) = node {
        let size = node.size();
        if let Err(e) = crate::cred::open("/", flags, || Some(node.meta.stat(size))) {
            return e;
        }
        if flags & O_DIRECTORY != 0 {
            return -ENOTDIR;
        }
        let access = flags & O_ACCMODE;
        if access != 0
            && flags & O_TRUNC != 0
            && let Err(e) = node.set_len(0)
        {
            return e;
        }
        let pos = match node.cursor() {
            Ok(pos) => pos,
            Err(e) => return e,
        };
        let entry = Fd::Ram {
            mark: locks::Mark::ram(node.meta.ino),
            pos,
            node,
            readable: access != O_WRONLY,
            writable: access != 0,
            append: flags & O_APPEND != 0,
            name,
        };
        return put(entry);
    }
    let named = with(|t| match t.fds.get(n as usize) {
        Some(Some(e @ (Fd::File { .. } | Fd::Ram { .. }))) => Some(name_of(e)),
        _ => None,
    });
    if let Some(name) = named
        && let (Ok(here), Ok(there)) = (fstat(n), ops::stat_guest(&name))
        && (here.dev, here.ino) == (there.dev, there.ino)
    {
        return open_mode(&name, flags & !(O_CREAT | O_EXCL), 0);
    }
    with(|t| {
        let copy = match t.fds.get(n as usize) {
            Some(Some(e)) => match clone_entry(e) {
                Ok(c) => c,
                Err(err) => return io_errno(&err),
            },
            _ => return -EBADF,
        };
        install(&mut t.fds, copy)
    })
}

/// fstat: metadata of a descriptor.
pub fn fstat(fd: u64) -> Result<Stat, i64> {
    enum Where {
        Ready(Stat),
        Path(String),
        Again,
    }
    if let Some((stat, name)) = on_file(fd, |h| (h.stat(), h.name.clone())) {
        let Some(s) = stat? else {
            return ops::stat_guest(&name);
        };
        return Ok(match mounts::dev(&name) {
            0 => s,
            dev => Stat { dev, ..s },
        });
    }
    follow::settle_fd(fd);
    let location = with_fd(fd, |entry| match entry {
        // Another thread put a file there since.
        Fd::File { .. } | Fd::Ram { .. } => Where::Again,
        Fd::Mem { data, name, .. } => {
            let (mode, uid, gid) = procfs::permission(name).unwrap_or((0o444, 0, 0));
            Where::Ready(Stat {
                uid,
                gid,
                ..Stat::simple(S_IFREG | mode, data.len() as u64, ident(Path::new(name)))
            })
        }
        // Removed: no name leads to it, and it has no link left.
        Fd::Dir { anchor, .. } if anchor.gone() => Where::Ready(match anchor.node() {
            Some(n) => Stat {
                nlink: 0,
                ..n.meta.stat(4096)
            },
            None => Stat {
                nlink: 0,
                ..Stat::simple(S_IFDIR | 0o755, 4096, anchor.ino())
            },
        }),
        Fd::Dir { name, .. } | Fd::Dev { name, .. } | Fd::Path { name, .. } => {
            Where::Path(name.clone())
        }
        Fd::Object(o) if o.memory().is_some() => Where::Path(o.name()),
        Fd::Object(o) if o.stat_fifo().is_some() => Where::Ready(o.stat_fifo().expect("fifo")),
        Fd::Object(o) if o.device().is_some() => {
            let device = o.device().expect("sound device");
            Where::Ready(sound_stat(&device.name(), device.rdev()))
        }
        Fd::Epoll(_) | Fd::Signals(..) | Fd::Object(_) => Where::Ready(Stat::simple(0o600, 0, 4)),
        Fd::Socket(s) => Where::Ready(Stat::simple(0o140_777, 0, s.ino)),
        Fd::Pty(p) => Where::Ready(pty_stat(p.n, p.master)),
        Fd::Pipe { ino, .. } => Where::Ready(match crate::input::Node::of_ino(*ino) {
            Some(n) => {
                let path = format!("/dev/input/{}", n.name());
                let mut s = Stat::simple(S_IFCHR | 0o666, 0, ident(Path::new(&path)));
                s.rdev = input_rdev(n);
                s
            }
            None => Stat::simple(S_IFIFO | 0o600, 0, *ino),
        }),
        Fd::Stdin => Where::Ready(pipe::stat_default(STD_INPUT_HANDLE, 1)),
        Fd::Stdout => Where::Ready(pipe::stat_default(STD_OUTPUT_HANDLE, 2)),
        Fd::Stderr => Where::Ready(pipe::stat_default(STD_ERROR_HANDLE, 3)),
    })?;
    let mut dev = 0;
    let _ = with_fd(fd, |entry| {
        match entry {
            Fd::Mem { name, .. } => dev = mounts::dev(name),
            // The same device `stat` of the name gives: `ttyname` compares the two.
            Fd::Pty(p) if p.master => dev = mounts::dev("/dev/ptmx"),
            Fd::Pty(_) => dev = mounts::dev("/dev/pts/0"),
            _ => {}
        }
    });
    match location {
        Where::Ready(s) if dev != 0 => Ok(Stat { dev, ..s }),
        Where::Ready(s) => Ok(s),
        Where::Path(c) => ops::stat_guest(&c),
        Where::Again => fstat(fd),
    }
}

/// The lock mark of a descriptor that accepts `flock`/`fcntl`, and what it allows.
fn marked(e: &Fd) -> Option<(&locks::Mark, bool, bool)> {
    match e {
        Fd::File {
            mark,
            readable,
            writable,
            ..
        }
        | Fd::Ram {
            mark,
            readable,
            writable,
            ..
        } => Some((mark, *readable, *writable)),
        Fd::Dir { mark, .. } => Some((mark, true, false)),
        _ => None,
    }
}

/// Has any open description ever been locked? (fork passes the locks to the child)
pub fn has_locks() -> bool {
    with(|t| {
        let mut marks = t.fds.iter().flatten().filter_map(marked);
        marks.any(|m| locks::marked(m.0))
    })
}

/// In the fork child: takes over the locks of the inherited descriptions.
pub fn inherit_locks() {
    with(|t| {
        let marks = t
            .fds
            .iter()
            .flatten()
            .filter_map(|e| marked(e).map(|m| m.0));
        locks::inherit(marks);
    });
}

/// Keeps retrying a lock until it succeeds, without holding the table. `mount` runs with the descriptor.
fn wait_lock(
    fd: u64,
    run_blocking: bool,
    mount: impl Fn(&Fd) -> Result<Option<locks::Request>, i64>,
) -> i64 {
    let mut listening: Option<bell::Listening> = None;
    let mut mask = 0;
    loop {
        // Before the attempt: a release that comes after it rings again.
        if let Some(l) = &listening {
            l.reset();
        }
        let r = with_fd(fd, |entry| match mount(entry)? {
            Some(p) => match marked(entry) {
                Some((m, ..)) => {
                    mask = p.key.bell();
                    m.attempt(p, run_blocking)?;
                    lock_on_server(entry, m, p)
                }
                None => Ok(0),
            },
            // Pipe, socket and console: nobody to contend with.
            None => Ok(0),
        })
        .and_then(|r| r)
        .unwrap_or_else(|e| e);
        if r != -EAGAIN || !run_blocking {
            return r;
        }
        if signals::delivery() || threads::dying() {
            break;
        }
        if let Some(l) = &listening {
            // Who does not ring: a process that died, another host.
            let bells: Vec<_> = l.handles().collect();
            signals::sleep_or(Duration::from_millis(1), &bells);
        } else {
            listening = Some(bell::listen(mask));
        }
    }
    // Interrupted: this process stops being listed as a waiter.
    let _ = with_fd(fd, |entry| {
        if let Some((m, ..)) = marked(entry) {
            m.give_up();
        }
    });
    -ERESTART
}

/// A lock on a server's file is also asked of the server, where other hosts see it.
fn lock_on_server(e: &Fd, m: &locks::Mark, p: locks::Request) -> Result<i64, i64> {
    let Fd::Ram { node, .. } = e else {
        return Ok(0);
    };
    if node.remote() == 0 {
        return Ok(0);
    }
    let owner = m.remote_owner(p.class, node.remote());
    let (lock, write) = (p.write.is_some(), p.write == Some(true));
    match crate::nfs::client::record_lock(node.remote(), owner, p.start, p.end, write, lock) {
        Ok(true) => Ok(0),
        refused => {
            m.attempt(locks::Request { write: None, ..p }, false)?;
            Err(refused.err().unwrap_or(-EAGAIN))
        }
    }
}

/// flock(fd, op).
pub fn flock(fd: u64, op: u64) -> i64 {
    const LOCK_SH: u64 = 1;
    const LOCK_EX: u64 = 2;
    const LOCK_NB: u64 = 4;
    const LOCK_UN: u64 = 8;
    let write = match op & !LOCK_NB {
        LOCK_SH => Some(false),
        LOCK_EX => Some(true),
        LOCK_UN => None,
        _ => return -EINVAL,
    };
    wait_lock(fd, op & LOCK_NB == 0, |entry| {
        let Some((m, ..)) = marked(entry) else {
            return Ok(None);
        };
        let Some(key) = m.key() else {
            return Ok(None);
        };
        let p = locks::Request {
            class: locks::Class::Flock,
            key,
            start: 0,
            end: locks::END,
            write,
        };
        Ok(Some(p))
    })
}

/// x86-64 `struct flock`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Flock {
    pub kind: i16,
    pub from_where: i16,
    pub start: i64,
    pub size: i64,
    pub pid: i32,
}

const F_RDLCK: i16 = 0;
const F_WRLCK: i16 = 1;
const F_UNLCK: i16 = 2;

/// Converts the guest's request into a range of the file.
fn request_of(e: &Fd, f: &Flock, ofd: bool, query: bool) -> Result<locks::Request, i64> {
    let Some((m, read, may_write)) = marked(e) else {
        return Err(-EINVAL);
    };
    let write = match f.kind {
        F_RDLCK => Some(false),
        F_WRLCK => Some(true),
        F_UNLCK if !query => None,
        _ => return Err(-EINVAL),
    };
    if !query && (write == Some(false) && !read || write == Some(true) && !may_write) {
        return Err(-EBADF);
    }
    if ofd && f.pid != 0 {
        return Err(-EINVAL);
    }
    let base = match (f.from_where, e) {
        (0, _) => 0,
        (1, Fd::File { f: file, .. }) => file.position().map_err(|e| io_errno(&e))? as i64,
        (1, Fd::Ram { pos, .. }) => *pos.lock().expect("no error") as i64,
        (2, Fd::File { f: file, .. }) => file.metadata().map_err(|e| io_errno(&e))?.len() as i64,
        (2, Fd::Ram { node, .. }) => node.size() as i64,
        (1 | 2, _) => 0,
        _ => return Err(-EINVAL),
    };
    let start = base.checked_add(f.start).ok_or(-EOVERFLOW)?;
    // Length 0 goes to infinity; negative is the range before the start.
    let (start, end) = match f.size {
        0 => (start, locks::END),
        n if n > 0 => (start, start.saturating_add(n - 1) as u64),
        n => (start.checked_add(n).ok_or(-EINVAL)?, (start - 1) as u64),
    };
    if start < 0 {
        return Err(-EINVAL);
    }
    Ok(locks::Request {
        class: if ofd {
            locks::Class::Ofd
        } else {
            locks::Class::Posix
        },
        key: m.key().ok_or(-EINVAL)?,
        start: start as u64,
        end,
        write,
    })
}

/// `F_SETLK`, `F_SETLKW` and the OFD ones.
pub fn lock_record(fd: u64, f: Flock, ofd: bool, run_blocking: bool) -> i64 {
    wait_lock(fd, run_blocking, |e| {
        request_of(e, &f, ofd, false).map(Some)
    })
}

/// `F_GETLK`: fills `f` with the lock that would block the request, or `F_UNLCK`.
pub fn query_registry(fd: u64, f: &mut Flock, ofd: bool) -> i64 {
    with_fd(fd, |e| {
        let p = request_of(e, f, ofd, true)?;
        let Some((m, ..)) = marked(e) else {
            return Err(-EINVAL);
        };
        match m.query(p) {
            None => f.kind = F_UNLCK,
            Some(c) => {
                *f = Flock {
                    kind: if c.write { F_WRLCK } else { F_RDLCK },
                    from_where: 0,
                    start: c.start as i64,
                    size: if c.end == locks::END {
                        0
                    } else {
                        (c.end - c.start + 1) as i64
                    },
                    pid: c.pid.map_or(-1, |p| crate::tree::virt(p) as i32),
                };
            }
        }
        Ok(0)
    })
    .and_then(|r| r)
    .unwrap_or_else(|e| e)
}

/// Source of a file mapping: NT section of the file itself, or the temp FS node.
#[derive(Clone)]
pub enum MapSrc {
    File(Arc<Opened>),
    Ram(Arc<RamNode>),
}

/// Mapping source for an open descriptor. A disk file gets its own handle, which
/// stays valid after `close` (`shared && writable` requires write access, as on Linux: EACCES).
pub fn map_source(fd: u64, shared: bool, writable: bool) -> Result<MapSrc, i64> {
    overlay::ensure(fd)?;
    if is_path(fd) {
        return Err(-EBADF);
    }
    on_file(fd, |h| h.source(shared, writable)).unwrap_or(Err(-EBADF))
}

/// `MADV_REMOVE` on a disk file: returns the blocks of the range, which then reads as zeros.
pub fn punch_mapped(f: &File, off: u64, n: u64) -> Result<(), i64> {
    // As on Linux, the hole does not grow the file.
    let size = f.metadata().map_err(|e| io_errno(&e))?.len();
    let n = n.min(size.saturating_sub(off));
    if n == 0 {
        return Ok(());
    }
    crate::mm::with_disk_loose(|| disk::punch_open(f, off, n)).map_err(|e| io_errno(&e))
}

/// Where a private copy of a file came from. Valid after the descriptor's `close`, like the
/// mapping on Linux, which holds the file.
pub enum Source {
    Disk(Arc<Opened>),
    Ram(Arc<RamNode>),
    Generated(Vec<u8>),
}

impl Source {
    /// Reads at `off` until `buf` is full or the file ends; the rest of `buf` stays as it was.
    pub fn read(&self, off: u64, buf: &mut [u8]) -> Result<(), i64> {
        let mut done = 0;
        while done < buf.len() {
            let pos = off + done as u64;
            let n = match self {
                Source::Disk(f) => f.read_at(pos, &mut buf[done..]).map_err(|e| io_errno(&e))?,
                Source::Ram(node) => node.read_checked(pos, &mut buf[done..])?,
                Source::Generated(data) => {
                    let start = (pos as usize).min(data.len());
                    let n = (buf.len() - done).min(data.len() - start);
                    buf[done..done + n].copy_from_slice(&data[start..start + n]);
                    n
                }
            };
            if n == 0 {
                break;
            }
            done += n;
        }
        Ok(())
    }
}

/// Read source of a descriptor, for the private mmap.
pub fn source(fd: u64) -> Result<Source, i64> {
    let of_file = on_file(fd, |h| match &h.what {
        _ if !h.readable => Err(-EBADF),
        Regular::Disk(f) => {
            cache_release(&h.name)?;
            f.duplicate().map(Source::Disk).map_err(|e| io_errno(&e))
        }
        Regular::Ram(node, _) => Ok(Source::Ram(Arc::clone(node))),
    });
    if let Some(r) = of_file {
        return r;
    }
    with_fd(fd, |entry| match entry {
        Fd::Mem { data, .. } => Ok(Source::Generated(data.to_vec())),
        Fd::Dev { .. } => Err(-ENODEV),
        _ => Err(-EBADF),
    })?
}

/// pread: reads at `off` without touching the descriptor's position.
pub fn pread(fd: u64, off: u64, buf: &mut [u8]) -> Result<usize, i64> {
    let mut r = pread_fd(fd, off, buf);
    if r == Err(-EBADF)
        && let Some(o) = object(fd)
        && let Some(m) = o.memory()
    {
        r = m.read_at(off, buf);
    }
    if matches!(r, Ok(n) if n > 0) {
        watch_fd(fd, inotify::IN_ACCESS);
    }
    r
}

fn pread_fd(fd: u64, off: u64, buf: &mut [u8]) -> Result<usize, i64> {
    if let Some(r) = on_file(fd, |h| h.read(Some(off), buf)) {
        return r;
    }
    with_fd(fd, |entry| match entry {
        Fd::Dev { dev, .. } => Ok(read_device(*dev, buf)),
        Fd::Mem { data, .. } => {
            let start = (off as usize).min(data.len());
            let n = buf.len().min(data.len() - start);
            buf[..n].copy_from_slice(&data[start..start + n]);
            Ok(n)
        }
        _ => Err(-EBADF),
    })?
}

/// The size of `in_fd`, if it is a readable disk or memory file and `out_fd` is `/dev/null`:
/// what `sendfile` moves between them needs no copy, as on Linux.
pub fn discardable(out_fd: u64, in_fd: u64) -> Option<u64> {
    let null = with_fd(out_fd, |e| matches!(e, Fd::Dev { dev: Dev::Null, .. }));
    let file = with_fd(in_fd, |e| {
        matches!(
            e,
            Fd::File { readable: true, .. } | Fd::Ram { readable: true, .. }
        )
    });
    if null != Ok(true) || file != Ok(true) {
        return None;
    }
    let st = fstat(in_fd).ok()?;
    (st.mode & S_IFMT == S_IFREG).then_some(st.size)
}

/// Moves the position of `fd` past `len` bytes that the caller then reads or writes at the place
/// this gives, in as many steps as it likes: nobody else gets the same ones. None for what has no
/// such place: what is not a regular file, and a write that goes to the end.
pub fn claim(fd: u64, len: u64, write: bool) -> Result<Option<u64>, i64> {
    on_file(fd, |h| h.claim(len, write)).unwrap_or(Ok(None))
}

/// Whether `fd` is a regular file whose writes go to the end.
pub fn appends(fd: u64) -> bool {
    on_file(fd, |h| h.append) == Some(true)
}

pub fn lseek(fd: u64, off: i64, whence: u64) -> i64 {
    if let Some(r) = on_file(fd, |h| h.seek(off, whence)) {
        return r.map_or_else(|e| e, |p| p as i64);
    }
    with_fd(fd, |entry| match entry {
        Fd::Mem { data, pos, .. } => {
            let mut pos = pos.lock().expect("no error");
            let base = match whence {
                0 => 0,
                1 => *pos as i64,
                2 => data.len() as i64,
                _ => return -EINVAL,
            };
            match base.checked_add(off) {
                Some(np) if np >= 0 => {
                    *pos = np as u64;
                    np
                }
                _ => -EINVAL,
            }
        }
        // rewinddir/seekdir: the position is the entry index.
        Fd::Dir { pos, .. } => {
            let mut pos = pos.lock().expect("no error");
            let mut place = Place::of(*pos);
            let base = match whence {
                0 => 0,
                1 => i64::from(place.next),
                _ => return -EINVAL,
            };
            let np = match base.checked_add(off) {
                Some(np) if np >= 0 => np,
                _ => return -EINVAL,
            };
            // Not when it only asks for the position.
            if np == 0 && (whence == 0 || place.next != 0) {
                place.round = place.round.wrapping_add(1);
            }
            place.next = u32::try_from(np).unwrap_or(u32::MAX);
            *pos = place.number();
            np
        }
        Fd::Dev { .. } => 0,
        Fd::Object(o) => o.memory().map_or(-ESPIPE, |m| m.seek(off, whence)),
        _ => -ESPIPE,
    })
    .unwrap_or_else(|e| e)
}

/// Copy of a descriptor (dup). Host files share the cursor, as on Linux.
fn clone_entry(e: &Fd) -> io::Result<Fd> {
    Ok(match e {
        Fd::Pipe {
            f,
            write,
            without_wait,
            ino,
        } => Fd::Pipe {
            f: Arc::clone(f),
            write: *write,
            without_wait: Arc::clone(without_wait),
            ino: *ino,
        },
        Fd::Path {
            name,
            flags,
            cred,
            anchor,
        } => Fd::Path {
            name: name.clone(),
            flags: *flags,
            cred: *cred,
            anchor: anchor.clone(),
        },
        Fd::Stdin => Fd::Stdin,
        Fd::Stdout => Fd::Stdout,
        Fd::Stderr => Fd::Stderr,
        Fd::File {
            mark,
            f,
            name,
            append,
            readable,
            writable,
        } => {
            let f = f.duplicate()?;
            Fd::File {
                mark: mark.duplicate(Some(&f)),
                f,
                name: name.clone(),
                append: *append,
                readable: *readable,
                writable: *writable,
            }
        }
        Fd::Dir {
            mark,
            listing,
            pos,
            name,
            anchor,
        } => Fd::Dir {
            mark: mark.duplicate(None),
            listing: Arc::clone(listing),
            pos: Arc::clone(pos),
            name: name.clone(),
            anchor: anchor.clone(),
        },
        Fd::Mem { data, pos, name } => Fd::Mem {
            data: Arc::clone(data),
            pos: Arc::clone(pos),
            name: name.clone(),
        },
        Fd::Epoll(c) => Fd::Epoll(Arc::clone(c)),
        Fd::Signals(m, n) => Fd::Signals(Arc::clone(m), Arc::clone(n)),
        Fd::Socket(s) => Fd::Socket(Arc::clone(s)),
        Fd::Pty(p) => Fd::Pty(Arc::clone(p)),
        Fd::Object(o) => Fd::Object(Arc::clone(o)),
        Fd::Dev { dev, name } => Fd::Dev {
            dev: *dev,
            name: name.clone(),
        },
        Fd::Ram {
            node,
            pos,
            mark,
            readable,
            writable,
            append,
            name,
        } => Fd::Ram {
            node: Arc::clone(node),
            pos: Arc::clone(pos),
            mark: mark.duplicate(None),
            readable: *readable,
            writable: *writable,
            append: *append,
            name: name.clone(),
        },
    })
}

/// dup / F_DUPFD: copies `fd` to the lowest free descriptor >= `min`.
pub fn dup(fd: u64, min: u64) -> i64 {
    with(|t| {
        let copy = match t.fds.get(fd as usize) {
            Some(Some(e)) => match clone_entry(e) {
                Ok(c) => c,
                Err(err) => return io_errno(&err),
            },
            _ => return -EBADF,
        };
        let min = min as usize;
        let socket = matches!(copy, Fd::Socket(_));
        let i = if let Some(i) = (min..t.fds.len()).find(|&i| t.fds[i].is_none()) {
            t.fds[i] = Some(copy);
            i
        } else {
            let i = min.max(t.fds.len());
            if i >= max_fds() {
                return -EMFILE;
            }
            t.fds.resize_with(i, || None);
            t.fds.push(Some(copy));
            i
        };
        t.cloexec.remove(&i);
        if socket {
            announce_sockets(&t.fds);
        }
        i as i64
    })
}

/// dup2(old, new): copies `old` to `new`, closing what was at `new`.
pub fn dup2(old: u64, new: u64) -> i64 {
    let mut replaced = None;
    let r = with(|t| {
        let copy = match t.fds.get(old as usize) {
            Some(Some(e)) => match clone_entry(e) {
                Ok(c) => c,
                Err(err) => return io_errno(&err),
            },
            _ => return -EBADF,
        };
        let n = new as usize;
        if n >= max_fds() {
            return -EBADF;
        }
        if t.fds.len() <= n {
            t.fds.resize_with(n + 1, || None);
        }
        let socket = matches!(copy, Fd::Socket(_)) || matches!(t.fds[n], Some(Fd::Socket(_)));
        replaced = t.fds[n].replace(copy);
        t.cloexec.remove(&n);
        if replaced.is_some() && old != new {
            wait::forget(t, new);
        }
        if socket {
            announce_sockets(&t.fds);
        }
        n as i64
    });
    released(replaced);
    r
}

/// If `fd` is the guest's console (stdout=1 or stderr=2 in the table), returns the handle number.
pub fn console_of(fd: u64) -> Option<u32> {
    with_fd(fd, |entry| match entry {
        Fd::Stdout => Some(1),
        Fd::Stderr => Some(2),
        _ => None,
    })
    .ok()
    .flatten()
}

/// Access flags for F_GETFL.
pub fn getfl(fd: u64) -> Result<u64, i64> {
    with_fd(fd, |entry| {
        // No access: only the kind of descriptor, and what its open asked of the name.
        if let Fd::Path { flags, .. } = entry {
            return *flags;
        }
        if let Some(mark) = description(entry)
            && mark.path()
        {
            return mark.path_flags();
        }
        let mut free_slot = false;
        let (r, w, a) = match entry {
            Fd::File {
                readable,
                writable,
                append,
                ..
            }
            | Fd::Ram {
                readable,
                writable,
                append,
                ..
            } => (*readable, *writable, *append),
            Fd::Pipe {
                write,
                without_wait,
                ..
            } => {
                free_slot = without_wait.load(Ordering::Relaxed);
                (!*write, *write, false)
            }
            Fd::Socket(s) => {
                free_slot = s.without_wait.load(Ordering::Relaxed);
                (true, true, false)
            }
            Fd::Signals(_, without_wait) => {
                free_slot = without_wait.load(Ordering::Relaxed);
                (true, true, false)
            }
            Fd::Object(o) => {
                free_slot = o.without_wait.load(Ordering::Relaxed);
                let (read, write) = o.access();
                (read, write, false)
            }
            Fd::Pty(p) => {
                free_slot = p.without_wait.load(Ordering::Relaxed);
                (true, true, false)
            }
            Fd::Stdin | Fd::Dir { .. } | Fd::Mem { .. } => (true, false, false),
            Fd::Path { flags, .. } => return *flags,
            Fd::Stdout | Fd::Stderr | Fd::Dev { .. } | Fd::Epoll(_) => (true, true, false),
        };
        let acc = match (r, w) {
            (true, true) => O_RDWR,
            (false, true) => O_WRONLY,
            _ => 0,
        };
        let signals = if sigio::is_async(fd) { O_ASYNC } else { 0 };
        // x86-64 puts O_LARGEFILE in every open, and memfd_create too: what has no name (an
        // anonymous pipe, a socket, the container's streams) was made by neither.
        let large = match entry {
            Fd::File { .. }
            | Fd::Ram { .. }
            | Fd::Dir { .. }
            | Fd::Mem { .. }
            | Fd::Dev { .. }
            | Fd::Pty(_) => O_LARGEFILE,
            // FIFOs, sound and input devices.
            Fd::Pipe { .. } | Fd::Object(_) if name_of(entry).starts_with('/') => O_LARGEFILE,
            _ => 0,
        };
        acc | large
            | signals
            | if a { O_APPEND } else { 0 }
            | if free_slot { O_NONBLOCK } else { 0 }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(prefixes: &[&str]) -> Table {
        let list: Vec<String> = prefixes.iter().map(|p| p.to_string()).collect();
        new_table(PathBuf::from("root"), &list)
    }

    #[test]
    fn a_synchronous_open_writes_through() {
        use std::os::windows::io::AsRawHandle;
        /// FILE_MODE_INFORMATION.
        fn write_through(f: &File) -> bool {
            let mut mode = 0u32;
            // SAFETY: `mode` is the FILE_MODE_INFORMATION and lives during the call.
            let status = unsafe {
                let mut io = std::mem::zeroed();
                disk::NtQueryInformationFile(
                    f.as_raw_handle() as _,
                    &mut io,
                    (&raw mut mode).cast(),
                    4,
                    16,
                )
            };
            status == 0 && mode & 2 != 0
        }
        let path = std::env::temp_dir().join(format!("elfo-dsync-{}", std::process::id()));
        // The first open creates the file, the second finds it.
        for flags in [O_WRONLY | O_CREAT | O_DSYNC, O_RDWR | O_DSYNC] {
            assert!(write_through(&open_disk(&path, flags, 0o644).unwrap()));
        }
        assert!(!write_through(&open_disk(&path, O_WRONLY, 0o644).unwrap()));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn norm_removes_dot_and_repeated_slashes() {
        assert_eq!(norm("/tmp//a/./b").as_deref(), Some("/tmp/a/b"));
        assert_eq!(norm("/").as_deref(), Some("/"));
        assert_eq!(norm("/tmp/../etc"), None);
    }

    #[test]
    fn ram_only_takes_the_whole_prefix() {
        let t = table(&["/tmp"]);
        assert_eq!(ram_key(&t, "/tmp/x").as_deref(), Some("/tmp/x"));
        assert_eq!(ram_key(&t, "/tmp").as_deref(), Some("/tmp"));
        // "/tmpx" is another name, not inside /tmp.
        assert_eq!(ram_key(&t, "/tmpx/y"), None);
        assert_eq!(ram_key(&t, "/etc/passwd"), None);
        assert_eq!(ram_key(&t, "/tmp/../etc"), None);
    }

    #[test]
    fn ram_directory_lists_only_direct_children() {
        let t = table(&["/tmp"]);
        let dir = RamEntry::Dir(RamNode::with_mode(S_IFDIR | 0o755).unwrap());
        t.ram.insert("/tmp/a".into(), dir).unwrap();
        t.ram
            .insert(
                "/tmp/a/b.txt".into(),
                RamEntry::File(RamNode::new().unwrap()),
            )
            .unwrap();
        t.ram
            .insert("/tmp/c".into(), RamEntry::File(RamNode::new().unwrap()))
            .unwrap();
        assert!(ram_is_dir(&t, "/tmp"));
        assert!(ram_is_dir(&t, "/tmp/a"));
        assert!(!ram_is_dir(&t, "/tmp/c"));
        let names: Vec<_> = ram_list(&t, "/tmp").into_iter().map(|e| e.name).collect();
        assert_eq!(names, [".", "..", "a", "c"]);
    }

    #[test]
    fn names_forbidden_on_ntfs_do_not_leave_the_root() {
        let p = resolve(Path::new("root"), "/C:/a\\..\\b").unwrap();
        assert!(p.starts_with("root"));
        assert_eq!(p.components().count(), 3);
        assert_eq!(host_name(&name_host("12:30?")), "12:30?");
    }

    #[test]
    fn host_names_never_climb() {
        let base = Path::new("base");
        for rel in ["a/..\\x", "a/.. ", "a/.. .", "...", "C:\\x", "a/b. "] {
            let p = host_join(base, rel).unwrap();
            assert!(p.starts_with(base), "{rel}");
            let last = p.file_name().unwrap().to_string_lossy().into_owned();
            assert!(
                !last.ends_with(['.', ' ']) && !last.contains('\\'),
                "{rel}: {last}"
            );
            assert_eq!(host_name(&last), rel.rsplit('/').next().unwrap());
        }
        assert!(host_join(base, "a/../../x").is_err());
        assert_eq!((name_host("."), name_host("..")), (".".into(), "..".into()));
    }

    #[test]
    fn ram_write_extends_with_zeros_and_reads_back() {
        let n = RamNode::new().unwrap();
        assert_eq!(n.write_at(2, b"ab"), Ok(2));
        assert_eq!(n.size(), 4);
        let mut buf = [0u8; 4];
        assert_eq!(n.read_at(0, &mut buf), 4);
        assert_eq!(buf, [0, 0, b'a', b'b']);
        let pos = Cursor::new().unwrap();
        *pos.lock().unwrap() = 3;
        let mut one = [0u8; 4];
        assert_eq!(ram_read(&n, &pos, &mut one), Ok(1));
        assert_eq!(one[0], b'b');
        assert_eq!(*pos.lock().unwrap(), 4);
    }
}
