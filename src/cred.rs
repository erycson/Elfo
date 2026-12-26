//! Guest user: real, effective and saved ids, supplementary groups and the file
//! permission barrier. Whoever runs as root (the default) passes straight through at no cost: each
//! check starts with a test of one integer.

use crate::files::{self, S_IFDIR, S_IFMT, S_IFREG, Stat};
use crate::sys::errno::{EEXIST, ENOENT, ENOTDIR};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};

const EPERM: i64 = 1;
const EACCES: i64 = 13;
const EINVAL: i64 = 22;
const EFAULT: i64 = 14;

pub const R: u32 = 4;
pub const W: u32 = 2;
pub const X: u32 = 1;

static UID: AtomicU32 = AtomicU32::new(0);
static EUID: AtomicU32 = AtomicU32::new(0);
static SUID: AtomicU32 = AtomicU32::new(0);
static GID: AtomicU32 = AtomicU32::new(0);
static EGID: AtomicU32 = AtomicU32::new(0);
static SGID: AtomicU32 = AtomicU32::new(0);
/// The ids of file access (`setfsuid`): the effective ones, until a program says otherwise.
static FSUID: AtomicU32 = AtomicU32::new(0);
static FSGID: AtomicU32 = AtomicU32::new(0);
static GROUPS: Mutex<Vec<u32>> = Mutex::new(Vec::new());
/// The `group_add` ones, which every process the container is asked to run (`exec`) also has.
static ADDED: Mutex<Vec<u32>> = Mutex::new(Vec::new());

const CAP_CHOWN: usize = 0;
const CAP_DAC_OVERRIDE: usize = 1;
const CAP_DAC_READ_SEARCH: usize = 2;
const CAP_FOWNER: usize = 3;

/// Whether files are root's to use, with this capability.
fn can(cap: usize) -> bool {
    FSUID.load(Relaxed) == 0 && crate::caps::has(cap)
}

/// True for root, unless it was denied CAP_DAC_OVERRIDE: no permission checks.
pub fn root() -> bool {
    can(CAP_DAC_OVERRIDE)
}

/// Whether every folder lets the user through.
pub fn searches_all() -> bool {
    root() || can(CAP_DAC_READ_SEARCH)
}

/// Whether what the user makes is root's and of its group, as what nobody recorded an owner of.
pub fn makes_roots() -> bool {
    fsuid() == 0 && fsgid() == 0
}

pub fn euid() -> u32 {
    EUID.load(Relaxed)
}

pub fn fsuid() -> u32 {
    FSUID.load(Relaxed)
}

pub fn fsgid() -> u32 {
    FSGID.load(Relaxed)
}

/// Whether the caller may use a device node of group `gid` and mode 0660.
pub fn may_use_group_device(gid: u32) -> bool {
    root() || fsuid() == 0 || fsgid() == gid || groups().contains(&gid)
}

/// `setfsuid`/`setfsgid`: always returns the previous id, changed or not.
pub fn define_fs(gid: bool, value: u32) -> i64 {
    let (fs, ids) = if gid {
        (&FSGID, [&GID, &EGID, &SGID])
    } else {
        (&FSUID, [&UID, &EUID, &SUID])
    };
    let before = fs.load(Relaxed);
    let held = ids.iter().any(|a| a.load(Relaxed) == value) || value == before;
    if value != u32::MAX && (held || crate::caps::has(if gid { 6 } else { 7 })) {
        fs.store(value, Relaxed);
        if value != before {
            renewed();
            crate::ptrace::new_ids();
            crate::sys::proc::forget_parent();
            crate::procfs::publish();
        }
    }
    i64::from(before)
}

/// Counts the credentials this process has had: Linux makes new ones at each change and at each
/// execve, and a fork gives the child its own.
static CREDENTIALS: AtomicU32 = AtomicU32::new(0);

/// Tells the credentials the caller has now from any others, those of another process included.
pub fn stamp() -> u64 {
    u64::from(std::process::id()) << 32 | u64::from(CREDENTIALS.load(Relaxed))
}

pub fn renewed() {
    CREDENTIALS.fetch_add(1, Relaxed);
}

pub fn egid() -> u32 {
    EGID.load(Relaxed)
}

/// (uid, euid, suid, gid, egid, sgid)
pub fn ids() -> [u32; 6] {
    [
        UID.load(Relaxed),
        EUID.load(Relaxed),
        SUID.load(Relaxed),
        GID.load(Relaxed),
        EGID.load(Relaxed),
        SGID.load(Relaxed),
    ]
}

