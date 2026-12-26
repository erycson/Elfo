//! What a descriptor of a directory (or an `O_PATH` one of a link, a FIFO, a socket) and the
//! current directory hold is that object, not the name it was opened by: after a rename they
//! answer by the new name, and after a removal by none, whatever takes the old one.
//!
//! Nothing is held open for it: Windows refuses to rename a directory above an open handle.
//! The identity of the object is remembered instead. A count of the renames and removals the
//! guests did says when to look again whether the name is still of that object, and if it is
//! not, the object is looked for: in the temp FS by its number, on disk by its NTFS identity.
//! What Windows renames by itself is not counted.

use super::{Fd, Names, Table, apart, disk, is_proc, name_guest, ram_key, resolve, with};
use crate::hostfs::Open as OpenOptions;
use crate::ram::RamNode;
use crate::ram::common;
use crate::sys::errno::ENOENT;
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;

/// The identity behind a name.
#[derive(Clone, Default)]
pub struct Anchor {
    /// The inode `stat` gives. 0: what /proc and /dev make up, which never moves.
    ino: u64,
    /// [`moves`] when the name was last looked at.
    seen: u64,
    /// Of the temp FS: kept so that `fstat` still answers after a removal.
    node: Option<Arc<RamNode>>,
    gone: bool,
}

/// The renames and removals of the guests, of every container: they may share volumes.
pub(super) fn moves() -> u64 {
    // SAFETY: a field of the bus, only touched atomically.
    unsafe { (*common::bus()).moves.load(Ordering::Acquire) }
}

/// Counts a rename or a removal, after it was done.
pub fn moved() {
    // SAFETY: as above.
    unsafe { (*common::bus()).moves.fetch_add(1, Ordering::Release) };
}

/// The renames of directories on disk, of every container.
pub(super) fn folders() -> u64 {
    // SAFETY: as above.
    unsafe { (*common::bus()).folders.load(Ordering::Acquire) }
}

/// Counts one of those, after it was done. Whoever sees it here also sees it in [`moves`].
pub(super) fn folder_moved() {
    moved();
    // SAFETY: as above.
    unsafe { (*common::bus()).folders.fetch_add(1, Ordering::Release) };
}

/// Counts a call that may have made, moved or removed a name, after it was done.
pub fn changed() {
    // SAFETY: as above.
    unsafe { (*common::bus()).changes.fetch_add(1, Ordering::Release) };
}

/// How many there were, in every container: with the same count a directory lists the same.
pub(super) fn changes() -> u64 {
    // SAFETY: as above.
    unsafe { (*common::bus()).changes.load(Ordering::Acquire) }
}

fn swaps() -> &'static AtomicU64 {
    // SAFETY: as above.
    unsafe { &(*common::bus()).swaps }
}

