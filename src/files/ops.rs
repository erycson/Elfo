//! Per-path operations: resolution (current directory, ".." and symbolic links), `stat`,
//! creation, removal, renaming, attributes and locks.

use super::follow;
use super::inotify;
use super::meta::{Meta, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG, Stat, Time};
use super::{
    Fd, Names, RamEntry, Table, apart, disk, io_errno, is_proc, looking, ram_key, resolve,
    volume_of, volume_ro, with,
};
use crate::files::permissions;
use crate::hostfs::Way;
use crate::nfs::client as nfs;
use crate::procfs;
use crate::ram::RamNode;
use crate::ram::Space;
use crate::ram::common;
use crate::sys::errno::{
    EACCES, EBADF, EBUSY, EEXIST, EINVAL, EISDIR, ELOOP, ENOENT, ENOTDIR, ENOTEMPTY, EOPNOTSUPP,
    EPERM, EROFS, ESTALE, EXDEV,
};
use std::cell::{Cell, RefCell};
use std::sync::Arc;

pub const AT_FDCWD: u64 = (-100i64) as u64;
const MAX_LINKS: u32 = 40;
const DAC_READ_SEARCH: usize = 2;

/// Target, if the path (normalized, with no links before the end) is a symbolic link.
fn link_target(t: &Names, guest: &str) -> Option<String> {
    if is_proc(guest) {
        return None;
    }
    if let Some(key) = ram_key(t, guest) {
        return t.ram.link(&key);
    }
    if super::overlay::from(guest).is_some() {
        return None;
    }
    let path = resolve(&t.root, guest).ok()?;
    disk::read_link(&path).ok()
}

/// The start of `guest`, a clean path, that is in the container's own memory: up to the first
/// volume. "" if it is not known at once.
fn in_memory<'a>(t: &Names, guest: &'a str) -> &'a str {
    if nfs::is_remote(guest) || !t.tmpfs.iter().any(|p| p == "/") {
        return "";
    }
    let mut part = guest;
    while let Some((v, _)) = volume_of(part) {
        part = &part[..v.guest.rfind('/').unwrap_or(0)];
    }
    part
}

/// Shows `see` the folder `guest` and those that lead to it, from the one whose name takes `from`
/// bytes, as far as they are in memory. Returns how much of the path that was, and whether it liked
/// them all.
pub fn folders_in_memory(
    guest: &str,
    from: usize,
    see: impl FnMut(&Stat) -> bool,
) -> (usize, bool) {
    apart(|t| {
        let part = in_memory(t, guest);
        // What these folders answer is made up.
        if part.is_empty() || part.starts_with("/dev") || is_proc(part) {
            return (0, true);
        }
        match step(t, part) {
            Ok(_step) => t.ram.along(part, from, see),
            // The call starts again.
            Err(_) => (0, true),
        }
    })
}

/// What tells that the folder `guest` and those that lead to it still let through who they did.
/// `seen`: how much of the path [`folders_in_memory`] looks at each time. None if they may change
/// without telling, on a server.
pub fn folders_on_disk(guest: &str, seen: usize) -> Option<Folders> {
    let counts = [follow::folders(), permissions::count()];
    let mut own = true;
    let mut part = guest;
    while part.len() > seen {
        let (volume, _) = volume_of(part)?;
        if nfs::is_remote(part) {
            return None;
        }
        own &= crate::hostfs::own(&volume.host);
        part = &part[..volume.guest.rfind('/').unwrap_or(0)];
    }
    Some(Folders { counts, own })
}

/// See [`folders_on_disk`].
pub struct Folders {
    /// While they are the same, no guest changed one of the folders.
    pub counts: [u64; 2],
    /// Nobody else can, either: none is in a bind mount, where the programs of Windows do.
    pub own: bool,
}

/// What [`walk`] went through that its caller has to look at.
#[derive(Default)]
struct Seen {
    /// What has to be a directory.
    directories: Vec<String>,
    /// The links at the end of the way, which may not be the caller's to follow.
    followed: Vec<String>,
    /// The folders a name was looked up in, which must let the caller through: from the first to
    /// the second of each pair, one inside the other. Only for who needs a permission.
    searched: Vec<(String, String)>,
}

impl Seen {
    /// A name is looked up in the folder `at`.
    fn search(&mut self, at: &str) {
        let inside = |inner: &str, outer: &str| {
            inner
                .strip_prefix(outer.trim_end_matches('/'))
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        match self.searched.last_mut() {
            Some((from, to)) if inside(to, at) && inside(at, from) => {}
            // One name further than the last.
            Some((_, to)) if inside(at, to) => *to = at.to_string(),
            _ => self.searched.push((at.to_string(), at.to_string())),
        }
    }
}

/// Absolute guest path, resolving "..", and the symbolic links of the components. On
/// disk each component costs a query, so it is only looked at with `everything`, or when one query says
/// that there is a link before a "..".
fn walk(
    t: &Names,
    table: Option<&Table>,
    base: &str,
    path: &str,
    follow_last: bool,
    everything: bool,
    seen: &mut Seen,
) -> Result<String, i64> {
    if path.is_empty() {
        return Err(-ENOENT);
    }
    // Inside a `chroot` the root is the jail directory: ".." does not go past it, and an absolute path
    // or link restarts there.
    let jail = t.jail.trim_end_matches('/');
    let together = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("{}/{path}", base.trim_end_matches('/'))
    };
    // A link in the middle of the way (or at its end) is one the host would follow on its own,
    // out of the root or the volume: then each component is looked at.
    let climbs = together.split('/').any(|c| c == "..");
    let mut look_disk = everything
        || (!climbs && !is_proc(&together) && super::crosses_link(&t.root, &together, follow_last));
    // The last name was a "..": the way up to here was looked at.
    let mut climbing = false;
    let mut queue: Vec<String> = together.split('/').rev().map(str::to_string).collect();
    // The names gone through, each after a "/": "" is the root.
    let mut done = if path.starts_with('/') {
        jail.to_string()
    } else {
        String::new()
    };
    let whole = |done: &str| if done.is_empty() { "/" } else { done }.to_string();
    // How many names are only how to say where the way starts: no folder of theirs is searched.
    let names = |path: &str| path.split('/').filter(|c| !c.is_empty()).count();
    let mut given = if path.starts_with('/') {
        0
    } else {
        names(base)
    };
    let judged = !crate::cred::root();
    let mut links = 0;
    // How much of the way was seen to have no link in memory; None when it became another way.
    let mut plain = None;
    while let Some(c) = queue.pop() {
        let was_climbing = climbing && matches!(c.as_str(), "" | "." | "..");
        climbing = was_climbing || c == "..";
        if judged && !c.is_empty() {
            if given > 0 {
                given -= 1;
            } else if !is_proc(&done) {
                seen.search(if done.is_empty() { "/" } else { &done });
            }
        }
        match c.as_str() {
            "" => {}
            // What a "." ends at, or a ".." leaves, has to be a directory: the caller looks,
            // out of the lock.
            "." => {
                if queue.iter().all(|c| c.is_empty() || c == ".") {
                    seen.directories.push(whole(&done));
                }
            }
            ".." => {
                if done != jail {
                    let above = whole(&done);
                    // Above what a ".." left there are only directories.
                    let way = match (look_disk, was_climbing) {
                        (true, _) => Way::Clear,
                        (_, true) => Way::Directory,
                        _ => super::way_up(t, &above),
                    };
                    match way {
                        Way::Unsure => {
                            *seen = Seen::default();
                            return walk(t, table, base, path, follow_last, true, seen);
                        }
                        Way::Clear => seen.directories.push(above),
                        Way::Directory => {}
                    }
                    done.truncate(done.rfind('/').unwrap_or(0));
                    plain = None;
                }
            }
            _ => {
                let before = done.len();
                done.push('/');
                done.push_str(&c);
                let last = queue.iter().all(|c| c.is_empty() || c == ".");
                if last && !follow_last {
                    continue;
                }
                let current = done.as_str();
                if is_proc(current) && procfs::link_denied(current) {
                    return Err(-EACCES);
                }
                // /proc/self/fd/N, /proc/<pid>/cwd and root lead to what they hold, whose
                // name is already the whole one. A descriptor at the end of the way is left to
                // the operation: it may hold what no name reaches any more.
                if is_proc(current)
                    && let Some(link) = procfs::held_link(current)
                    && (!last || !matches!(link, procfs::Held::Fd(_)))
                    && let Some(target) = held(t, table, link)
                {
                    done.clear();
                    given = names(&target);
                    queue.extend(target.split('/').rev().map(str::to_string));
                    look_disk = true;
                    plain = None;
                    continue;
                }
                let plain_to = plain.get_or_insert_with(|| {
                    let mut ahead = current.to_string();
                    let names = queue.iter().rev().take_while(|c| *c != "..");
                    for name in names.filter(|c| !matches!(c.as_str(), "" | ".")) {
                        ahead.push('/');
                        ahead.push_str(name);
                    }
                    match in_memory(t, &ahead) {
                        "" => 0,
                        part => t.ram.plain(part),
                    }
                });
                if current.len() <= *plain_to {
                    continue;
                }
                if !look_disk && ram_key(t, current).is_none() {
                    continue;
                }
                if let Some(target) = link_target(t, current) {
                    links += 1;
                    plain = None;
                    if links > MAX_LINKS {
                        return Err(-ELOOP);
                    }
                    // The last one of the way is judged by the caller, out of the lock.
                    if last {
                        seen.followed.push(current.to_string());
                    }
                    if target.starts_with('/') {
                        done.clear();
                        done.push_str(jail);
                    } else {
                        done.truncate(before);
                    }
                    queue.extend(target.split('/').rev().map(str::to_string));
                }
            }
        }
    }
    let name = whole(&done);
    if climbs && !look_disk && !is_proc(&name) && super::crosses_link(&t.root, &name, follow_last) {
        *seen = Seen::default();
        return walk(t, table, base, path, follow_last, true, seen);
    }
    Ok(name)
}