/// `group_add`: names (from the image's /etc/group) or numbers join the supplementary groups.
pub fn add_groups(list: &[&str]) -> Result<(), String> {
    let file = lines("/etc/group");
    let mut add = Vec::new();
    for g in list {
        let id = match g.parse::<u32>() {
            Ok(n) => n,
            Err(_) => file
                .iter()
                .find(|l| l.first().map(String::as_str) == Some(*g))
                .and_then(|l| l.get(2)?.parse().ok())
                .ok_or_else(|| {
                    format!("Unable to find group {g}: no matching entries in group file")
                })?,
        };
        add.push(id);
    }
    ADDED.lock().expect("groups").clone_from(&add);
    let mut cur = GROUPS.lock().expect("groups");
    for id in add {
        if !cur.contains(&id) {
            cur.push(id);
        }
    }
    Ok(())
}

/// Supplementary groups as /proc/self/status shows them.
pub fn group_list() -> String {
    groups()
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

fn groups() -> Vec<u32> {
    GROUPS.lock().expect("groups").clone()
}

fn lines(file: &str) -> Vec<Vec<String>> {
    let Ok(data) = files::read_everything(files::ops::AT_FDCWD, file) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&data)
        .lines()
        .map(|l| l.split(':').map(str::to_string).collect())
        .collect()
}

/// `user` from the manifest: `name`, `uid`, `name:group` or `uid:gid`, resolved through the image's
/// /etc/passwd and /etc/group. A name that does not exist is an error, as in Docker.
pub fn define_user(user: &str) -> Result<(), String> {
    // Always from scratch: the caller may have changed identity (`gosu`) before an `exec`.
    let user = if user.is_empty() { "0" } else { user };
    let (u, g) = match user.split_once(':') {
        Some((u, g)) => (u, Some(g)),
        None => (user, None),
    };
    let passwd = lines("/etc/passwd");
    let groups_file = lines("/etc/group");
    let (uid, gid_default, name) = match u.parse::<u32>() {
        Ok(n) => {
            let l = passwd
                .iter()
                .find(|l| l.get(2).and_then(|x| x.parse().ok()) == Some(n));
            (
                n,
                l.and_then(|l| l.get(3)?.parse().ok()).unwrap_or(0),
                l.map(|l| l[0].clone()),
            )
        }
        // `root` is 0 even in an image without /etc/passwd.
        Err(_) if u == "root" && passwd.is_empty() => (0, 0, None),
        Err(_) => {
            let l = passwd
                .iter()
                .find(|l| l.first().map(String::as_str) == Some(u))
                .ok_or_else(|| format!("user {u}: does not exist in the image's /etc/passwd"))?;
            let n = l
                .get(2)
                .and_then(|x| x.parse().ok())
                .ok_or("invalid passwd")?;
            (
                n,
                l.get(3).and_then(|x| x.parse().ok()).unwrap_or(0),
                Some(l[0].clone()),
            )
        }
    };
    let gid = match g {
        None => gid_default,
        Some(g) => match g.parse::<u32>() {
            Ok(n) => n,
            Err(_) => groups_file
                .iter()
                .find(|l| l.first().map(String::as_str) == Some(g))
                .and_then(|l| l.get(2)?.parse().ok())
                .ok_or_else(|| format!("user {user}: group {g} does not exist in /etc/group"))?,
        },
    };
    // As Docker: the primary group and, unless one was named, those that list the user.
    let mut supplementary = vec![gid];
    if g.is_none()
        && let Some(n) = &name
    {
        for l in &groups_file {
            if l.get(3).is_some_and(|m| m.split(',').any(|x| x == n))
                && let Some(id) = l.get(2).and_then(|x| x.parse().ok())
                && !supplementary.contains(&id)
            {
                supplementary.push(id);
            }
        }
    }
    set_identity(uid, gid, supplementary);
    Ok(())
}

/// The home of the user of this process, as runc looks it up: the entry of the uid in
/// /etc/passwd, `/` without one.
pub fn home() -> String {
    let uid = UID.load(Relaxed);
    lines("/etc/passwd")
        .into_iter()
        .find(|l| l.get(2).and_then(|x| x.parse().ok()) == Some(uid))
        .and_then(|mut l| (l.len() > 5).then(|| l.swap_remove(5)))
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "/".to_string())
}