/// Names on disk that change places in more than one step: until this is dropped, who starts to
/// look at a name waits, and who found nothing meanwhile looks again (see [`way_clear`]).
pub(super) struct Swap(#[expect(dead_code)] common::Turn);

thread_local! {
    /// What this thread itself added to [`swaps`]: it does not look again for its own sake.
    static MINE: Cell<u64> = const { Cell::new(0) };
}

impl Swap {
    /// `turn`: that of who renames directories, given up at the end.
    pub(super) fn start(turn: common::Turn) -> Swap {
        // Already odd if a process was killed in the middle of one.
        let was = swaps().fetch_or(1, Ordering::AcqRel);
        MINE.set(MINE.get() + 2 - (was & 1));
        Swap(turn)
    }
}

impl Drop for Swap {
    fn drop(&mut self) {
        swaps().fetch_add(1, Ordering::AcqRel);
    }
}

/// Waits for the names on their way, if any, and tells how many times there were some. `turn`
/// waits for who renames directories.
pub(super) fn way_clear(turn: impl Fn() -> common::Turn) -> u64 {
    let now = swaps().load(Ordering::Acquire);
    if now & 1 == 0 {
        return now - MINE.get();
    }
    let _turn = turn();
    // Whoever had it is done, or was killed.
    if swaps().load(Ordering::Acquire) & 1 != 0 {
        swaps().fetch_add(1, Ordering::AcqRel);
    }
    swaps().load(Ordering::Acquire) - MINE.get()
}

/// Whether some were since [`way_clear`] said `seen`.
pub(super) fn swapped_since(seen: u64) -> bool {
    swaps().load(Ordering::Acquire) - MINE.get() != seen
}

/// The inode of what `name` holds now.
fn identity_of(t: &Names, name: &str) -> Option<(u64, Option<Arc<RamNode>>)> {
    if let Some(key) = ram_key(t, name) {
        let node = Arc::clone(t.ram.get(&key)?.no());
        return Some((node.meta.ino, Some(node)));
    }
    let path = resolve(&t.root, name).ok()?;
    Some((disk::stat(&path).ok()?.ino, None))
}

impl Anchor {
    /// The identity of what `name` holds, for a descriptor opened by it.
    pub(super) fn of(t: &Names, name: &str) -> Anchor {
        if is_proc(name)
            || name == "/dev"
            || name.starts_with("/dev/") && ram_key(t, name).is_none()
        {
            return Anchor::default();
        }
        // Read first: a rename that comes in between makes the next use look again.
        let seen = moves();
        let (ino, node) = identity_of(t, name).unwrap_or_default();
        Anchor {
            ino,
            seen,
            node,
            gone: false,
        }
    }

    /// The same, for a name just found: ENOENT if a rename took it away since. A descriptor with
    /// no identity would stay with the name.
    pub(super) fn found(t: &Names, name: &str) -> Result<Anchor, i64> {
        let anchor = Anchor::of(t, name);
        let made_up = is_proc(name) || name == "/dev" || name.starts_with("/dev/");
        if anchor.ino == 0 && !made_up {
            return Err(-ENOENT);
        }
        Ok(anchor)
    }

    /// The identity of a process's current directory, known to another by its number.
    pub(super) fn published(ino: u64) -> Anchor {
        Anchor {
            ino,
            // Never the count: the name was taken from a record, look at it.
            seen: u64::MAX,
            node: None,
            gone: false,
        }
    }

    pub(super) fn ino(&self) -> u64 {
        self.ino
    }

    /// The count of renames and removals when the name was last looked at.
    pub(super) fn seen(&self) -> u64 {
        self.seen
    }

    /// Whether nothing was renamed or removed since `name` was looked at.
    pub(super) fn fresh(&self) -> bool {
        self.ino == 0 || self.seen == moves()
    }

    /// Whether the object has no name any more, as of the last [`Anchor::follow`].
    pub(super) fn gone(&self) -> bool {
        self.gone
    }

    pub(super) fn node(&self) -> Option<&Arc<RamNode>> {
        self.node.as_ref()
    }

    /// Makes `name` the one the object has now. Without any, `name` stays and it is [`gone`].
    ///
    /// [`gone`]: Anchor::gone
    pub(super) fn follow(&mut self, t: &Names, name: &mut String) {
        if self.fresh() || self.gone {
            return;
        }
        // In memory it is one step: a rename in between would hide the object from the search. One
        // that comes while the disk is looked at makes the next use look again.
        let _step = ram_key(t, name)
            .filter(|key| !crate::nfs::client::is_remote(key))
            .map(|_| common::lock());
        let seen = moves();
        if identity_of(t, name).is_none_or(|(ino, _)| ino != self.ino) {
            let found = if ram_key(t, name).is_some() {
                t.ram.find(self.ino)
            } else {
                find_disk(t, name, self.ino)
            };
            match found {
                Some(new) => *name = new,
                None => self.gone = true,
            }
        }
        self.seen = seen;
    }

    /// `name` as it is now, without remembering it.
    pub(super) fn current(&self, t: &Names, name: &str) -> String {
        let (mut anchor, mut name) = (self.clone(), name.to_string());
        anchor.follow(t, &mut name);
        name
    }
}

/// The file `ino` of the disk that holds `name`: in its volume, or in the root. One that was
/// moved out of it (only Windows can do that) is as good as removed.
fn find_disk(t: &Names, name: &str, ino: u64) -> Option<String> {
    let (host, mount) = super::top_of(t, name);
    let top = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(&host)
        .ok()?;
    let found = crate::hostfs::open_by_id(&top, ino as i64)?;
    let found = crate::hostfs::current_name(&found)?;
    let top = crate::hostfs::current_name(&top)?;
    let rest = found.strip_prefix(&top).ok()?;
    let mut guest = mount.to_string();
    for part in rest.components() {
        guest.push('/');
        guest.push_str(&super::name_in_guest(&part.as_os_str().to_string_lossy()));
    }
    Some(name_guest(if guest.is_empty() { "/" } else { &guest }))
}

/// The name, and what it is of, of the directory or the `O_PATH` object at `fd`; without `fd`, of
/// the current directory.
fn place(t: &mut Table, fd: Option<u64>) -> Option<(&mut String, &mut Anchor)> {
    let Some(fd) = fd else {
        return Some((&mut t.cwd, &mut t.cwd_anchor));
    };
    match t.fds.get_mut(fd as usize)? {
        Some(Fd::Dir { name, anchor, .. } | Fd::Path { name, anchor, .. }) => Some((name, anchor)),
        _ => None,
    }
}

/// Brings that name up to date.
fn settle(fd: Option<u64>) {
    let stale = with(|t| {
        let (name, anchor) = place(t, fd)?;
        (!anchor.fresh() && !anchor.gone).then(|| (name.clone(), anchor.clone()))
    });
    let Some((mut name, mut anchor)) = stale else {
        return;
    };
    let was = anchor.seen;
    apart(|t| anchor.follow(t, &mut name));
    with(|t| {
        // Unless it is of something else by now, or brought up to date by another thread.
        if let Some((n, a)) = place(t, fd)
            && (a.ino, a.seen) == (anchor.ino, was)
        {
            (*n, *a) = (name, anchor);
        }
    });
}

/// Brings the name of the directory, or of the `O_PATH` object, at `fd` up to date.
pub(super) fn settle_fd(fd: u64) {
    settle(Some(fd));
}

/// The same for the current directory.
pub(super) fn settle_cwd() {
    settle(None);
}
