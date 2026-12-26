//! The temp FS namespace: guest path -> file, in order, in the common memory.

use super::RamNode;
use super::common::{self, Vector};
use crate::files::{S_IFDIR, S_IFLNK, S_IFMT, Stat};
use crate::shape::{shapes, shared};
use crate::sys::errno::{EEXIST, ENOENT, ENOMEM, EXDEV};
use std::ops::Range;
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

/// Whether a file made at `path` would be on a disk on Linux: not in a `tmpfs`, nor in /dev.
pub fn on_disk(path: &str) -> bool {
    !path.starts_with("/dev/") && mounted(path).is_none() && !crate::layer::in_tmpfs(path)
}

/// The size of the /dev/shm that another container of the IPC namespace mounted.
pub fn shared_shm_size() -> Option<u64> {
    Some(SHM_SIZE.load(Ordering::Relaxed)).filter(|&n| n != 0)
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Name {
    pub(super) text: u64,
    pub(super) len: u64,
    pub(super) no: u64,
}
shared!(Name { text, len, no });

/// What is kept in the common memory.
pub const KEPT: &[u64] = shapes!(Name);

impl Name {
    fn path<'a>(&self) -> &'a [u8] {
        // SAFETY: block of `len` bytes written at insertion.
        unsafe { std::slice::from_raw_parts(self.text as *const u8, self.len as usize) }
    }
}

/// Gives back the texts of names that nobody will have.
fn forget(names: &[Vec<Name>; 2]) {
    for n in names.iter().flatten() {
        common::release_row::<u8>(n.text, n.len as usize);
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
    /// Where the list is, for one that reads it from outside (see `ram::foreign`).
    pub fn at(self) -> u64 {
        self.0
    }

    pub fn new() -> Space {
        let _t = common::lock();
        Space(common::sure(|| common::allocate_of::<Vector>(0)))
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
                *root = common::sure(|| common::allocate_of::<Vector>(base));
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
            None => {
                let no = RamNode::with_mode(mode)?;
                no.define_cached(on_disk(path));
                Ok(no)
            }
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

    /// The inode and the mode of what has the name, without opening it.
    pub fn look(&self, path: &str) -> Option<(u64, u32)> {
        crate::nfs::client::refresh(path);
        let _t = common::lock();
        let (space, path) = self.of(path);
        let i = space.search(path.as_bytes()).ok()?;
        Some(RamNode::peek(space.name(i).no))
    }

    /// The `lstat` of the name, for what is on no server.
    pub fn stat(&self, path: &str) -> Option<Stat> {
        let _t = common::lock();
        let (space, path) = self.of(path);
        let i = space.search(path.as_bytes()).ok()?;
        Some(RamNode::stat_of(space.name(i).no))
    }

    /// How much of `path` has no symbolic link among its names, as a length. One look tells: what
    /// has a name is only below directories. 0 for what is in a volume.
    pub fn plain(&self, path: &str) -> usize {
        let _t = common::lock();
        let (space, _) = self.of(path);
        if space.0 != self.0 {
            return 0;
        }
        let above = |end: usize| path[..end].rfind('/').unwrap_or(0);
        let mut end = path.len();
        while end > 0 {
            if let Ok(i) = space.search(&path.as_bytes()[..end]) {
                let link = RamNode::peek(space.name(i).no).1 & S_IFMT == S_IFLNK;
                return if link { above(end) } else { path.len() };
            }
            end = above(end);
        }
        path.len()
    }

    /// Shows the directory `path` and those that lead to it to `see`, from the one whose name takes
    /// `from` bytes, until it says no. Returns how much of the path was seen, and what `see` said
    /// last.
    pub fn along(
        &self,
        path: &str,
        from: usize,
        mut see: impl FnMut(&Stat) -> bool,
    ) -> (usize, bool) {
        let _t = common::lock();
        let ends = path.match_indices('/').map(|(i, _)| i).skip(1);
        let mut seen = 0;
        for end in [1].into_iter().chain(ends).chain([path.len()]) {
            let Some(s) = self.stat(&path[..end]) else {
                break;
            };
            if end >= from && !see(&s) {
                return (seen, false);
            }
            seen = end;
        }
        (seen, true)
    }

    /// The target of the symbolic link `path`; None if it is none. What it is not is not opened: every
    /// name of every path is asked.
    pub fn link(&self, path: &str) -> Option<String> {
        crate::nfs::client::refresh(path);
        let _t = common::lock();
        let (space, path) = self.of(path);
        let no = space.name(space.search(path.as_bytes()).ok()?).no;
        if RamNode::peek(no).1 & S_IFMT != S_IFLNK {
            return None;
        }
        Some(RamNode::open(no).target())
    }

    /// Whether there is anything in the directory `path`, without asking a server.
    pub fn occupied(&self, path: &str) -> bool {
        let _t = common::lock();
        let prefix = format!("{path}/");
        let (space, inside) = self.of(&prefix);
        !space.under(&inside[..inside.len() - 1]).is_empty()
            || mounts().iter().any(|m| m.0.starts_with(&prefix))
    }

    /// Whether a `tmpfs` volume is mounted somewhere below `path`.
    pub fn mount_below(path: &str) -> bool {
        mounts()
            .iter()
            .any(|m| m.0.strip_prefix(path).is_some_and(|r| r.starts_with('/')))
    }

    /// The name the file of inode `ino` has now.
    pub fn find(&self, ino: u64) -> Option<String> {
        let _t = common::lock();
        let shm = Some(SHM.load(Ordering::Relaxed)).filter(|&s| s != 0);
        let lists = [("", *self)]
            .into_iter()
            .chain(shm.map(|s| ("", Space(s))))
            .chain(mounts().iter().map(|m| (m.0.as_str(), Space(m.1))));
        for (top, space) in lists {
            // SAFETY: list of `Name`, not changed while the lock is held.
            let names = unsafe { space.list().slice::<Name>() };
            if let Some(n) = names.iter().find(|n| RamNode::peek(n.no).0 == ino) {
                return Some(match (top, String::from_utf8_lossy(n.path())) {
                    ("", path) => path.into_owned(),
                    (top, path) if path == "/" => top.to_string(),
                    (top, path) => format!("{top}{path}"),
                });
            }
        }
        None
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

    /// Gives `from`, with all that is under it, the name `to`, and returns what had that name:
    /// nobody sees either of them missing in between. What is under `to` goes too: whoever calls
    /// made sure there is nothing, or a server did.
    pub fn rename(&self, from: &str, to: &str) -> Result<Option<RamEntry>, i64> {
        let _t = common::lock();
        let ((space, a), (other, b)) = (self.of(from), self.of(to));
        if space.0 != other.0 {
            return Err(-EXDEV);
        }
        let moved = space.renamed(a, b)?;
        let old = self.remove(to);
        space.uproot(space.under(b));
        space.uproot(space.under(a));
        space.uproot(space.own(a));
        space.plant(&moved);
        Ok(old)
    }

    /// `a` and `b` trade names, each with all that is under it. Neither is inside the other.
    pub fn exchange(&self, a: &str, b: &str) -> Result<(), i64> {
        let _t = common::lock();
        let ((space, a), (other, b)) = (self.of(a), self.of(b));
        if space.0 != other.0 {
            return Err(-EXDEV);
        }
        let to_b = space.renamed(a, b)?;
        let to_a = space.renamed(b, a).inspect_err(|_| forget(&to_b))?;
        for path in [a, b] {
            space.uproot(space.under(path));
            space.uproot(space.own(path));
        }
        space.plant(&to_b);
        space.plant(&to_a);
        Ok(())
    }

    /// Where the name `path` is: one position, or none.
    fn own(&self, path: &str) -> Range<usize> {
        match self.search(path.as_bytes()) {
            Ok(i) => i..i + 1,
            Err(i) => i..i,
        }
    }

    /// Where what is under the directory `path` is. Not next to it: "a-b" is between "a" and "a/b".
    fn under(&self, path: &str) -> Range<usize> {
        // '0' follows '/'.
        let [begin, end] = ["/", "0"].map(|c| {
            self.search(format!("{path}{c}").as_bytes())
                .unwrap_or_else(|i| i)
        });
        begin..end
    }

    /// `from`, and what is under it, as they will be called when it is `to`.
    fn renamed(&self, from: &str, to: &str) -> Result<[Vec<Name>; 2], i64> {
        let own = self.own(from);
        if own.is_empty() {
            return Err(-ENOENT);
        }
        let mut new = [Vec::new(), Vec::new()];
        for (k, range) in [own, self.under(from)].into_iter().enumerate() {
            for i in range {
                let name = self.name(i);
                let path = [to.as_bytes(), &name.path()[from.len()..]].concat();
                let Some(text) = self.text(&path) else {
                    forget(&new);
                    return Err(-ENOMEM);
                };
                new[k].push(Name {
                    text,
                    len: path.len() as u64,
                    ..name
                });
            }
        }
        Ok(new)
    }

    /// A copy of `path` for a name of this list.
    fn text(&self, path: &[u8]) -> Option<u64> {
        let text = common::allocate_row::<u8>(self.0, path.len())?;
        // SAFETY: new block of at least `path.len()` bytes.
        unsafe { std::ptr::copy_nonoverlapping(path.as_ptr(), text as *mut u8, path.len()) };
        Some(text)
    }

    /// Takes the names of `range` out. The files keep the count of them: they get others.
    fn uproot(&self, range: Range<usize>) {
        for i in range.clone() {
            let name = self.name(i);
            common::release_row::<u8>(name.text, name.len as usize);
        }
        self.list().cut::<Name>(range);
    }

    /// Puts back as many names as were taken out, or fewer.
    fn plant(&self, names: &[Vec<Name>; 2]) {
        for names in names.iter().filter(|n| !n.is_empty()) {
            let at = self.search(names[0].path()).unwrap_or_else(|i| i);
            common::sure(|| self.list().splice(at, names));
        }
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
                let text = space.text(b).ok_or(-ENOMEM)?;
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
        common::release_row::<u8>(name.text, name.len as usize);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_look_finds_the_first_link() {
        let space = Space::new();
        let add = |path: &str, mode: u32| {
            let node = space.node(path, mode).expect("memory");
            let entry = RamEntry::File(Arc::clone(&node));
            space.insert(path.to_string(), entry).expect("memory");
            node
        };
        add("/", S_IFDIR | 0o755);
        add("/a", S_IFDIR | 0o700);
        add("/a/b", S_IFDIR | 0o711);
        add("/a/b/file", 0o100644);
        let link = add("/a/link", S_IFLNK | 0o777);
        link.define_target("b").expect("memory");

        for free in ["/a/b/file", "/a/b/none/below", "/a/bc", "/none"] {
            assert_eq!(space.plain(free), free.len(), "{free}");
        }
        assert_eq!(space.plain("/a/link"), "/a".len());
        assert_eq!(space.plain("/a/link/none/below"), "/a".len());

        let mut modes = Vec::new();
        let mut see = |s: &Stat| {
            modes.push(s.mode & 0o777);
            s.mode & 0o777 != 0o711
        };
        assert_eq!(space.along("/a/none", 1, &mut see), ("/a".len(), true));
        assert_eq!(space.along("/a/b/file", 1, &mut see), ("/a".len(), false));
        assert_eq!(modes, [0o755, 0o700, 0o755, 0o700, 0o711]);
        let s = space.stat("/a/link").expect("link");
        assert_eq!((s.size, s.mode), (1, S_IFLNK | 0o777));
    }
}
