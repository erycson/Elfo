//! What a descriptor of a directory (or an `O_PATH` one of a link, a FIFO, a socket) and the
//! current directory hold is that object, not the name it was opened by: after a rename they
//! answer by the new name, and after a removal by none, whatever takes the old one.
//!
//! Nothing is held open for it: Windows refuses to rename a directory above an open handle.
//! The identity of the object is remembered instead. A count of the renames and removals the
//! guests did says when to look again whether the name is still of that object, and if it is
//! not, the object is looked for: in the temp FS by its number, on disk by its NTFS identity.
//! What Windows renames by itself is not counted.

use super::{Fd, Table, disk, is_proc, name_guest, ram_key, resolve, volume_of};
use crate::hostfs::Open as OpenOptions;
use crate::ram::RamNode;
use crate::ram::common;
use crate::sys::errno::ENOENT;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_DESCRIPTOR,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdType, OpenFileById,
};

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

/// The inode of what `name` holds now.
fn identity_of(t: &Table, name: &str) -> Option<(u64, Option<Arc<RamNode>>)> {
    if let Some(key) = ram_key(t, name) {
        let node = Arc::clone(t.ram.get(&key)?.no());
        return Some((node.meta.ino, Some(node)));
    }
    let path = resolve(&t.root, name).ok()?;
    Some((disk::stat(&path).ok()?.ino, None))
}

impl Anchor {
    /// The identity of what `name` holds, for a descriptor opened by it.
    pub(super) fn of(t: &Table, name: &str) -> Anchor {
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
    pub(super) fn found(t: &Table, name: &str) -> Result<Anchor, i64> {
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
    pub(super) fn follow(&mut self, t: &Table, name: &mut String) {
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
    pub(super) fn current(&self, t: &Table, name: &str) -> String {
        let (mut anchor, mut name) = (self.clone(), name.to_string());
        anchor.follow(t, &mut name);
        name
    }
}

/// The file `ino` of the disk that holds `name`: in its volume, or in the root. One that was
/// moved out of it (only Windows can do that) is as good as removed.
fn find_disk(t: &Table, name: &str, ino: u64) -> Option<String> {
    let (host, mount): (PathBuf, &str) = match volume_of(name) {
        Some((v, _)) => (v.host.clone(), v.guest.as_str()),
        None => (t.root.clone(), ""),
    };
    let top = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(&host)
        .ok()?;
    let id = FILE_ID_DESCRIPTOR {
        dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
        Type: FileIdType,
        Anonymous: windows_sys::Win32::Storage::FileSystem::FILE_ID_DESCRIPTOR_0 {
            FileId: ino as i64,
        },
    };
    // SAFETY: a valid handle of the volume and a descriptor that lives across the call.
    let h = unsafe {
        OpenFileById(
            top.as_raw_handle().cast(),
            &id,
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: the handle just opened, owned by the File from here.
    let found = unsafe { std::fs::File::from_raw_handle(h.cast()) };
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

/// Brings the name of the directory, or of the `O_PATH` object, at `fd` up to date.
pub(super) fn settle_fd(t: &mut Table, fd: u64) {
    let Some(Some(Fd::Dir { name, anchor, .. } | Fd::Path { name, anchor, .. })) =
        t.fds.get(fd as usize)
    else {
        return;
    };
    if anchor.fresh() {
        return;
    }
    let (mut anchor, mut name) = (anchor.clone(), name.clone());
    anchor.follow(t, &mut name);
    if let Some(Some(
        Fd::Dir {
            name: n, anchor: a, ..
        }
        | Fd::Path {
            name: n, anchor: a, ..
        },
    )) = t.fds.get_mut(fd as usize)
    {
        (*n, *a) = (name, anchor);
    }
}

/// The same for the current directory.
pub(super) fn settle_cwd(t: &mut Table) {
    if t.cwd_anchor.fresh() {
        return;
    }
    let (mut anchor, mut name) = (t.cwd_anchor.clone(), t.cwd.clone());
    anchor.follow(t, &mut name);
    (t.cwd, t.cwd_anchor) = (name, anchor);
}