/// The name of what `link`, one of /proc, holds. `table`: the one of the caller, if it has it.
fn held(t: &Names, table: Option<&Table>, link: procfs::Held) -> Option<String> {
    let in_table = |t: &Table| match link {
        procfs::Held::Cwd => Some((t.cwd.clone(), t.cwd_anchor.clone())),
        procfs::Held::Fd(n) => Some(match t.fds.get(n as usize)?.as_ref()? {
            Fd::Dir { name, anchor, .. } | Fd::Path { name, anchor, .. } => {
                (name.clone(), anchor.clone())
            }
            e => (super::name_of(e), follow::Anchor::default()),
        }),
        _ => None,
    };
    match &link {
        procfs::Held::Root if t.jail.is_empty() => Some("/".to_string()),
        procfs::Held::Root => Some(t.jail.clone()),
        procfs::Held::Name(name) => Some(name.clone()),
        procfs::Held::Cwd | procfs::Held::Fd(_) => {
            let (name, anchor) = match table {
                Some(table) => in_table(table),
                None => with(|table| in_table(table)),
            }?;
            Some(anchor.current(t, &name))
        }
    }
    .filter(|name| name.starts_with('/') && !is_proc(name))
}

/// Base of a relative path: the current directory or that of descriptor `dirfd`.
fn base_of(t: &Table, dirfd: u64) -> Result<String, i64> {
    if dirfd as u32 == AT_FDCWD as u32 {
        // Nothing is found in a directory that was removed.
        if t.cwd_anchor.gone() {
            return Err(-ENOENT);
        }
        return Ok(t.cwd.clone());
    }
    match t.fds.get(dirfd as usize) {
        Some(Some(Fd::Dir { anchor, .. })) if anchor.gone() => Err(-ENOENT),
        Some(Some(Fd::Dir { name, .. })) => Ok(name.clone()),
        Some(Some(_)) => Err(-ENOTDIR),
        _ => Err(-EBADF),
    }
}

/// A directory that a relative path started at: the name it had, its inode and the count of renames
/// then (on disk, of directories).
struct Base {
    name: String,
    ino: u64,
    seen: u64,
    on_disk: bool,
    /// It was found to have another name by now.
    stale: bool,
}

thread_local! {
    /// Those of the calls under way in this thread, and how many [`again_if_moved`] there are.
    static BASES: RefCell<(u32, Vec<Base>)> = const { RefCell::new((0, Vec::new())) };
}

/// Runs a call on relative paths, and once more if the directory one started at was renamed before
/// the call got to it: Linux goes from the directory, whatever its name. Also if names on disk
/// were changing places, which there takes more than one step.
pub(super) fn again_if_moved<T>(mut f: impl FnMut() -> Result<T, i64>) -> Result<T, i64> {
    let mut tries = 0;
    // A call inside another may come with turns taken.
    let first = BASES.with_borrow(|b| b.0 == 0);
    loop {
        let swaps = first.then(|| follow::way_clear(|| common::turn(DIRECTORIES)));
        let begin = BASES.with_borrow_mut(|b| {
            b.0 += 1;
            b.1.len()
        });
        let r = f();
        let bases = BASES.with_borrow_mut(|b| {
            b.0 -= 1;
            b.1.split_off(begin)
        });
        if r.is_ok() || tries == MOST_TRIES {
            return r;
        }
        tries += 1;
        if swaps.is_some_and(follow::swapped_since) {
            continue;
        }
        if bases.iter().any(|base| base.stale) {
            // Whoever changed the name counted it; this only makes sure of a new look.
            follow::moved();
        } else if !bases
            .iter()
            .any(|b| b.on_disk && folder_renamed_since(b.seen))
        {
            return r;
        }
    }
}

/// For a disk where directories never stop being renamed.
const MOST_TRIES: u32 = 1000;

/// Whether a directory of the disk was renamed since the count was `seen`. There that is all there
/// is to tell why a name was not found: a directory does not stay while something in it is looked
/// up, and may have its name back by now.
fn folder_renamed_since(seen: u64) -> bool {
    // Who renames a directory counts it before giving up the turn.
    drop(common::turn(DIRECTORIES));
    follow::folders() != seen
}

/// The turn of who renames a directory on disk.
const DIRECTORIES: u64 = 0;

/// The turn of who removes or renames the disk file `path`: Windows does both to an open file,
/// and lets several processes that opened it by the name take that one name away.
fn name_turn(path: &std::path::Path) -> common::Turn {
    common::turn(name_number(path))
}

/// What `ask` finds at `path`, on disk. While a rename gives the name another file, Windows may say
/// for a moment that nothing has it, or refuse it: then it is asked again after the rename.
/// Not with a [`name_turn`].
pub(super) fn unless_replaced<T>(
    path: &std::path::Path,
    mut ask: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    use std::io::ErrorKind::{NotFound, PermissionDenied};
    let name = name_number(path);
    let mut tries = 0;
    loop {
        let seen = common::replacements(name);
        match ask() {
            Err(e)
                if matches!(e.kind(), NotFound | PermissionDenied)
                    && tries < MOST_TRIES
                    && common::replaced_since(name, seen) =>
            {
                tries += 1;
                drop(common::turn(name));
            }
            r => return r,
        }
    }
}

fn name_number(path: &std::path::Path) -> u64 {
    use std::hash::{Hash, Hasher};
    // The same in every process: `new` has fixed keys.
    let mut h = std::hash::DefaultHasher::new();
    path.as_os_str().hash(&mut h);
    h.finish() | 1
}

/// Makes what follows, on the name `key` in memory, one step for every process, until what is
/// returned is dropped: a look at a name and the change that depends on it. ESTALE, and then
/// [`again_if_moved`], if a directory that led to the name has another one by now.
///
/// None for a name on an NFS server, which has steps of its own and may take long to answer.
pub(super) fn step(t: &Names, key: &str) -> Result<Option<common::Lock>, i64> {
    if nfs::is_remote(key) {
        return Ok(None);
    }
    let lock = common::lock();
    BASES.with_borrow_mut(|b| {
        for base in b.1.iter_mut().filter(|base| !base.on_disk) {
            if base.seen != follow::moves()
                && t.ram
                    .look(&base.name)
                    .is_none_or(|(ino, _)| ino != base.ino)
            {
                base.stale = true;
                return Err(-ESTALE);
            }
        }
        Ok(())
    })?;
    Ok(Some(lock))
}

/// Remembers where a relative path started, for [`step`] and [`again_if_moved`]. `folders`: the
/// count from before the name was brought up to date.
fn starts_at(t: &Table, dirfd: u64, name: &str, folders: u64) {
    let anchor = if dirfd as u32 == AT_FDCWD as u32 {
        &t.cwd_anchor
    } else {
        match t.fds.get(dirfd as usize) {
            Some(Some(Fd::Dir { anchor, .. })) => anchor,
            _ => return,
        }
    };
    let key = ram_key(t, name);
    if anchor.ino() == 0 || key.as_ref().is_some_and(|key| nfs::is_remote(key)) {
        return;
    }
    BASES.with_borrow_mut(|b| {
        if b.0 > 0 {
            b.1.push(Base {
                name: name.to_string(),
                ino: anchor.ino(),
                seen: if key.is_none() {
                    folders
                } else {
                    anchor.seen()
                },
                on_disk: key.is_none(),
                stale: false,
            });
        }
    });
}

/// Resolves (dirfd, path) to an absolute path. `follow`: follow the link of the last component.
pub fn absolute(dirfd: u64, path: &str, follow: bool) -> Result<String, i64> {
    resolved(dirfd, path, follow, false)
}

