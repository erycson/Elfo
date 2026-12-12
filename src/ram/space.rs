//! The temp FS namespace: guest path -> file, in order, in the common memory.

use super::common::{self, Vector};
use super::{Node, RamNode};
use crate::files::{S_IFDIR, S_IFLNK, S_IFMT};
use std::sync::Arc;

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
        let i = self.search(path.as_bytes()).ok()?;
        Some(input(self.name(i).no))
    }

    pub fn contains_key(&self, path: &str) -> bool {
        let _t = common::lock();
        self.search(path.as_bytes()).is_ok()
    }

    /// Gives the file the name `path` (taking it from whoever had it).
    pub fn insert(&self, path: String, e: RamEntry) {
        let _t = common::lock();
        let no = e.no();
        no.name(true);
        let b = path.as_bytes();
        match self.search(b) {
            Ok(i) => {
                let stale = self.name(i);
                // SAFETY: list of `Name`; `i` exists.
                (unsafe { self.list().slice::<Name>() })[i].no = no.no;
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
                self.list().insert(i, name).expect("common memory");
            }
        }
    }

    /// Removes the name. The file lives as long as the returned one (or another open one) exists.
    pub fn remove(&self, path: &str) -> Option<RamEntry> {
        let _t = common::lock();
        let i = self.search(path.as_bytes()).ok()?;
        let name = self.name(i);
        let e = input(name.no);
        self.list().remove::<Name>(i);
        common::release(name.text, name.len as usize);
        e.no().name(false);
        Some(e)
    }

    /// Paths that start with `prefix`, in order.
    pub fn paths(&self, prefix: &str) -> Vec<String> {
        let _t = common::lock();
        let p = prefix.as_bytes();
        let begin = self.search(p).unwrap_or_else(|i| i);
        // SAFETY: list of `Name`.
        (unsafe { self.list().slice::<Name>() })[begin..]
            .iter()
            .map(Name::path)
            .take_while(|c| c.starts_with(p))
            .map(|c| String::from_utf8_lossy(c).into_owned())
            .collect()
    }
}
