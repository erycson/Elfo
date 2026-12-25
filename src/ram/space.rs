//! The temp FS namespace: guest path -> file, in order, in the common memory.

use super::RamNode;
use super::common::{self, Vector};
use crate::files::{S_IFDIR, S_IFLNK, S_IFMT};
use crate::sys::errno::{EEXIST, ENOENT, ENOMEM};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

/// In a shared IPC namespace: the list that holds /dev/shm, and its size.
static SHM: AtomicU64 = AtomicU64::new(0);
static SHM_SIZE: AtomicU64 = AtomicU64::new(0);

/// The `tmpfs` volumes mounted: where, and the list of their files, whose paths are relative to
/// the volume ("/" is its folder). The longest mount point first.
static MOUNTS: OnceLock<Vec<(String, u64)>> = OnceLock::new();

fn mounts() -> &'static [(String, u64)] {
    MOUNTS.get().map_or(&[], Vec::as_slice)
}

/// The volume that holds `path`, and the path inside it.
fn mounted(path: &str) -> Option<(&'static (String, u64), &str)> {
    mounts()
        .iter()
        .find_map(|m| match path.strip_prefix(m.0.as_str()) {
            Some("") => Some((m, "/")),
            Some(rest) if rest.starts_with('/') => Some((m, rest)),
            _ => None,
        })
}