fn resolved(dirfd: u64, path: &str, follow: bool, everything: bool) -> Result<String, i64> {
    let mut seen = Seen::default();
    let mut base = String::new();
    if !path.starts_with('/') {
        let folders = follow::folders();
        if dirfd as u32 == AT_FDCWD as u32 {
            follow::settle_cwd();
        } else {
            follow::settle_fd(dirfd);
        }
        base = with(|t| {
            let base = base_of(t, dirfd)?;
            starts_at(t, dirfd, &base, folders);
            Ok::<_, i64>(base)
        })?;
    }
    let name = looking(|t, table| walk(t, table, &base, path, follow, everything, &mut seen));
    // A name that a folder hides is not even said not to be there.
    for (from, to) in &seen.searched {
        crate::cred::search(from, to)?;
    }
    let name = name?;
    for d in &seen.directories {
        match stat_guest(d) {
            Ok(s) if !matches!(s.mode & S_IFMT, S_IFDIR | S_IFLNK) => return Err(-ENOTDIR),
            // "missing/.." is no more there than "missing".
            Err(e) if e == -ENOENT || e == -ENOTDIR => return Err(e),
            _ => {}
        }
    }
    for link in &seen.followed {
        crate::cred::follow(link)?;
    }
    Ok(name)
}

/// Whether a name on the way to `guest` is not a directory: Linux answers ENOTDIR for it, where
/// looking the whole path up finds nothing.
fn through_a_file(guest: &str) -> bool {
    let mut above = guest;
    while let Some(i @ 1..) = above.rfind('/') {
        above = &above[..i];
        match stat_at_point(above) {
            Ok(s) => return !matches!(s.mode & S_IFMT, S_IFDIR | S_IFLNK),
            Err(e) if e == -ENOENT || e == -ENOTDIR => {}
            Err(_) => break,
        }
    }
    false
}

/// The error of an operation that did not find `guest`, or could not change it.
fn way_error(guest: &str, e: i64) -> i64 {
    if (e == -ENOENT || e == -EROFS) && through_a_file(guest) {
        -ENOTDIR
    } else {
        e
    }
}

/// Like `absolute`, but also looking at links in the disk components (used when repeating an
/// operation that did not find the path).
pub fn absolute_with_links(dirfd: u64, path: &str, follow: bool) -> Result<String, i64> {
    resolved(dirfd, path, follow, true)
}

/// Runs `f` on the resolved path; if it does not exist, tries again following the links
/// of the disk. This way the link-free path does not pay for extra queries.
/// A path ending in "/" asks for a directory and follows a last link to it: the calls that
/// create, remove or rename a name do neither, and use [`with_new_path`].
pub fn with_path<T>(
    dirfd: u64,
    path: &str,
    follow: bool,
    mut f: impl FnMut(&str) -> Result<T, i64>,
) -> Result<T, i64> {
    let follow = follow || path.ends_with('/');
    with_new_path(dirfd, path, follow, |g| {
        slash_asks_directory(path, g)?;
        f(g)
    })
}

fn slash_asks_directory(path: &str, guest: &str) -> Result<(), i64> {
    if !path.ends_with('/') {
        return Ok(());
    }
    match stat_at_point(guest) {
        // Only seen now: it is followed on the second attempt.
        Ok(s) if s.mode & S_IFMT == S_IFLNK && !is_proc(guest) => Err(-ELOOP),
        Ok(s) if !matches!(s.mode & S_IFMT, S_IFDIR | S_IFLNK) => Err(-ENOTDIR),
        _ => Ok(()),
    }
}

/// A name that is removed or renamed with a "/" at its end: a link is not followed, and is no
/// directory.
fn slash_names_directory(path: &str, guest: &str) -> Result<(), i64> {
    if path.ends_with('/') && stat_guest(guest).is_ok_and(|s| !s.is_dir()) {
        return Err(-ENOTDIR);
    }
    Ok(())
}

/// Only a new directory is named with a "/" at the end: a taken name is EEXIST as without it,
/// a free one ENOENT.
fn new_name(path: &str, guest: &str) -> Result<(), i64> {
    if !path.ends_with('/') {
        return Ok(());
    }
    Err(if stat_guest(guest).is_ok() {
        -EEXIST
    } else {
        -ENOENT
    })
}

/// "." or "..", when the path ends in one of them.
fn dots(path: &str) -> Option<&str> {
    let last = path.trim_end_matches('/').rsplit('/').next()?;
    matches!(last, "." | "..").then_some(last)
}

/// Like `with_path`, leaving a final "/" to `f`: a name that is taken is EEXIST with or
/// without it.
fn with_new_path<T>(
    dirfd: u64,
    path: &str,
    follow: bool,
    mut f: impl FnMut(&str) -> Result<T, i64>,
) -> Result<T, i64> {
    again_if_moved(|| with_new_path_once(dirfd, path, follow, &mut f))
}

fn with_new_path_once<T>(
    dirfd: u64,
    path: &str,
    follow: bool,
    f: &mut impl FnMut(&str) -> Result<T, i64>,
) -> Result<T, i64> {
    let first = absolute(dirfd, path, follow)?;
    match f(&first) {
        // A program that asks for names that are not there (most do, all the time) must not pay
        // a walk for each: one query says there is no link to follow.
        Err(e)
            if e == -ENOENT && {
                crate::hostfs::found_absent();
                apart(|t| super::link_free(t, &first, follow))
            } =>
        {
            // The same query says so when only the last name is missing: then what is above it
            // are directories.
            Err(if crate::hostfs::found_absent() {
                e
            } else {
                way_error(&first, e)
            })
        }
        Err(e) if e == -ENOENT || e == -ENOTDIR || e == -ELOOP || e == -EACCES || e == -EROFS => {
            let second = absolute_with_links(dirfd, path, follow)?;
            if second == first {
                Err(way_error(&first, e))
            } else {
                f(&second).map_err(|e| way_error(&second, e))
            }
        }
        r => r,
    }
}

/// `lstat` of an already-resolved path.
pub fn stat_guest(guest: &str) -> Result<Stat, i64> {
    let found = stat_at_point(guest).or_else(|e| {
        // A mount point the image lacks: Docker creates it, here it is only listed.
        if e == -ENOENT && super::mounts::is_point(guest) {
            let ino = super::ident(std::path::Path::new(guest));
            Ok(Stat::simple(S_IFDIR | 0o755, 4096, ino))
        } else {
            Err(e)
        }
    });
    // Each mount is a device of its own: `df`, `find -xdev` and `du -x` go by it.
    found.map(|mut s| {
        let dev = super::mounts::dev(guest);
        if dev != 0 {
            s.dev = dev;
        }
        s
    })
}

fn stat_at_point(guest: &str) -> Result<Stat, i64> {
    if is_proc(guest) {
        return super::stat_proc(guest);
    }
    if let Some(s) = super::dev_stat(guest) {
        return Ok(s);
    }
    let r = apart(|t| {
        if let Some(key) = ram_key(t, guest) {
            let _step = step(t, &key)?;
            if !nfs::is_remote(&key) {
                return t.ram.stat(&key).ok_or(-ENOENT);
            }
            let found = match t.ram.get(&key) {
                Some(RamEntry::File(n)) => Ok(n.meta.stat(n.size())),
                Some(RamEntry::Dir(m)) => Ok(m.meta.stat(4096)),
                Some(RamEntry::Link(m, target)) => Ok(m.meta.stat(target.len() as u64)),
                None => Err(-ENOENT),
            };
            return found;
        }
        if let Some(n) = super::overlay::from(guest) {
            return Ok(super::overlay::stat(&n));
        }
        let path = resolve(&t.root, guest)?;
        unless_replaced(&path, || match disk::stat(&path) {
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    && crate::hostfs::recover_missing(&path) =>
            {
                disk::stat(&path)
            }
            r => r,
        })
        .map_err(|e| io_errno(&e))
    });
    match r {
        Err(e) if e == -ENOENT => super::etc::generated(guest).map_or(Err(e), |d| {
            let ino = super::ident(std::path::Path::new(guest));
            Ok(Stat::simple(S_IFREG | 0o644, d.len() as u64, ino))
        }),
        r => r,
    }
}

/// stat/lstat/fstatat.
pub fn stat_at(dirfd: u64, path: &str, follow: bool) -> Result<Stat, i64> {
    let follow = follow || path.ends_with('/');
    with_path(dirfd, path, follow, |g| {
        if !follow && let Some(target) = is_proc(g).then(|| procfs::link(g)).flatten() {
            let ino = super::ident(std::path::Path::new(g));
            let (_, uid, gid) = procfs::permission(g).unwrap_or_default();
            return Ok(Stat {
                dev: super::meta::DEV_PROC,
                uid,
                gid,
                ..Stat::simple(S_IFLNK | 0o777, target.len() as u64, ino)
            });
        }
        let s = stat_guest(g)?;
        // A link only seen now must be followed on the second attempt.
        if follow && s.mode & S_IFMT == S_IFLNK && !is_proc(g) {
            return Err(-ELOOP);
        }
        Ok(s)
    })
}