fn set_identity(uid: u32, gid: u32, mut groups: Vec<u32>) {
    for a in [&UID, &EUID, &SUID, &FSUID] {
        a.store(uid, Relaxed);
    }
    for a in [&GID, &EGID, &SGID, &FSGID] {
        a.store(gid, Relaxed);
    }
    for id in ADDED.lock().expect("groups").iter() {
        if !groups.contains(id) {
            groups.push(*id);
        }
    }
    // The kernel keeps the list sorted.
    groups.sort_unstable();
    *GROUPS.lock().expect("groups") = groups;
}

/// Can the user do `wants` (R/W/X bits) on an object with this permission?
pub fn allow(st: &Stat, wants: u32) -> bool {
    let caps = crate::caps::effective();
    allows(st, wants, fsuid(), FSGID.load(Relaxed), caps)
}

/// `generic_permission`: the bits of the owner, of the group or of the others, or a capability of
/// root.
fn allows(st: &Stat, wants: u32, uid: u32, gid: u32, caps: u64) -> bool {
    let has = |cap: usize| uid == 0 && caps >> cap & 1 == 1;
    let folder = st.mode & S_IFMT == S_IFDIR;
    // Executing a file requires at least one x bit, even for root.
    if has(CAP_DAC_OVERRIDE)
        && (wants & X == 0 || st.mode & S_IFMT != S_IFREG || st.mode & 0o111 != 0)
    {
        return true;
    }
    if has(CAP_DAC_READ_SEARCH) && (wants == R || folder && wants & W == 0) {
        return true;
    }
    let class = if st.uid == uid {
        (st.mode >> 6) & 7
    } else if st.gid == gid || GROUPS.lock().expect("groups").contains(&st.gid) {
        (st.mode >> 3) & 7
    } else {
        st.mode & 7
    };
    class & wants == wants
}

fn parent(g: &str) -> &str {
    match g.trim_end_matches('/').rfind('/') {
        Some(0) | None => "/",
        Some(i) => &g[..i],
    }
}

/// The credentials and the counts of [`files::ops::folders_on_disk`].
type Since = (u64, [u64; 2]);

/// How long a folder that lets the user through is taken to do so where the programs of Windows
/// may put another one in its place, which no count tells.
const UNSEEN: Duration = Duration::from_millis(100);

thread_local! {
    /// The folders on disk this thread was let through, all the way from the root, with when that
    /// was where only [`UNSEEN`] ends it, and since when nothing changed.
    static PASSED: RefCell<(Since, HashMap<String, Option<Instant>>)> = RefCell::default();
}

/// A name is looked up in the folder `above`: it and those that lead to it, no higher than `from`,
/// where the way starts, must let the user through (x).
pub fn search(from: &str, above: &str) -> Result<(), i64> {
    if searches_all() {
        return Ok(());
    }
    files::permissions::settled(|| may_search(from, above))
}

fn may_search(from: &str, above: &str) -> Result<(), i64> {
    let passes = |s: &Stat| s.mode & S_IFMT != S_IFDIR || allow(s, X);
    let (seen, passed) = files::ops::folders_in_memory(above, from.len(), passes);
    if !passed {
        return Err(-EACCES);
    }
    if above.len() <= seen {
        return Ok(());
    }
    // Read before the folders: a change that comes in between makes the next one look again.
    let since = files::ops::folders_on_disk(above, seen)
        .map(|f| ((stamp(), f.counts), (!f.own).then(Instant::now)));
    let way = if from == "/" {
        above.to_string()
    } else {
        format!("{from}\0{above}")
    };
    if let Some((since, now)) = since {
        let known = PASSED.with_borrow_mut(|(when, folders)| {
            if *when != since || folders.len() > 1000 {
                *when = since;
                folders.clear();
            }
            folders.get(&way).is_some_and(|at| match at.zip(now) {
                Some((at, now)) => now.duration_since(at) < UNSEEN,
                None => true,
            })
        });
        if known {
            return Ok(());
        }
    }
    if seen == 0
        && from == "/"
        && let Ok(s) = files::ops::stat_guest("/")
        && !allow(&s, X)
    {
        return Err(-EACCES);
    }
    let ends = above.match_indices('/').map(|(i, _)| i).skip(1);
    for end in ends.chain([above.len()]) {
        if end <= seen || end < from.len() || above == "/" {
            continue;
        }
        match files::ops::stat_guest(&above[..end]) {
            Ok(s) if !passes(&s) => return Err(-EACCES),
            Ok(_) => {}
            // What does not exist is reported by the file system itself. A folder that comes to be
            // there lets all through, or its mode or its new name is counted.
            Err(e) if e == -ENOENT || e == -ENOTDIR => break,
            Err(_) => return Ok(()),
        }
    }
    if let Some((since, now)) = since {
        PASSED.with_borrow_mut(|(when, folders)| {
            if *when == since {
                folders.insert(way, now);
            }
        });
    }
    Ok(())
}