/// The size of the /dev/shm that another container of the IPC namespace mounted.
pub fn shared_shm_size() -> Option<u64> {
    Some(SHM_SIZE.load(Ordering::Relaxed)).filter(|&n| n != 0)
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Name {
    text: u64,
    len: u64,
    no: u64,
}

impl Name {
    fn path<'a>(&self) -> &'a [u8] {
        // SAFETY: block of `len` bytes written at insertion.
        unsafe { std::slice::from_raw_parts(self.text as *const u8, self.len as usize) }
    }
}

/// What a name is.
pub enum RamEntry {
    File(Arc<RamNode>),
    Dir(Arc<RamNode>),
    Link(Arc<RamNode>, String),
}

impl RamEntry {
    pub fn no(&self) -> &Arc<RamNode> {
        match self {
            RamEntry::File(n) | RamEntry::Dir(n) | RamEntry::Link(n, _) => n,
        }
    }
}

fn input(no: u64) -> RamEntry {
    let n = RamNode::open(no);
    // SAFETY: named node, hence alive.
    let mode = n.meta.attr().mode;
    match mode & S_IFMT {
        S_IFDIR => RamEntry::Dir(n),
        S_IFLNK => {
            let target = n.target();
            RamEntry::Link(n, target)
        }
        _ => RamEntry::File(n),
    }
}

/// A namespace: the sorted list, in the common memory.
#[derive(Clone, Copy)]
pub struct Space(u64);

impl Space {
    pub fn new() -> Space {
        let _t = common::lock();
        Space(common::sure(|| common::allocate(size_of::<Vector>())))
    }

    /// Makes /dev/shm the IPC namespace's: the first container's is everyone's.
    pub fn share_shm(self, size: u64) {
        let (at, size) = common::shm(self.0, size);
        SHM.store(at, Ordering::Relaxed);
        SHM_SIZE.store(size, Ordering::Relaxed);
    }

    /// The list where `path` lives, and its name there.
    fn of(self, path: &str) -> (Space, &str) {
        if let Some((m, inside)) = mounted(path) {
            return (Space(m.1), inside);
        }
        let at = match SHM.load(Ordering::Relaxed) {
            0 => self,
            at if path.starts_with("/dev/shm/") => Space(at),
            _ => self,
        };
        (at, path)
    }

    /// Mounts the volumes, once: each path with the list that holds its files.
    pub fn mount(mut volumes: Vec<(String, Space)>) {
        volumes.sort_by_key(|v| std::cmp::Reverse(v.0.len()));
        let _ = MOUNTS.set(volumes.into_iter().map(|(p, s)| (p, s.0)).collect());
    }

    /// Where `path` is in a volume that other containers can mount: the address of its heap and
    /// the path inside it ("" for its folder).
    pub fn shared(path: &str) -> Option<(u64, &str)> {
        let (volume, rest) = mounted(path)?;
        let base = common::heap_base(volume.1)?;
        Some((base, if rest == "/" { "" } else { rest }))
    }

    /// The list of a volume whose heap is at `base`, and whether it was just created, empty.
    pub fn volume(base: u64) -> (Space, bool) {
        let _t = common::lock();
        let root = common::volume_root(base);
        // SAFETY: header field, with the lock held.
        unsafe {
            let fresh = *root == 0;
            if fresh {
                *root = common::sure(|| common::allocate_by(base, size_of::<Vector>()));
            }
            (Space(*root), fresh)
        }
    }

    /// Whether `path` is the mount point of a volume.
    pub fn is_mount(path: &str) -> bool {
        mounts().iter().any(|m| m.0 == path)
    }

    /// Whether the two paths are in the same mounted volume, or both in none.
    pub fn same_mount(a: &str, b: &str) -> bool {
        mounted(a).map(|m| m.0.1) == mounted(b).map(|m| m.0.1)
    }

    /// A new file in this list's memory.
    pub fn file(self, mode: u32) -> Result<Arc<RamNode>, i64> {
        RamNode::near(self.0, mode)
    }

    /// A new file for a name at `path`: in the memory of the volume there, if there is one.
    pub fn node(self, path: &str, mode: u32) -> Result<Arc<RamNode>, i64> {
        match mounted(path) {
            Some((m, _)) => Space(m.1).file(mode),
            None => RamNode::with_mode(mode),
        }
    }

    fn list<'a>(&self) -> &'a mut Vector {
        // SAFETY: block the size of a Vector, zeroed at birth; used with the lock held.
        unsafe { &mut *(self.0 as *mut Vector) }
    }

    /// Position of the path, or where it would go in.
    fn search(&self, path: &[u8]) -> Result<usize, usize> {
        // SAFETY: the list is of `Name`.
        unsafe { self.list().slice::<Name>() }.binary_search_by(|n| n.path().cmp(path))
    }

    fn name(&self, i: usize) -> Name {
        // SAFETY: same; `i` within the list.
        (unsafe { self.list().slice::<Name>() })[i]
    }

    pub fn get(&self, path: &str) -> Option<RamEntry> {
        crate::nfs::client::refresh(path);
        self.local_get(path)
    }

    /// What the namespace has, without asking a server.
    pub fn local_get(&self, path: &str) -> Option<RamEntry> {
        let _t = common::lock();
        let (space, path) = self.of(path);
        let i = space.search(path.as_bytes()).ok()?;
        Some(input(space.name(i).no))
    }

    pub fn contains_key(&self, path: &str) -> bool {
        crate::nfs::client::refresh(path);
        let _t = common::lock();
        let (space, path) = self.of(path);
        space.search(path.as_bytes()).is_ok()
    }

    /// Gives the file the name `path`, if nothing has it: of several processes that create one
    /// name at once, a single one does, and the others get EEXIST.
    pub fn add(&self, path: String, e: RamEntry) -> Result<(), i64> {
        let _t = common::lock();
        let (space, inside) = self.of(&path);
        if space.search(inside.as_bytes()).is_ok() {
            return Err(-EEXIST);
        }
        self.insert(path, e)
    }

    /// Moves a name, and returns what had the new one: nobody sees either of them missing in
    /// between. Without `replace`, a new name that is taken is EEXIST.
    pub fn rename(&self, from: &str, to: String, replace: bool) -> Result<Option<RamEntry>, i64> {
        let _t = common::lock();
        let old = self.local_get(&to);
        if old.is_some() && !replace {
            return Err(-EEXIST);
        }
        let e = self.local_get(from).ok_or(-ENOENT)?;
        self.insert(to, e)?;
        self.remove(from);
        Ok(old)
    }

    /// Gives the file the name `path` (taking it from whoever had it).
    pub fn insert(&self, path: String, e: RamEntry) -> Result<(), i64> {
        let _t = common::lock();
        let no = e.no();
        let (space, inside) = self.of(&path);
        let b = inside.as_bytes();
        match space.search(b) {
            Ok(i) => {
                no.name(true);
                let stale = space.name(i);
                // SAFETY: list of `Name`; `i` exists.
                (unsafe { space.list().slice::<Name>() })[i].no = no.number();
                RamNode::open(stale.no).name(false);
            }
            Err(i) => {
                space.list().room::<Name>(1).ok_or(-ENOMEM)?;
                let text = common::allocate_by(space.0, b.len()).ok_or(-ENOMEM)?;
                // SAFETY: new block of at least `b.len()` bytes.
                unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), text as *mut u8, b.len()) };
                let name = Name {
                    text,
                    len: b.len() as u64,
                    no: no.number(),
                };
                space.list().insert(i, name).ok_or(-ENOMEM)?;
                no.name(true);
            }
        }
        Ok(())
    }

    /// Removes the name. The file lives as long as the returned one (or another open one) exists.
    pub fn remove(&self, path: &str) -> Option<RamEntry> {
        let _t = common::lock();
        let (space, path) = self.of(path);
        let i = space.search(path.as_bytes()).ok()?;
        let name = space.name(i);
        let e = input(name.no);
        space.list().remove::<Name>(i);
        common::release(name.text, name.len as usize);
        e.no().name(false);
        Some(e)
    }

    /// Paths that start with `prefix`, in order.
    /// What is directly in the directory `prefix` (ending in "/"): the names, without it, and the
    /// entries. Costs by what is there, not by what is below: a subtree is jumped over.
    pub fn children(&self, prefix: &str) -> Vec<(String, RamEntry)> {
        crate::nfs::client::refresh_dir(prefix);
        self.local_children(prefix)
    }

    /// The same, without asking a server.
    pub fn local_children(&self, prefix: &str) -> Vec<(String, RamEntry)> {
        let _t = common::lock();
        let (space, inside) = self.of(prefix);
        // SAFETY: list of `Name`, not changed while the lock is held.
        let names = unsafe { space.list().slice::<Name>() };
        let at = |p: &[u8], from: usize| {
            from + names[from..]
                .binary_search_by(|n| n.path().cmp(p))
                .unwrap_or_else(|i| i)
        };
        let p = inside.as_bytes();
        let mut i = at(p, 0);
        let mut found = Vec::new();
        while let Some(n) = names.get(i).filter(|n| n.path().starts_with(p)) {
            let name = &n.path()[p.len()..];
            match name.iter().position(|&b| b == b'/') {
                // All of "child/..." is before "child0": '0' follows '/'.
                Some(slash) => {
                    let mut past = [p, &name[..slash]].concat();
                    past.push(b'/' + 1);
                    i = at(&past, i + 1);
                }
                None => {
                    if !name.is_empty() {
                        let name = String::from_utf8_lossy(name).into_owned();
                        // The folder under a mount point shows as the volume's.
                        let child = format!("{prefix}{name}");
                        let under = mounted(&child).filter(|m| m.1 == "/");
                        let entry = match under {
                            Some((m, _)) => {
                                let volume = Space(m.1);
                                volume.search(b"/").ok().map(|i| input(volume.name(i).no))
                            }
                            None => Some(input(n.no)),
                        };
                        found.extend(entry.map(|e| (name, e)));
                    }
                    i += 1;
                }
            }
        }
        found
    }

    pub fn paths(&self, prefix: &str) -> Vec<String> {
        let _t = common::lock();
        let under = |space: Space, p: &[u8]| {
            let begin = space.search(p).unwrap_or_else(|i| i);
            // SAFETY: list of `Name`.
            (unsafe { space.list().slice::<Name>() })[begin..]
                .iter()
                .map(Name::path)
                .take_while(|c| c.starts_with(p))
                .map(|c| String::from_utf8_lossy(c).into_owned())
                .collect::<Vec<String>>()
        };
        let (space, inside) = self.of(prefix);
        let mut found = under(space, inside.as_bytes());
        // In a volume, the names are relative to it.
        if let Some((m, _)) = mounted(prefix) {
            for path in &mut found {
                *path = match path.as_str() {
                    "/" => m.0.clone(),
                    inside => format!("{}{inside}", m.0),
                };
            }
        }
        // And those of the volumes mounted below the prefix.
        let mut below = false;
        for m in mounts().iter().filter(|m| m.0.starts_with(prefix)) {
            below = true;
            let inside = under(Space(m.1), b"/").into_iter().filter(|p| p != "/");
            found.extend(inside.map(|p| format!("{}{p}", m.0)));
        }
        if below {
            found.sort_unstable();
            found.dedup();
        }
        found
    }
}