/// The parent directory of a RAM path must exist, as on Linux.
pub(super) fn require_parent(t: &Names, key: &str) -> Result<(), i64> {
    let parent = match key.rfind('/') {
        Some(0) | None => "/",
        Some(i) => &key[..i],
    };
    match t.ram.look(parent) {
        Some((_, mode)) if mode & S_IFMT == S_IFDIR => Ok(()),
        _ if t.tmpfs.iter().any(|p| p == key) => Ok(()),
        Some(_) => Err(-ENOTDIR),
        None => Err(-ENOENT),
    }
}

/// The [`step`] that gives the name `key`: nothing has it, and its directory exists.
fn free_name(t: &Names, key: &str) -> Result<Option<common::Lock>, i64> {
    let step = step(t, key)?;
    if t.ram.look(key).is_some() {
        return Err(-EEXIST);
    }
    require_parent(t, key)?;
    Ok(step)
}

/// Like `with_path`, and on success notifies inotify with the path the operation applied to.
fn with_warning(
    dirfd: u64,
    path: &str,
    follow: bool,
    kind: u32,
    warning: impl Fn(&str),
    mut f: impl FnMut(&str) -> Result<(), i64>,
) -> Result<(), i64> {
    let mut done = String::new();
    let mut plan = None;
    let r = with_new_path(dirfd, path, follow, |g| {
        // Before it is done, or its notice from Windows would pass for a change of the host.
        plan = Some(inotify::plan(&[(g, kind)]));
        let r = f(g);
        if r.is_ok() {
            done = g.to_string();
        }
        r
    });
    if r.is_ok() {
        warning(&done);
    }
    r
}

fn not_virtual(guest: &str) -> Result<(), i64> {
    if is_proc(guest) {
        Err(-EACCES)
    } else if volume_ro(guest) {
        Err(-EROFS)
    } else {
        Ok(())
    }
}

pub fn mkdir(dirfd: u64, path: &str, mode: u32) -> Result<(), i64> {
    with_warning(
        dirfd,
        path,
        false,
        inotify::CREATED,
        |g| inotify::event(inotify::IN_CREATE, g, true),
        |g| {
            not_virtual(g)?;
            crate::cred::create(g)?;
            apart(|t| {
                let mode = mode & 0o7777 & !t.umask;
                if let Some(key) = ram_key(t, g) {
                    let _step = free_name(t, &key)?;
                    if nfs::is_remote(&key) {
                        return nfs::create(&key, S_IFDIR | mode, "");
                    }
                    let dir = t.ram.node(&key, S_IFDIR | mode)?;
                    return t.ram.add(key, RamEntry::Dir(dir));
                }
                let p = resolve(&t.root, g)?;
                let creation = permissions::Creation::start();
                crate::hostfs::create_dir(&p).map_err(|e| io_errno(&e))?;
                creation.named();
                if mode != 0o755 {
                    disk::change_mode(&p, mode).map_err(|e| io_errno(&e))?;
                }
                if !crate::cred::root() {
                    disk::change_owner(&p, crate::cred::fsuid(), crate::cred::fsgid())
                        .map_err(|e| io_errno(&e))?;
                }
                Ok(())
            })
        },
    )
}

fn has_children(t: &Names, key: &str) -> bool {
    if nfs::is_remote(key) {
        return !t.ram.children(&format!("{key}/")).is_empty();
    }
    t.ram.occupied(key)
}

/// unlink (`dir` false) and rmdir (`dir` true).
pub fn remove(dirfd: u64, path: &str, dir: bool) -> Result<(), i64> {
    if let Some(last) = dots(path) {
        absolute(dirfd, path, false)?;
        return Err(match (dir, last) {
            (false, _) => -EISDIR,
            (true, ".") => -EINVAL,
            (true, _) => -ENOTEMPTY,
        });
    }
    with_warning(
        dirfd,
        path,
        false,
        inotify::GONE,
        |g| {
            if dir {
                follow::moved();
            }
            inotify::deleted(g, dir);
        },
        |g| {
            slash_names_directory(path, g)?;
            not_virtual(g)?;
            crate::cred::delete(g)?;
            if super::is_volume_target(g) {
                // A file cannot be unlinked as a folder, nor a folder as a file.
                return Err(match (stat_guest(g)?.is_dir(), dir) {
                    (true, false) => -EISDIR,
                    (false, true) => -ENOTDIR,
                    _ => -EBUSY,
                });
            }
            apart(|t| {
                if let Some(key) = ram_key(t, g) {
                    // The mount of one file is not a folder.
                    if Space::is_mount(&key) && matches!(t.ram.get(&key), Some(RamEntry::File(_))) {
                        return Err(if dir { -ENOTDIR } else { -EBUSY });
                    }
                    if t.tmpfs.contains(&key) || Space::is_mount(&key) {
                        return Err(if dir { -EBUSY } else { -EISDIR });
                    }
                    let step = step(t, &key)?;
                    return match t.ram.get(&key) {
                        None => Err(-ENOENT),
                        Some(RamEntry::Dir(_)) if !dir => Err(-EISDIR),
                        Some(RamEntry::Dir(_)) if has_children(t, &key) => Err(-ENOTEMPTY),
                        Some(RamEntry::File(_) | RamEntry::Link(..)) if dir => Err(-ENOTDIR),
                        Some(e) => {
                            if nfs::is_remote(&key) {
                                // With another name left, the server keeps the file without
                                // this one.
                                let open = !dir && e.no().meta.attr().nlink <= 1 && e.no().held();
                                drop(e);
                                nfs::remove(&key, dir, open)?;
                            }
                            match t.ram.remove(&key) {
                                Some(RamEntry::File(n) | RamEntry::Link(n, _)) => {
                                    super::gave_back(n.local_size());
                                    n.meta.change(|a| a.nlink = a.nlink.saturating_sub(1));
                                }
                                // Counted before another process can look.
                                Some(RamEntry::Dir(_)) if step.is_some() => follow::moved(),
                                Some(RamEntry::Dir(_)) => {}
                                // Another process removed it in between.
                                None if nfs::is_remote(&key) => {}
                                None => return Err(-ENOENT),
                            }
                            Ok(())
                        }
                    };
                }
                if !dir && super::overlay::remove(g) {
                    return Ok(());
                }
                let p = resolve(&t.root, g)?;
                if dir {
                    super::overlay::before_dir(&p)?;
                }
                let _turn = name_turn(&p);
                // Removing a file is one call when it works; what it is only matters to tell why not.
                if !dir && crate::hostfs::remove_file(&p).is_ok() {
                    return Ok(());
                }
                let s = disk::stat(&p).map_err(|e| io_errno(&e))?;
                if s.is_dir() != dir {
                    return Err(if dir { -ENOTDIR } else { -EISDIR });
                }
                let r = if dir {
                    crate::hostfs::remove_dir(&p)
                } else {
                    // Native symbolic link to a directory: Windows removes it as a directory.
                    crate::hostfs::remove_file(&p).or_else(|e| {
                        if s.mode & S_IFMT == S_IFLNK {
                            crate::hostfs::remove_dir(&p)
                        } else {
                            Err(e)
                        }
                    })
                };
                r.map_err(|e| io_errno(&e))
            })
        },
    )
}

/// What a rename does with who has the new name.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Taken {
    Replace,
    /// `RENAME_NOREPLACE`: EEXIST.
    Refuse,
    /// `RENAME_EXCHANGE`: it gets the old one.
    Exchange,
}

pub fn rename(from_fd: u64, from: &str, to_fd: u64, to: &str, taken: Taken) -> Result<(), i64> {
    again_if_moved(|| rename_once(from_fd, from, to_fd, to, taken))
}