/// Runs `f` with the access of root to files.
pub fn as_root<T>(f: impl FnOnce() -> T) -> T {
    let user = FSUID.swap(0, Relaxed);
    let held = crate::caps::lend(crate::caps::ALL);
    let r = f();
    crate::caps::lend(held);
    FSUID.store(user, Relaxed);
    // What root was let through says nothing of the user.
    renewed();
    r
}

/// Open/create/truncate: permission on the file (or, if it is about to be created, on the folder).
pub fn open(g: &str, flags: u64, exist: impl Fn() -> Option<Stat>) -> Result<(), i64> {
    if root() {
        return Ok(());
    }
    files::permissions::settled(|| may_open(g, flags, &exist))
}

/// A new size for the file `g`: the permission to write it.
pub fn truncate(g: &str) -> Result<(), i64> {
    if root() {
        return Ok(());
    }
    files::permissions::settled(|| match files::ops::stat_guest(g) {
        Ok(s) if s.mode & S_IFMT == S_IFREG && !allow(&s, W) => Err(-EACCES),
        _ => Ok(()),
    })
}

fn may_open(g: &str, flags: u64, exist: &impl Fn() -> Option<Stat>) -> Result<(), i64> {
    const O_ACCMODE: u64 = 3;
    const O_TRUNC: u64 = 0o1000;
    const O_CREAT: u64 = 0o100;
    match exist() {
        Some(s) => {
            let mut wants = match flags & O_ACCMODE {
                0 => R,
                1 => W,
                _ => R | W,
            };
            if flags & O_TRUNC != 0 {
                wants |= W;
            }
            if allow(&s, wants) {
                Ok(())
            } else {
                Err(-EACCES)
            }
        }
        None if flags & O_CREAT != 0 => may_write_folder(g),
        // Nothing to open: the open itself answers ENOENT.
        None => Ok(()),
    }
}

/// Creating or removing a name: the name's folder needs w and x.
pub fn folder(g: &str) -> Result<(), i64> {
    if root() {
        return Ok(());
    }
    files::permissions::settled(|| may_write_folder(g))
}

fn may_write_folder(g: &str) -> Result<(), i64> {
    match files::ops::stat_guest(parent(g)) {
        Ok(s) if !allow(&s, W | X) => Err(-EACCES),
        _ => Ok(()),
    }
}

/// Creating a new name (mkdir, link): one that already exists is reported before any permission,
/// as Linux does (`mkdir -p` counts on it). That includes root: Windows answers "access denied"
/// for the folder a volume is mounted on.
pub fn create(g: &str) -> Result<(), i64> {
    if files::ops::stat_guest(g).is_ok() {
        return Err(-EEXIST);
    }
    folder(g)
}

/// Removing or renaming: besides w+x on the folder, the sticky bit (`/tmp`) restricts it to the owner.
pub fn delete(g: &str) -> Result<(), i64> {
    let any = can(CAP_FOWNER);
    if any && root() {
        return Ok(());
    }
    folder(g)?;
    if any {
        return Ok(());
    }
    if let (Ok(p), Ok(a)) = (files::ops::stat_guest(parent(g)), files::ops::stat_guest(g))
        && p.mode & 0o1000 != 0
        && a.uid != fsuid()
        && p.uid != fsuid()
    {
        return Err(-EPERM);
    }
    Ok(())
}

const S_ISVTX: u32 = 0o1000;
const S_IFIFO: u32 = 0o010000;

