//! The temp FS namespace: guest path -> file, in order, in the common memory.

use super::common::{self, Vector};
use super::{Node, RamNode};
use crate::files::{S_IFDIR, S_IFLNK, S_IFMT};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// In a shared IPC namespace: the list that holds /dev/shm, and its size.
static SHM: AtomicU64 = AtomicU64::new(0);
static SHM_SIZE: AtomicU64 = AtomicU64::new(0);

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
    let mode = unsafe { (*(no as *const Node)).attr.mode };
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
        Space(common::allocate(size_of::<Vector>()).expect("common memory"))
    }

    /// Makes /dev/shm the IPC namespace's: the first container's is everyone's.
    pub fn share_shm(self, size: u64) {
        let (at, size) = common::shm(self.0, size);
        SHM.store(at, Ordering::Relaxed);
        SHM_SIZE.store(size, Ordering::Relaxed);
    }

    /// The list where `path` lives.
    fn of(self, path: &str) -> Space {
        match SHM.load(Ordering::Relaxed) {
            0 => self,
            at if path.starts_with("/dev/shm/") => Space(at),
            _ => self,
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
        let _t = common::lock();
        let space = self.of(path);
        let i = space.search(path.as_bytes()).ok()?;
        Some(input(space.name(i).no))
    }

    pub fn contains_key(&self, path: &str) -> bool {
        let _t = common::lock();
        self.of(path).search(path.as_bytes()).is_ok()
    }

    /// Gives the file the name `path` (taking it from whoever had it).
    pub fn insert(&self, path: String, e: RamEntry) {
        let _t = common::lock();
        let no = e.no();
        no.name(true);
        let b = path.as_bytes();
        let space = self.of(&path);
        match space.search(b) {
            Ok(i) => {
                let stale = space.name(i);
                // SAFETY: list of `Name`; `i` exists.
                (unsafe { space.list().slice::<Name>() })[i].no = no.no;
                RamNode::open(stale.no).name(false);
            }
            Err(i) => {
                let text = common::allocate(b.len()).expect("common memory");
                // SAFETY: new block of at least `b.len()` bytes.
                unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), text as *mut u8, b.len()) };
                let name = Name {
                    text,
                    len: b.len() as u64,
                    no: no.no,
                };
                space.list().insert(i, name).expect("common memory");
            }
        }
    }

    /// Removes the name. The file lives as long as the returned one (or another open one) exists.
    pub fn remove(&self, path: &str) -> Option<RamEntry> {
        let _t = common::lock();
        let space = self.of(path);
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
        let _t = common::lock();
        let space = self.of(prefix);
        // SAFETY: list of `Name`, not changed while the lock is held.
        let names = unsafe { space.list().slice::<Name>() };
        let at = |p: &[u8], from: usize| {
            from + names[from..]
                .binary_search_by(|n| n.path().cmp(p))
                .unwrap_or_else(|i| i)
        };
        let p = prefix.as_bytes();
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
                        found.push((String::from_utf8_lossy(name).into_owned(), input(n.no)));
                    }
                    i += 1;
                }
            }
        }
        found
    }

    pub fn paths(&self, prefix: &str) -> Vec<String> {
        let _t = common::lock();
        let p = prefix.as_bytes();
        let space = self.of(prefix);
        let begin = space.search(p).unwrap_or_else(|i| i);
        // SAFETY: list of `Name`.
        (unsafe { space.list().slice::<Name>() })[begin..]
            .iter()
            .map(Name::path)
            .take_while(|c| c.starts_with(p))
            .map(|c| String::from_utf8_lossy(c).into_owned())
            .collect()
    }
}