fn rename_once(from_fd: u64, from: &str, to_fd: u64, to: &str, taken: Taken) -> Result<(), i64> {
    let origin = absolute_with_links(from_fd, from, false)?;
    let destination = absolute_with_links(to_fd, to, false)?;
    if through_a_file(&origin) || through_a_file(&destination) {
        return Err(-ENOTDIR);
    }
    if dots(from).is_some() || dots(to).is_some() {
        return Err(-EBUSY);
    }
    // A "/" at the end of either name is only for a directory.
    slash_names_directory(from, &origin)?;
    let swap = taken == Taken::Exchange;
    slash_names_directory(to, if swap { &destination } else { &origin })?;
    not_virtual(&origin)?;
    not_virtual(&destination)?;
    crate::cred::delete(&origin)?;
    if swap {
        crate::cred::delete(&destination)?;
    } else {
        crate::cred::folder(&destination)?;
    }
    if destination.starts_with(&format!("{origin}/")) {
        return Err(-EINVAL);
    }
    if super::is_volume_target(&origin) || super::is_volume_target(&destination) {
        return Err(-EBUSY);
    }
    // As between two mounts of Linux, even if Windows has them on one disk.
    if super::mount_of(parent_of(&origin)) != super::mount_of(parent_of(&destination)) {
        return Err(-EXDEV);
    }
    let is_dir = |g: &str| inotify::active() && stat_guest(g).is_ok_and(|s| s.is_dir());
    let (dir, other_dir) = (is_dir(&origin), swap && is_dir(&destination));
    let all = [
        (origin.as_str(), inotify::GONE),
        (&destination, inotify::CREATED),
        (&destination, inotify::GONE),
        (&origin, inotify::CREATED),
    ];
    let _plan = inotify::plan(if swap { &all } else { &all[..2] });
    let r = apart(|t| match (ram_key(t, &origin), ram_key(t, &destination)) {
        (Some(a), Some(b)) => rename_ram(t, &a, &b, taken),
        (None, None) if swap => exchange_disk(t, &origin, &destination),
        (None, None) => {
            let without_replace = taken == Taken::Refuse;
            if let Some(r) = super::overlay::rename(&origin, &destination, without_replace) {
                return r;
            }
            let a = resolve(&t.root, &origin)?;
            let b = resolve(&t.root, &destination)?;
            super::overlay::before_dir(&a)?;
            let over = name_number(&b);
            let _turns = common::turns(name_number(&a), over);
            let sa = disk::stat(&a).map_err(|e| io_errno(&e))?;
            if sa.is_dir() && super::mounted_below(t, &origin) {
                return Err(-EBUSY);
            }
            if let Ok(sb) = disk::stat(&b) {
                if without_replace {
                    return Err(-EEXIST);
                }
                if sa.ino == sb.ino {
                    return Ok(());
                }
                match (sa.is_dir(), sb.is_dir()) {
                    (false, true) => return Err(-EISDIR),
                    (true, false) => return Err(-ENOTDIR),
                    _ => {}
                }
            }
            if sa.is_dir() {
                let top = super::top_of(t, &origin).0;
                return rename_folder(&a, &b, !without_replace, &top).map_err(|e| io_errno(&e));
            }
            if without_replace {
                crate::hostfs::rename_new(&a, &b)
            } else {
                let _replacing = common::Replacing::start(over);
                rename_over(&a, &b, &super::top_of(t, &origin).0)
            }
            .map_err(|e| held_errno(&e, &[&a, &b]))?;
            follow::moved();
            Ok(())
        }
        _ => Err(-EXDEV),
    });
    if r.is_ok() && origin != destination {
        if swap {
            inotify::exchanged(&origin, &destination, dir, other_dir);
        } else {
            inotify::renamed(&origin, &destination, dir);
        }
    }
    r
}

fn parent_of(guest: &str) -> &str {
    guest.rsplit_once('/').map_or("", |(above, _)| above)
}

/// Renames the directory `a` on disk, in one step unless something in it is open. `top`: the
/// folder of its mount.
fn rename_folder(
    a: &std::path::Path,
    b: &std::path::Path,
    replace: bool,
    top: &std::path::Path,
) -> std::io::Result<()> {
    let turn = common::turn(DIRECTORIES);
    let r = match crate::hostfs::rename_folder(a, b, replace) {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            let _swap = follow::Swap::start(turn);
            let r = crate::hostfs::rename_folder_in_use(a, b, replace, top);
            if r.is_ok() {
                follow::folder_moved();
            }
            return r;
        }
        r => r,
    };
    if r.is_ok() {
        // Before giving up the turn.
        follow::folder_moved();
    }
    drop(turn);
    r
}

/// `RENAME_EXCHANGE` on disk.
fn exchange_disk(t: &Names, a: &str, b: &str) -> Result<(), i64> {
    let (from, to) = (resolve(&t.root, a)?, resolve(&t.root, b)?);
    super::overlay::before_dir(&from)?;
    super::overlay::before_dir(&to)?;
    let _turns = common::turns(name_number(&from), name_number(&to));
    let look = |p| disk::stat(p).map_err(|e| io_errno(&e));
    let (sa, sb) = (look(&from)?, look(&to)?);
    if a.starts_with(&format!("{b}/")) {
        return Err(-EINVAL);
    }
    if sa.ino == sb.ino {
        return Ok(());
    }
    if [(a, &sa), (b, &sb)]
        .iter()
        .any(|(name, s)| s.is_dir() && super::mounted_below(t, name))
    {
        return Err(-EBUSY);
    }
    // The volume cache knows a file by its name.
    crate::files::cache::turn_off_global("names exchanged");
    let _swap = follow::Swap::start(common::turn(DIRECTORIES));
    let r = crate::hostfs::exchange(&from, &to, &super::top_of(t, a).0);
    // Also after a failure, which may have moved one and put it back.
    follow::folder_moved();
    r.map_err(|e| held_errno(&e, &[&from, &to]))
}