/// The rules of `fs.protected_symlinks`, `protected_hardlinks`, `protected_fifos` and
/// `protected_regular`, with the values /proc/sys/fs shows (1, 1, 1, 2). Linux's fs/namei.c.
///
/// may_follow_link: the last link of a path, in a sticky folder all may write in, is followed by
/// its owner only, unless it is the folder's owner's. Root too.
pub fn follow(g: &str) -> Result<(), i64> {
    let Ok(link) = files::ops::stat_guest(g) else {
        return Ok(());
    };
    if link.uid == fsuid() {
        return Ok(());
    }
    match files::ops::stat_guest(parent(g)) {
        Ok(p) if p.mode & (S_ISVTX | 0o002) == S_ISVTX | 0o002 && p.uid != link.uid => Err(-EACCES),
        _ => Ok(()),
    }
}

/// may_create_in_sticky: O_CREAT does not open a FIFO or regular file that someone else left
/// in a sticky folder (of the group too, for a regular file). Root too.
pub fn sticky_open(g: &str) -> Result<(), i64> {
    let Ok(p) = files::ops::stat_guest(parent(g)) else {
        return Ok(());
    };
    if p.mode & S_ISVTX == 0 {
        return Ok(());
    }
    let Ok(s) = files::ops::stat_guest(g) else {
        return Ok(());
    };
    let kind = s.mode & S_IFMT;
    let writers = match kind {
        S_IFREG => 0o022,
        S_IFIFO => 0o002,
        _ => return Ok(()),
    };
    if p.mode & writers != 0 && s.uid != p.uid && s.uid != fsuid() {
        return Err(-EACCES);
    }
    Ok(())
}

/// may_linkat: without CAP_FOWNER, a file of someone else takes a new name only if it is a
/// regular one the user reads and writes, and runs as nobody else.
pub fn hard_link(s: &Stat) -> Result<(), i64> {
    let gives = s.mode & 0o4000 != 0 || s.mode & 0o2010 == 0o2010;
    if s.uid == fsuid()
        || (s.mode & S_IFMT == S_IFREG && !gives && allow(s, R | W))
        || crate::caps::has(CAP_FOWNER)
    {
        return Ok(());
    }
    Err(-EPERM)
}

/// Whether the change is root's to make, whoever owns the file: to give it to another
/// (CAP_CHOWN), or of its mode and times (CAP_FOWNER).
fn changes_all(new_owner: Option<(u32, u32)>) -> bool {
    can(match new_owner {
        Some(_) => CAP_CHOWN,
        None => CAP_FOWNER,
    })
}

/// chmod/chown/utime: chmod and utime require being the owner; changing the owner requires root; changing the group
/// requires being the owner and belonging to the new group.
pub fn change(g: &str, new_owner: Option<(u32, u32)>) -> Result<(), i64> {
    if changes_all(new_owner) {
        return Ok(());
    }
    files::permissions::settled(|| may_change(g, new_owner))
}

fn may_change(g: &str, new_owner: Option<(u32, u32)>) -> Result<(), i64> {
    let Ok(s) = files::ops::stat_guest(g) else {
        return Ok(());
    };
    change_held(&s, new_owner)
}

/// The same rule for a file already at hand: only its owner changes it, and gives it only to a
/// group of theirs.
pub fn change_held(s: &Stat, new_owner: Option<(u32, u32)>) -> Result<(), i64> {
    if changes_all(new_owner) {
        return Ok(());
    }
    if s.uid != fsuid() {
        return Err(-EPERM);
    }
    if let Some((u, grp)) = new_owner {
        if u != u32::MAX && u != s.uid {
            return Err(-EPERM);
        }
        if grp != u32::MAX && grp != s.gid && grp != FSGID.load(Relaxed) && !groups().contains(&grp)
        {
            return Err(-EPERM);
        }
    }
    Ok(())
}

/// access/faccessat: the real uid and gid apply, with the capabilities of a program that root runs
/// or, for another user, with none.
pub fn access(st: &Stat, wants: u32) -> bool {
    let [uid, euid, _, gid, egid, _] = ids();
    if (uid, gid) == (euid, egid) {
        return allow(st, wants);
    }
    allows(st, wants, uid, gid, crate::caps::permitted())
}