/// Renames the file `a` over `b`. Windows refuses it while somebody is still on the way out of the
/// file that had the name before, which is soon over, and while its own kernel has that file, which
/// may last. `top`: the folder of their mount.
fn rename_over(
    a: &std::path::Path,
    b: &std::path::Path,
    top: &std::path::Path,
) -> std::io::Result<()> {
    const SOON: u32 = 5;
    let mut tries = 0;
    loop {
        match crate::hostfs::rename(a, b) {
            Err(e)
                if e.kind() == std::io::ErrorKind::PermissionDenied && !crate::renames::held(b) =>
            {
                if tries == SOON {
                    return crate::hostfs::replace_aside(a, b, top).map_err(|_| e);
                }
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            r => return r,
        }
    }
}

/// For a refusal to take one of `names` away: `EBUSY` when a program of Windows holds it, which
/// Windows calls a denial of access where the name is to be given to another file.
fn held_errno(e: &std::io::Error, names: &[&std::path::Path]) -> i64 {
    if e.kind() == std::io::ErrorKind::PermissionDenied
        && names.iter().any(|p| crate::renames::held(p))
    {
        return -EBUSY;
    }
    io_errno(e)
}

fn rename_ram(t: &Names, a: &str, b: &str, taken: Taken) -> Result<(), i64> {
    if t.tmpfs.iter().any(|p| p == a || p == b) || Space::is_mount(a) || Space::is_mount(b) {
        return Err(-EBUSY);
    }
    let remote = nfs::is_remote(a);
    if !Space::same_mount(a, b) || remote != nfs::is_remote(b) {
        return Err(-EXDEV);
    }
    if remote && taken == Taken::Exchange {
        return Err(-EINVAL);
    }
    let _step = step(t, a)?;
    let is_dir = |mode: u32| mode & S_IFMT == S_IFDIR;
    let (ino, mode) = t.ram.look(a).ok_or(-ENOENT)?;
    require_parent(t, b)?;
    let target = t.ram.look(b);
    match (taken, target) {
        (Taken::Refuse, Some(_)) => return Err(-EEXIST),
        (Taken::Exchange, None) => return Err(-ENOENT),
        _ => {}
    }
    if a.starts_with(&format!("{b}/")) {
        return Err(if taken == Taken::Exchange {
            -EINVAL
        } else {
            -ENOTEMPTY
        });
    }
    // Two names of one file or link: nothing to do.
    if target.is_some_and(|x| x.0 == ino) {
        return Ok(());
    }
    // What is mounted stays at its path: the directories above it cannot leave.
    if is_dir(mode) && super::mounted_below(t, a) {
        return Err(-EBUSY);
    }
    if taken == Taken::Exchange {
        if super::mounted_below(t, b) {
            return Err(-EBUSY);
        }
        t.ram.exchange(a, b)?;
        follow::moved();
        return Ok(());
    }
    if let Some((_, other)) = target {
        match (is_dir(mode), is_dir(other)) {
            (false, true) => return Err(-EISDIR),
            (true, false) => return Err(-ENOTDIR),
            (true, true) if has_children(t, b) => return Err(-ENOTEMPTY),
            _ => {}
        }
        // The server replaces the target; one that is open is put aside first.
        if remote
            && let Some(e) = t.ram.get(b).filter(|e| !matches!(e, RamEntry::Dir(_)))
            && e.no().meta.attr().nlink <= 1
            && e.no().held()
        {
            nfs::remove(b, false, true)?;
        }
    }
    if remote {
        nfs::rename(a, b)?;
    }
    let replaced = match t.ram.rename(a, b) {
        // What the server said meanwhile took the name out already.
        Err(e) if e == -ENOENT && remote => None,
        r => r?,
    };
    if let Some(RamEntry::File(n) | RamEntry::Link(n, _)) = replaced {
        super::gave_back(n.local_size());
        n.meta.change(|x| x.nlink = x.nlink.saturating_sub(1));
    }
    // Counted before another process can look.
    follow::moved();
    Ok(())
}

/// Hard link.
pub fn link(from_fd: u64, from: &str, to_fd: u64, to: &str) -> Result<(), i64> {
    again_if_moved(|| link_once(from_fd, from, to_fd, to))
}

fn link_once(from_fd: u64, from: &str, to_fd: u64, to: &str) -> Result<(), i64> {
    let origin = absolute_with_links(from_fd, from, from.ends_with('/'))?;
    // A link of /proc itself is on another filesystem than any destination.
    if is_proc(&origin) && procfs::link(&origin).is_some() {
        return Err(-EXDEV);
    }
    slash_asks_directory(from, &origin)?;
    link_names(&origin, None, to_fd, to)
}

/// linkat with AT_SYMLINK_FOLLOW: /proc/self/fd/N and cwd stand for what they hold, which is not
/// followed further.
pub fn link_followed(from_fd: u64, from: &str, to_fd: u64, to: &str) -> Result<(), i64> {
    let real = absolute_with_links(from_fd, from, true)?;
    slash_asks_directory(from, &real)?;
    let link = procfs::held_link(&real);
    let of_descriptor = match link {
        Some(procfs::Held::Fd(n)) => {
            super::overlay::ensure(n)?;
            with(|t| parted(t, n))
        }
        _ => None,
    };
    let origin = link
        .and_then(|l| looking(|t, table| held(t, table, l)))
        .unwrap_or(real);
    again_if_moved(|| link_names(&origin, of_descriptor.as_ref(), to_fd, to))
}

/// linkat with AT_EMPTY_PATH: a name for the file of the descriptor itself.
pub fn link_descriptor(fd: u64, to_fd: u64, to: &str) -> Result<(), i64> {
    // A file of the new-file layer goes to the disk, where the descriptor keeps hold of it.
    super::overlay::ensure(fd)?;
    if fd as u32 == AT_FDCWD as u32 {
        follow::settle_cwd();
    } else {
        follow::settle_fd(fd);
    }
    let (origin, held) = with(|t| {
        if fd as u32 == AT_FDCWD as u32 {
            return Ok((t.cwd.clone(), None));
        }
        let e = t.fds.get(fd as usize).and_then(Option::as_ref);
        let e = e.ok_or(-EBADF)?;
        // As Linux since 6.10: without CAP_DAC_READ_SEARCH (which root in a container lacks),
        // only the credentials that opened a descriptor may name its file.
        if !crate::caps::has(DAC_READ_SEARCH)
            && super::opened_with(e).is_some_and(|c| c != crate::cred::stamp())
        {
            return Err(-ENOENT);
        }
        let name = super::name_of(e);
        // A pipe or a socket is on a filesystem of its own.
        if !name.starts_with('/') {
            return Err(-EXDEV);
        }
        Ok((name, parted(t, fd)))
    })?;
    again_if_moved(|| link_names(&origin, held.as_ref(), to_fd, to))
}

/// The file of a descriptor whose name is no longer one of it: renamed, removed, or the name
/// given to another file. What goes through the descriptor still reaches this one.
enum Parted {
    Ram(Arc<RamNode>),
    Disk(std::path::PathBuf),
    /// A file of `O_TMPFILE` on disk, and where it is kept.
    Unnamed(std::fs::File, std::path::PathBuf),
    /// No name is left: Linux gives it no other.
    Gone,
}

/// None: the name the descriptor was opened by is still one of its file (or nothing but the name
/// is known, as of a directory, a FIFO or a file of an NFS volume).
fn parted(t: &Table, fd: u64) -> Option<Parted> {
    match t.fds.get(fd as usize)?.as_ref()? {
        Fd::Ram { node, name, .. } if node.remote() == 0 => {
            if t.ram.get(name).is_some_and(|e| Arc::ptr_eq(e.no(), node)) {
                None
            } else if node.meta.attr().nlink == 0 && !node.unnamed() {
                Some(Parted::Gone)
            } else {
                Some(Parted::Ram(Arc::clone(node)))
            }
        }
        Fd::File { f, name, .. } if lost_name(&t.root, name, f) => {
            let now = crate::hostfs::current_name(f);
            crate::trace!("descriptor {fd}, opened as {name}, is now {now:?}");
            Some(match now {
                Some(path) if disk::unnamed(&path) => match f.try_clone() {
                    Ok(f) if disk::may_be_named(&path) => Parted::Unnamed(f, path),
                    _ => Parted::Gone,
                },
                Some(path) => Parted::Disk(path),
                None => Parted::Gone,
            })
        }
        _ => None,
    }
}

/// Whether `name` stopped being a name of the open file `f`.
fn lost_name(root: &std::path::Path, name: &str, f: &std::fs::File) -> bool {
    let (Ok(path), Ok(held)) = (resolve(root, name), disk::stat_handle(f)) else {
        return false;
    };
    disk::stat(&path).map_or(true, |s| s.ino != held.ino)
}

/// Gives `destination` to the file of `origin`, or to the one `parted` from that name.
fn link_names(origin: &str, parted: Option<&Parted>, to_fd: u64, to: &str) -> Result<(), i64> {
    let origin = origin.to_string();
    let destination = absolute_with_links(to_fd, to, false)?;
    if through_a_file(&origin) || through_a_file(&destination) {
        return Err(-ENOTDIR);
    }
    new_name(to, &destination)?;
    not_virtual(&origin)?;
    not_virtual(&destination)?;
    // A taken name is reported first, then what may not be linked, then the folder.
    if parted.is_none()
        && stat_guest(&destination).is_err()
        && let Ok(s) = stat_guest(&origin)
    {
        crate::cred::hard_link(&s)?;
    }
    crate::cred::create(&destination)?;
    // Two names for the same file: the volume cache does not tell the two paths apart.
    crate::files::cache::turn_off_global("hard link");
    let _plan = inotify::plan(&[(&destination, inotify::CREATED)]);
    let r = apart(|t| match (ram_key(t, &origin), ram_key(t, &destination)) {
        (Some(a), Some(b)) => {
            if !Space::same_mount(&a, &b) {
                return Err(-EXDEV);
            }
            let _step = step(t, &b)?;
            // A symbolic link gets a second name like any file: it is the link that is named.
            let entry = match parted {
                Some(Parted::Ram(n)) => RamEntry::File(Arc::clone(n)),
                Some(_) => {
                    return Err(if t.ram.contains_key(&b) {
                        -EEXIST
                    } else {
                        -ENOENT
                    });
                }
                None => match t.ram.get(&a) {
                    Some(RamEntry::Dir(_)) => return Err(-EPERM),
                    Some(e) => e,
                    None => return Err(-ENOENT),
                },
            };
            let n = Arc::clone(entry.no());
            if t.ram.contains_key(&b) {
                return Err(-EEXIST);
            }
            require_parent(t, &b)?;
            // The last name may have gone since the descriptor was looked at.
            if n.meta.attr().nlink == 0 && !n.unnamed() {
                return Err(-ENOENT);
            }
            if nfs::is_remote(&a) {
                nfs::link(&a, &b)?;
            }
            t.ram.add(b, entry)?;
            n.meta.change(|x| x.nlink += 1);
            if n.unnamed() {
                n.define_unnamed(false);
            }
            Ok(())
        }
        (None, None) => {
            let b = resolve(&t.root, &destination)?;
            let a = match parted {
                Some(Parted::Unnamed(f, path)) => {
                    if super::mount_of(&origin) != super::mount_of(parent_of(&destination)) {
                        return Err(-EXDEV);
                    }
                    return disk::give_name(f, path, &b).map_err(|e| io_errno(&e));
                }
                Some(Parted::Disk(path)) => path.clone(),
                Some(_) if disk::stat(&b).is_ok() => return Err(-EEXIST),
                Some(_) => return Err(-ENOENT),
                None => resolve(&t.root, &origin)?,
            };
            if disk::stat(&a).map_err(|e| io_errno(&e))?.is_dir() {
                return Err(-EPERM);
            }
            if super::mount_of(&origin) != super::mount_of(parent_of(&destination)) {
                return Err(if disk::stat(&b).is_ok() {
                    -EEXIST
                } else {
                    -EXDEV
                });
            }
            match crate::hostfs::hard_link(&a, &b) {
                Err(e)
                    if e.kind() == std::io::ErrorKind::PermissionDenied
                        && disk::single_name_link(&a) =>
                {
                    // The volume cache knows a file by its name.
                    crate::files::cache::turn_off_global("link with a second name");
                    let _swap = follow::Swap::start(common::turn(DIRECTORIES));
                    let r = disk::link_to_link(&a, &b, &super::top_of(t, &origin).0);
                    follow::folder_moved();
                    r
                }
                r => r,
            }
            .map_err(|e| io_errno(&e))
        }
        _ => Err(-EXDEV),
    });
    if r.is_ok() {
        inotify::event(inotify::IN_CREATE, &destination, false);
    }
    r
}

pub fn symlink(target: &str, dirfd: u64, path: &str) -> Result<(), i64> {
    if target.is_empty() {
        return Err(-ENOENT);
    }
    with_warning(
        dirfd,
        path,
        false,
        inotify::CREATED,
        |g| inotify::event(inotify::IN_CREATE, g, false),
        |g| {
            new_name(path, g)?;
            not_virtual(g)?;
            may_name(g)?;
            apart(|t| {
                if let Some(key) = ram_key(t, g) {
                    let _step = free_name(t, &key)?;
                    if nfs::is_remote(&key) {
                        return nfs::create(&key, S_IFLNK | 0o777, target);
                    }
                    let m = t.ram.node(&key, S_IFLNK | 0o777)?;
                    m.define_target(target)?;
                    return t.ram.add(key, RamEntry::Link(m, target.to_string()));
                }
                let p = resolve(&t.root, g)?;
                let limit = volume_of(g).map_or_else(|| t.root.clone(), |(v, _)| v.host.clone());
                let creation = permissions::Creation::start();
                disk::create_link(&p, target, &limit).map_err(|e| io_errno(&e))?;
                creation.named();
                if !crate::cred::root() {
                    disk::change_owner(&p, crate::cred::fsuid(), crate::cred::fsgid())
                        .map_err(|e| io_errno(&e))?;
                }
                Ok(())
            })
        },
    )
}

pub fn readlink(dirfd: u64, path: &str) -> Result<String, i64> {
    // readlinkat(fd, "") reads the link an O_PATH descriptor holds.
    if path.is_empty() {
        let name = super::path_only(dirfd as u32 as u64).ok_or(-ENOENT)?;
        return apart(|t| link_target(t, &name)).ok_or(-ENOENT);
    }
    with_path(dirfd, path, false, |g| {
        if is_proc(g) {
            if procfs::link_denied(g) {
                return Err(-EACCES);
            }
            return procfs::link(g).ok_or(-EINVAL);
        }
        let exist = stat_guest(g)?;
        if exist.mode & S_IFMT != S_IFLNK {
            return Err(-EINVAL);
        }
        apart(|t| link_target(t, g)).ok_or(-EINVAL)
    })
}

/// Attributes to change on an already-resolved path.
#[derive(Clone, Copy)]
pub enum Change {
    Mode(u32),
    Owner(u32, u32),
    Times(Option<Time>, Option<Time>),
}

fn change_meta(m: &Meta, change: Change) {
    m.change(|a| match change {
        Change::Mode(p) => a.mode = (a.mode & S_IFMT) | (p & 0o7777),
        Change::Owner(u, g) => {
            if u != u32::MAX {
                a.uid = u;
            }
            if g != u32::MAX {
                a.gid = g;
            }
        }
        Change::Times(at, mt) => {
            a.atime = at.unwrap_or(a.atime);
            a.mtime = mt.unwrap_or(a.mtime);
        }
    });
}

/// The change on a RAM file, or on the server's file it stands for.
fn change_node(node: &Arc<RamNode>, change: Change) -> Result<(), i64> {
    if node.remote() == 0 {
        change_meta(&node.meta, change);
        return Ok(());
    }
    let (mut mode, mut owner, mut times) = (None, (None, None), (None, None));
    match change {
        Change::Mode(m) => mode = Some(m & 0o7777),
        Change::Owner(u, g) => {
            owner = ((u != u32::MAX).then_some(u), (g != u32::MAX).then_some(g));
        }
        Change::Times(a, m) => times = (a, m),
    }
    nfs::set(node, mode, owner, None, times)
}

fn change_guest(g: &str, change: Change) -> Result<(), i64> {
    let _plan = inotify::plan(&[(g, inotify::MODIFIED)]);
    let r = change_guest_without_warning(g, change);
    if r.is_ok() {
        inotify::event(inotify::IN_ATTRIB, g, false);
    }
    r
}

fn change_guest_without_warning(g: &str, change: Change) -> Result<(), i64> {
    not_virtual(g)?;
    crate::cred::change(
        g,
        if let Change::Owner(u, grp) = change {
            Some((u, grp))
        } else {
            None
        },
    )?;
    if super::dev_stat(g).is_some() {
        return Ok(());
    }
    apart(|t| {
        if let Some(key) = ram_key(t, g) {
            let entry = t.ram.get(&key).ok_or(-ENOENT)?;
            return change_node(entry.no(), change);
        }
        let p = resolve(&t.root, g)?;
        let r = match change {
            Change::Mode(m) => disk::change_mode(&p, m),
            Change::Owner(u, g) => disk::change_owner(&p, u, g),
            Change::Times(a, m) => disk::change_times(&p, a, m),
        };
        r.map_err(|e| io_errno(&e))
    })
}

/// chmod, chown and utime by path. Without `follow`, a symbolic link is changed itself.
pub fn change_at(dirfd: u64, path: &str, follow: bool, change: Change) -> Result<(), i64> {
    with_path(dirfd, path, follow, |g| {
        if is_proc(g) {
            return change_proc(g, follow, change);
        }
        if !follow {
            refuse_link_mode(g, change)?;
        } else if apart(|t| ram_key(t, g).is_none())
            && stat_guest(g).is_ok_and(|s| s.mode & S_IFMT == S_IFLNK)
        {
            // A link of the disk that the first resolution did not look at (a volume Elfo keeps):
            // the second one follows it.
            return Err(-ELOOP);
        }
        change_guest(g, change)
    })
}

/// Linux has no mode to change on a symbolic link.
fn refuse_link_mode(g: &str, change: Change) -> Result<(), i64> {
    if matches!(change, Change::Mode(_)) && stat_guest(g)?.mode & S_IFMT == S_IFLNK {
        return Err(-EOPNOTSUPP);
    }
    Ok(())
}

/// A change by a /proc path. `/proc/self/fd/N` and the other links of /proc lead to what they
/// name: this is how C libraries act on an O_PATH descriptor.
fn change_proc(g: &str, follow: bool, change: Change) -> Result<(), i64> {
    let target = procfs::link(g).filter(|_| g != "/proc/self" && g != "/proc/mounts");
    let entry = procfs::lookup(g);
    let Some(target) = target else {
        return match entry {
            Some(_) => change_guest(g, change),
            None => Err(-ENOENT),
        };
    };
    if !follow {
        // The /proc link itself: a link has no mode, and procfs takes the rest.
        return match change {
            Change::Mode(_) => Err(-EOPNOTSUPP),
            _ => Ok(()),
        };
    }
    match entry {
        Some(procfs::Entry::Fd(n)) => change_fd(n, change),
        _ => change_at(AT_FDCWD, &target, true, change),
    }
}

/// An empty path with AT_EMPTY_PATH: the descriptor itself, or the current directory.
pub fn change_empty(dirfd: u64, change: Change) -> Result<(), i64> {
    if dirfd as u32 == AT_FDCWD as u32 {
        change_at(AT_FDCWD, ".", true, change)
    } else {
        change_fd(dirfd, change)
    }
}

/// fchmod, fchown and futimens, which refuse an O_PATH descriptor.
pub fn change_open(fd: u64, change: Change) -> Result<(), i64> {
    if super::is_path(fd) {
        return Err(-EBADF);
    }
    change_fd(fd, change)
}

/// The change on what a descriptor holds.
fn change_fd(fd: u64, change: Change) -> Result<(), i64> {
    if let Some(name) = super::path_only(fd) {
        refuse_link_mode(&name, change)?;
        return change_guest(&name, change);
    }
    // The file itself answers: its name may be gone or be another's by now.
    if let Some(r) = super::on_file(fd, |h| h.change(change)) {
        return match r? {
            Some(name) => change_guest(&name, change),
            None => Ok(()),
        };
    }
    follow::settle_fd(fd);
    let name = with(|t| match t.fds.get(fd as usize) {
        // Removed: only what the temp FS still holds of it can change.
        Some(Some(Fd::Dir { anchor, .. })) if anchor.gone() => match anchor.node() {
            Some(node) => change_node(node, change).map(|()| None),
            None => Ok(None),
        },
        Some(Some(Fd::Dir { name, .. })) => Ok(Some(name.clone())),
        Some(Some(_)) => Ok(None),
        _ => Err(-EBADF),
    })?;
    name.map_or(Ok(()), |g| change_guest(&g, change))
}

impl super::Held {
    /// The change on the file. Of one on disk that still has the name it was opened by, that name,
    /// by which it is to be changed.
    fn change(&self, change: Change) -> Result<Option<String>, i64> {
        match &self.what {
            super::Regular::Ram(node, _) => {
                if !crate::cred::root() {
                    let new_owner = match change {
                        Change::Owner(u, g) => Some((u, g)),
                        _ => None,
                    };
                    crate::cred::change_held(&node.meta.stat(0), new_owner)?;
                }
                change_node(node, change)?;
            }
            super::Regular::Disk(f) => {
                let root = &self.names.root;
                if !lost_name(root, &self.name, f) {
                    return Ok(Some(self.name.clone()));
                }
                let _plan = inotify::plan(&[(&self.name, inotify::MODIFIED)]);
                change_handle(root, &self.name, f, change)?;
            }
        }
        inotify::event(inotify::IN_ATTRIB, &self.name, false);
        Ok(None)
    }
}

/// The change on the open disk file `f`, whose `name` is no longer its own.
fn change_handle(
    root: &std::path::Path,
    name: &str,
    f: &std::fs::File,
    change: Change,
) -> Result<(), i64> {
    if volume_ro(name) {
        return Err(-EROFS);
    }
    let (stat, id) = disk::read_stat(f).map_err(|e| io_errno(&e))?;
    if !crate::cred::root() {
        let new_owner = match change {
            Change::Owner(u, g) => Some((u, g)),
            _ => None,
        };
        crate::cred::change_held(&stat, new_owner)?;
    }
    // The name only tells which root records the change: the file is known by its identity.
    let path = resolve(root, name)?;
    let new = |v: u32| (v != u32::MAX).then_some(v);
    match change {
        Change::Mode(m) => {
            let mode = (stat.mode & S_IFMT) | (m & 0o7777);
            permissions::define(&path, id, Some(mode), None, None);
        }
        Change::Owner(u, g) => permissions::define(&path, id, None, new(u), new(g)),
        Change::Times(a, m) => {
            disk::change_times_of(f, a, m).map_err(|e| io_errno(&e))?;
        }
    }
    Ok(())
}

/// The folder a process of the container starts in: as runc, with the access of root, and with
/// that of its user only where root has none.
pub fn chdir_at_start(path: &str) -> Result<(), i64> {
    crate::cred::as_root(|| chdir(path)).or_else(|_| chdir(path))
}

pub fn chdir(path: &str) -> Result<(), i64> {
    with_path(AT_FDCWD, path, true, |g| {
        if !stat_guest(g)?.is_dir() {
            return Err(-ENOTDIR);
        }
        crate::cred::search(g, g)?;
        let anchor = apart(|t| {
            let _step = match ram_key(t, g) {
                Some(key) => step(t, &key)?,
                None => None,
            };
            follow::Anchor::found(t, g)
        })?;
        with(|t| (t.cwd, t.cwd_anchor) = (g.to_string(), anchor));
        Ok(())
    })?;
    procfs::publish();
    Ok(())
}

pub fn fchdir(fd: u64) -> Result<(), i64> {
    follow::settle_fd(fd);
    let name = with(|t| match t.fds.get(fd as usize) {
        Some(Some(Fd::Dir { name, .. })) => Some(name.clone()),
        _ => None,
    });
    if let Some(name) = name.filter(|name| !is_proc(name)) {
        crate::cred::search(&name, &name)?;
    }
    let done = with(|t| match t.fds.get(fd as usize) {
        Some(Some(Fd::Dir { name, anchor, .. })) => {
            (t.cwd, t.cwd_anchor) = (name.clone(), anchor.clone());
            Ok(())
        }
        Some(Some(_)) => Err(-ENOTDIR),
        _ => Err(-EBADF),
    });
    if done.is_ok() {
        procfs::publish();
    }
    done
}

pub fn cwd() -> String {
    follow::settle_cwd();
    with(|t| t.root_outside(&t.cwd))
}

/// Whether the current directory was removed, as of the last [`cwd`].
pub fn cwd_removed() -> bool {
    with(|t| t.cwd_anchor.gone())
}

/// chroot(path): the guest's root becomes the directory `path`.
pub fn chroot(path: &str) -> Result<(), i64> {
    let destination = with_path(AT_FDCWD, path, true, |g| {
        if stat_guest(g)?.is_dir() {
            Ok(g.to_string())
        } else {
            Err(-ENOTDIR)
        }
    })?;
    with(|t| Arc::make_mut(&mut t.names).jail = destination.trim_end_matches('/').to_string());
    procfs::publish();
    Ok(())
}

pub fn umask_now() -> u32 {
    with(|t| t.umask)
}

/// Swaps the creation mask and returns the previous one.
pub fn umask(new: u32) -> u32 {
    with(|t| std::mem::replace(&mut Arc::make_mut(&mut t.names).umask, new & 0o777))
}

/// truncate(path, len).
pub fn truncate_path(path: &str, len: u64) -> Result<(), i64> {
    with_path(AT_FDCWD, path, true, |g| {
        not_virtual(g)?;
        crate::cred::truncate(g)?;
        let target = apart(|t| {
            if let Some(key) = ram_key(t, g) {
                return match t.ram.get(&key) {
                    Some(RamEntry::File(n)) => Ok(Ok(n)),
                    Some(RamEntry::Dir(_)) => Err(-EISDIR),
                    _ => Err(-ENOENT),
                };
            }
            resolve(&t.root, g).map(Err)
        })?;
        let _plan = inotify::plan(&[(g, inotify::MODIFIED)]);
        let r = match target {
            Ok::<Arc<RamNode>, _>(n) => n.set_len(len),
            Err(p) => crate::hostfs::Open::new()
                .write(true)
                .open(p)
                .and_then(|f| crate::mm::with_disk_loose(|| f.set_len(len)))
                .map_err(|e| io_errno(&e)),
        };
        if r.is_ok() {
            inotify::event(inotify::IN_MODIFY, g, false);
        }
        r
    })
}

/// A new name by a user other than root: the folder's w and x, after a taken name (see
/// `cred::create`). Root needs none, and is spared the lookup.
fn may_name(g: &str) -> Result<(), i64> {
    if crate::cred::root() {
        return Ok(());
    }
    crate::cred::create(g)
}

/// mknod: regular file, FIFO and the socket node; devices give EPERM (only root creates them).
pub fn mknod(dirfd: u64, path: &str, mode: u32) -> Result<(), i64> {
    make_node(dirfd, path, mode).map(drop)
}

/// The same, with the name and the inode of what was made, whatever has the name by now (the
/// inode is 0 on an NFS server).
pub fn make_node(dirfd: u64, path: &str, mode: u32) -> Result<(String, u64), i64> {
    // S_IFSOCK is the node created by the bind of an AF_UNIX socket.
    const S_IFSOCK: u32 = 0o140000;
    const S_IFIFO: u32 = 0o010000;
    const S_IFCHR: u32 = 0o020000;
    const S_IFBLK: u32 = 0o060000;
    // Linux judges the type before the path, and the right to make a device after the folder's.
    let kind = match mode & S_IFMT {
        0 => Some(S_IFREG),
        k @ (S_IFREG | S_IFSOCK | S_IFIFO) => Some(k),
        S_IFCHR | S_IFBLK => None,
        S_IFDIR => return Err(-EPERM),
        _ => return Err(-EINVAL),
    };
    let (ino, made) = (Cell::new(0), RefCell::new(String::new()));
    with_warning(
        dirfd,
        path,
        false,
        inotify::CREATED,
        |g| {
            made.replace(g.to_string());
            inotify::event(inotify::IN_CREATE, g, false);
        },
        |g| {
            new_name(path, g)?;
            not_virtual(g)?;
            may_name(g)?;
            let Some(kind) = kind else {
                return Err(-EPERM);
            };
            apart(|t| {
                let perm = mode & 0o7777 & !t.umask;
                if let Some(key) = ram_key(t, g) {
                    let _step = free_name(t, &key)?;
                    if nfs::is_remote(&key) {
                        return nfs::create(&key, kind | perm, "");
                    }
                    let n = t.ram.node(&key, S_IFREG | 0o644)?;
                    n.meta.change(|a| a.mode = kind | perm);
                    ino.set(n.meta.ino);
                    return t.ram.add(key, RamEntry::File(n));
                }
                let p = resolve(&t.root, g)?;
                let creation = permissions::Creation::start();
                let f = super::disk::create_new(&p).map_err(|e| io_errno(&e))?;
                creation.named();
                ino.set(super::disk::stat_handle(&f).map_or(0, |s| s.ino));
                let done = if crate::cred::root() {
                    super::disk::write_mode(&p, &f, kind | perm)
                } else {
                    super::disk::write_attributes(
                        &p,
                        &f,
                        kind | perm,
                        crate::cred::fsuid(),
                        crate::cred::fsgid(),
                    )
                };
                done.map_err(|e| io_errno(&e))
            })
        },
    )?;
    Ok((made.into_inner(), ino.get()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Error, ErrorKind::NotFound};

    #[test]
    fn a_name_being_replaced_is_asked_about_again() {
        let path = std::path::Path::new(r"D:\nowhere\replaced");
        let name = name_number(path);
        // Nobody renames over it: what it answers is what there is.
        let mut asked = 0;
        let r = unless_replaced(path, || {
            asked += 1;
            Err::<(), _>(Error::from(NotFound))
        });
        assert!(r.is_err() && asked >= 1);
        // A rename that ends while it is asked about, and one that goes on.
        for ends in [true, false] {
            let mut held = Some((common::turn(name), common::Replacing::start(name)));
            std::thread::scope(|s| {
                let (tell, told) = std::sync::mpsc::channel();
                let reader = s.spawn(move || {
                    let mut asked = 0;
                    unless_replaced(path, || {
                        asked += 1;
                        if asked > 1 {
                            return Ok(());
                        }
                        let (go, went) = std::sync::mpsc::channel();
                        tell.send(go).expect("sent");
                        if ends {
                            went.recv().expect("the end of the rename");
                        }
                        Err(Error::from(NotFound))
                    })
                });
                let go: std::sync::mpsc::Sender<()> = told.recv().expect("asked");
                if !ends {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                let (turn, replacing) = held.take().expect("held");
                drop(replacing);
                drop(turn);
                let _ = go.send(());
                assert!(reader.join().expect("the reader").is_ok(), "ends: {ends}");
            });
        }
    }
}