/// setuid/setgid and their variants; `gid` selects the family. -1 keeps the value.
pub fn define(nr: u64, a: [u64; 3]) -> i64 {
    const SETUID: u64 = 105;
    const SETGID: u64 = 106;
    const SETREUID: u64 = 113;
    const SETREGID: u64 = 114;
    const SETRESUID: u64 = 117;
    const SETRESGID: u64 = 119;
    let gid = matches!(nr, SETGID | SETREGID | SETRESGID);
    let (r, e, s) = if gid {
        (&GID, &EGID, &SGID)
    } else {
        (&UID, &EUID, &SUID)
    };
    let v = |i: usize| (a[i] as u32 != u32::MAX).then_some(a[i] as u32);
    let (ur, ue, us) = (r.load(Relaxed), e.load(Relaxed), s.load(Relaxed));
    let before = [UID.load(Relaxed), EUID.load(Relaxed), SUID.load(Relaxed)];
    let accessed = [&EUID, &EGID, &FSUID, &FSGID].map(|i| i.load(Relaxed));
    // CAP_SETGID or CAP_SETUID, which root has and `keepcaps` can keep after leaving root.
    let privileged = crate::caps::has(if gid { 6 } else { 7 });
    let holds = |x: u32| privileged || x == ur || x == ue || x == us;
    match nr {
        SETUID | SETGID => {
            let Some(x) = v(0) else { return -EINVAL };
            if privileged {
                r.store(x, Relaxed);
                e.store(x, Relaxed);
                s.store(x, Relaxed);
            } else if x == ur || x == us {
                e.store(x, Relaxed);
            } else {
                return -EPERM;
            }
        }
        SETREUID | SETREGID => {
            let (nr_, ne) = (v(0), v(1));
            if nr_.is_some_and(|x| !(privileged || x == ur || x == ue))
                || ne.is_some_and(|x| !holds(x))
            {
                return -EPERM;
            }
            if let Some(x) = nr_ {
                r.store(x, Relaxed);
            }
            if let Some(x) = ne {
                e.store(x, Relaxed);
            }
            if nr_.is_some() || ne.is_some_and(|x| x != ur) {
                s.store(e.load(Relaxed), Relaxed);
            }
        }
        SETRESUID | SETRESGID => {
            let new = [v(0), v(1), v(2)];
            if new.iter().flatten().any(|&x| !holds(x)) {
                return -EPERM;
            }
            for (target, n) in [r, e, s].into_iter().zip(new) {
                if let Some(x) = n {
                    target.store(x, Relaxed);
                }
            }
        }
        _ => return -EINVAL,
    }
    // The ids of file access follow the effective ones.
    let (fs, effective) = if gid {
        (&FSGID, &EGID)
    } else {
        (&FSUID, &EUID)
    };
    fs.store(effective.load(Relaxed), Relaxed);
    if !gid {
        let after = [UID.load(Relaxed), EUID.load(Relaxed), SUID.load(Relaxed)];
        crate::caps::uids_changed(before, after);
    }
    renewed();
    if accessed != [&EUID, &EGID, &FSUID, &FSGID].map(|i| i.load(Relaxed)) {
        crate::ptrace::new_ids();
        crate::sys::proc::forget_parent();
    }
    // /proc of the others shows the new ids.
    crate::procfs::publish();
    if UID.load(Relaxed) != before[0] {
        crate::tree::user_changed();
    }
    0
}

/// getresuid/getresgid.
pub fn read_res(gid: bool, ptrs: [u64; 3]) -> i64 {
    let i = ids();
    let base = if gid { 3 } else { 0 };
    for (k, p) in ptrs.into_iter().enumerate() {
        if p == 0 {
            return -EFAULT;
        }
        // SAFETY: guest uid_t/gid_t.
        unsafe { crate::mem::write(p, 4, u64::from(i[base + k])) };
    }
    0
}

pub fn getgroups(size: u64, list: u64) -> i64 {
    let g = groups();
    if size == 0 {
        return g.len() as i64;
    }
    if (size as usize) < g.len() {
        return -EINVAL;
    }
    for (i, x) in g.iter().enumerate() {
        // SAFETY: guest gid_t vector, with `size` slots.
        unsafe { crate::mem::write(list + 4 * i as u64, 4, u64::from(*x)) };
    }
    g.len() as i64
}

pub fn setgroups(n: u64, list: u64) -> i64 {
    if !crate::caps::has(6) {
        return -EPERM;
    }
    if n > 65536 {
        return -EINVAL;
    }
    let mut v = Vec::new();
    for i in 0..n {
        // SAFETY: guest gid_t vector.
        v.push(unsafe { crate::mem::read(list + 4 * i, 4) } as u32);
    }
    *GROUPS.lock().expect("groups") = v;
    renewed();
    0
}
