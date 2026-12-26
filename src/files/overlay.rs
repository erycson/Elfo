//! Overlay naming layer: a new file on a cached volume is born only in RAM and reaches the
//! disk later (1 s of age, cache size, `fsync`, `mmap`, exit, or any path-based operation
//! that touches it). A temporary file the guest deletes before then never touches NTFS.
//!
//! What is worth knowing:
//! - Only a file created by `open(O_CREAT)` whose name does not exist on disk is born in the layer, on a
//!   volume with the cache active, with the parent being a real folder of the volume (no link in the path).
//! - Open, read, write, `stat`, `unlink` and `rename` (to a name that does not exist on disk) apply
//!   to the RAM node. Any other path-based operation goes through `resolve`, which first writes out
//!   whatever is the path itself or lies inside it (`before`).
//! - Writing to disk creates the file with the node's data, mode, owner and times. Open descriptors
//!   (`Fd::Ram`) become `Fd::File` at the same instant the process returns to the table
//!   (`input`), with each one's position and open mode; this way the disk is the only truth.
//! - With a cache every call that looks names up or uses a file keeps TABLE to the end
//!   (`cached`): the swap of the descriptors never comes in the middle of one.
//! - Lock order: TABLE, then REG, then the node's. Whoever does not hold TABLE (the cache
//!   thread) only touches the table with `try_lock`.

use super::*;
use std::collections::BTreeMap;
use std::sync::atomic::AtomicUsize;
use std::time::Instant;

/// Age after which the file goes to disk.
const AGE: Duration = Duration::from_secs(1);
/// New files in the layer at the same time.
const MAX_INPUTS: usize = 4096;
/// How often the layer is looked at for files old or big enough to go to disk.
const SCAN: Duration = Duration::from_millis(50);

struct Input {
    key: String,
    host: PathBuf,
    no: Node,
    created: Instant,
    /// Size (of the volume cache) after which the file goes to disk.
    limit: u64,
    /// Error of the last write attempt; only a path-based operation tries again.
    failed: Option<i64>,
}

#[derive(Default)]
struct Registry {
    /// By guest path. Searches must not walk the list: thousands of files can be in it.
    items: BTreeMap<String, Input>,
    /// Host path in lower case -> guest path; what is inside a folder comes right after it.
    hosts: BTreeMap<PathBuf, String>,
    /// When the list was last looked at for what expired.
    scanned: Option<Instant>,
}

impl Registry {
    fn add(&mut self, e: Input) {
        self.hosts.insert(low(&e.host), e.key.clone());
        self.items.insert(e.key.clone(), e);
        N.store(self.items.len(), Ordering::Relaxed);
    }

    fn take(&mut self, key: &str) -> Option<Input> {
        let e = self.items.remove(key)?;
        self.hosts.remove(&low(&e.host));
        N.store(self.items.len(), Ordering::Relaxed);
        Some(e)
    }

    /// The guest paths of the files whose host path is `target` or is inside it.
    fn under(&self, target: &Path) -> Vec<String> {
        self.hosts
            .range(target.to_path_buf()..)
            .take_while(|(host, _)| host.starts_with(target))
            .map(|(_, key)| key.clone())
            .collect()
    }
}

static REG: Mutex<Registry> = Mutex::new(Registry {
    items: BTreeMap::new(),
    hosts: BTreeMap::new(),
    scanned: None,
});
static N: AtomicUsize = AtomicUsize::new(0);
/// There are written files whose descriptors are still `Fd::Ram`.
static PENDING: AtomicBool = AtomicBool::new(false);
/// What is already on disk and still needs swapping in the descriptors: the node (pinned, so the address is not
/// reused), the host path and the size/mtime from when it was copied.
static ADOPTED: Mutex<Vec<(Node, PathBuf, u64, Time)>> = Mutex::new(Vec::new());

fn reg() -> std::sync::MutexGuard<'static, Registry> {
    REG.lock().expect("overlay layer poisoned")
}

fn low(p: &Path) -> PathBuf {
    PathBuf::from(p.to_string_lossy().to_lowercase())
}

/// The node of the new file that exists only in RAM so far, by guest path.
pub fn from(guest: &str) -> Option<Node> {
    if N.load(Ordering::Relaxed) == 0 {
        return None;
    }
    let key = norm(guest)?;
    reg().items.get(&key).map(|e| Arc::clone(&e.no))
}

/// `Stat` of a layer node: to the guest it is a disk file.
pub fn stat(no: &Node) -> Stat {
    let mut s = no.meta.stat(no.size());
    s.dev = 0;
    s
}

/// Is the node of a file not yet written?
pub fn eh(no: &Node) -> bool {
    N.load(Ordering::Relaxed) != 0 && reg().items.values().any(|e| Arc::ptr_eq(&e.no, no))
}

fn not_exist(p: &Path) -> bool {
    matches!(disk::stat(p), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

/// Can the `guest` file be born in the layer? Returns the host path and the size limit.
fn can_be_born(r: &Registry, guest: &str) -> Option<(PathBuf, u64)> {
    let (v, rest) = volume_of(guest)?;
    let c = v.cache.as_ref()?;
    if !cache::active() || v.only_read || r.items.len() >= MAX_INPUTS {
        return None;
    }
    if rest.split('/').any(|c| c == ".elfo") || etc::generated(guest).is_some() {
        return None;
    }
    let host = join(v.host.clone(), &rest).ok()?;
    if !not_exist(&host) {
        return None;
    }
    // The parent is a folder, reached without any link in the way.
    let parent = disk::stat(host.parent()?).ok()?;
    if !parent.is_dir() || crate::files::crosses_link(Path::new(""), guest, false) {
        return None;
    }
    Some((host, c.limit()))
}

/// `open` of `guest`: uses the layer node, or creates one (with `O_CREAT`) when it fits. `None`: the
/// path belongs to the disk.
pub(super) fn open(guest: &str, flags: u64, perm: u32) -> Option<Result<Fd, i64>> {
    let key = norm(guest)?;
    let acc = flags & O_ACCMODE;
    volume_of(&key)?.0.cache.as_ref()?;
    // Held until the new file is in the layer; an existing one is only looked up.
    let _turn = if flags & O_CREAT != 0 {
        Some(cache::hold()?)
    } else {
        None
    };
    let no = {
        let mut r = reg();
        if let Some(e) = r.items.get(&key) {
            if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
                return Some(Err(-EEXIST));
            }
            Arc::clone(&e.no)
        } else {
            if flags & O_CREAT == 0 || flags & O_DIRECTORY != 0 {
                return None;
            }
            let (host, limit) = can_be_born(&r, &key)?;
            let no = match RamNode::with_mode(S_IFREG | perm) {
                Ok(no) => no,
                Err(e) => return Some(Err(e)),
            };
            // It is on its way to the disk.
            no.define_cached(true);
            r.add(Input {
                key,
                host,
                no: Arc::clone(&no),
                created: Instant::now(),
                limit,
                failed: None,
            });
            no
        }
    };
    if flags & O_DIRECTORY != 0 {
        return Some(Err(-ENOTDIR));
    }
    if acc != 0
        && flags & O_TRUNC != 0
        && let Err(e) = no.set_len(0)
    {
        return Some(Err(e));
    }
    let pos = match Cursor::new() {
        Ok(pos) => pos,
        Err(e) => return Some(Err(e)),
    };
    Some(Ok(Fd::Ram {
        mark: locks::Mark::ram(no.meta.ino),
        node: no,
        pos,
        readable: acc != O_WRONLY,
        writable: acc != 0,
        append: flags & O_APPEND != 0,
        name: name_guest(guest),
    }))
}

/// `unlink` of a layer file: it vanishes without ever having gone to disk.
pub fn remove(guest: &str) -> bool {
    if N.load(Ordering::Relaxed) == 0 {
        return false;
    }
    let Some(key) = norm(guest) else {
        return false;
    };
    let mut r = reg();
    let Some(e) = r.take(&key) else {
        return false;
    };
    e.no.meta.change(|a| a.nlink = a.nlink.saturating_sub(1));
    true
}

/// `rename` of a layer file to a name that does not exist on disk. `None`: the operation
/// belongs to the disk (the path goes through `resolve`, which writes the file first).
pub fn rename(from: &str, to: &str, without_replace: bool) -> Option<Result<(), i64>> {
    if N.load(Ordering::Relaxed) == 0 {
        return None;
    }
    let (a, b) = (norm(from)?, norm(to)?);
    let mut r = reg();
    if !r.items.contains_key(&a) {
        return None;
    }
    if a == b {
        return Some(Ok(()));
    }
    let taken = r.items.get(&b).map(|e| e.host.clone());
    if taken.is_some() && without_replace {
        return Some(Err(-EEXIST));
    }
    let vol = |c: &str| volume_of(c).map(|(v, _)| v.guest.clone());
    if vol(&a) != vol(&b) {
        return None;
    }
    // A name already in the layer has a validated folder and path; a free one must be able to be born in it.
    let host = match taken {
        Some(host) => host,
        None => can_be_born(&r, &b)?.0,
    };
    if let Some(o) = r.take(&b) {
        o.no.meta.change(|x| x.nlink = x.nlink.saturating_sub(1));
    }
    let mut e = r.take(&a)?;
    (e.key, e.host) = (b, host);
    r.add(e);
    Some(Ok(()))
}

/// Creates the file on disk with the node's content, mode, owner and times.
fn write(e: &Input) -> io::Result<(u64, Time)> {
    let st = e.no.meta.stat(e.no.size());
    let creation = super::permissions::Creation::start();
    let f = match disk::create_new(&e.host) {
        Ok(f) => f,
        Err(x) if x.kind() == io::ErrorKind::AlreadyExists => {
            eprintln!(
                "[loader] warning: {} appeared on disk before the layer wrote it; the guest's version wins",
                e.host.display()
            );
            OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&e.host)?
        }
        Err(x) => return Err(x),
    };
    creation.named();
    // Recorded before the content, which takes long to copy.
    disk::write_attributes(&e.host, &f, st.mode, st.uid, st.gid)?;
    drop(creation);
    copy(&e.no, &f)?;
    f.set_times(
        std::fs::FileTimes::new()
            .set_accessed(st.atime.for_system())
            .set_modified(st.mtime.for_system()),
    )?;
    Ok((st.size, st.mtime))
}

fn copy(no: &Node, f: &File) -> io::Result<()> {
    let size = no.size();
    let mut buf = vec![0u8; (1 << 20).min(size.max(1) as usize)];
    let mut off = 0u64;
    while off < size {
        let n = no.read_at(off, &mut buf);
        if n == 0 {
            break;
        }
        f.seek_write(&buf[..n], off)?;
        off += n as u64;
    }
    f.set_len(size)
}

/// Writes the file of `key` and removes it from the layer.
fn materialize(r: &mut Registry, key: &str) -> Result<(), i64> {
    let Some(e) = r.items.get(key) else {
        return Ok(());
    };
    match write(e) {
        Ok((size, mtime)) => {
            let e = r.take(key).expect("still there");
            ADOPTED
                .lock()
                .expect("adopted")
                .push((e.no, e.host, size, mtime));
            PENDING.store(true, Ordering::SeqCst);
            Ok(())
        }
        Err(x) => {
            let e = io_errno(&x);
            r.items.get_mut(key).expect("still there").failed = Some(e);
            Err(e)
        }
    }
}

/// Writes to disk the file that is the `host` path itself. Called by `resolve`.
pub fn before(host: &Path) -> Result<(), i64> {
    if N.load(Ordering::Relaxed) == 0 {
        return Ok(());
    }
    let mut r = reg();
    match r.hosts.get(&low(host)).cloned() {
        Some(key) => materialize(&mut r, &key),
        None => Ok(()),
    }
}

/// Writes to disk whatever is inside the `host` folder (listing, `rmdir`, `rename` of the folder).
pub fn before_dir(host: &Path) -> Result<(), i64> {
    if N.load(Ordering::Relaxed) == 0 {
        return Ok(());
    }
    let mut r = reg();
    for key in r.under(&low(host)) {
        materialize(&mut r, &key)?;
    }
    Ok(())
}

/// Abrupt death (SIGKILL): what existed only in RAM is lost, like the Linux page cache.
pub fn abandon() {
    let mut r = reg();
    r.items.clear();
    r.hosts.clear();
    N.store(0, Ordering::Relaxed);
}

/// Writes everything and swaps the descriptors right away: the new handles must exist before fork
/// inherits them.
pub fn everything_now() {
    with(everything_in_table);
}

/// Writes everything (exit, fork).
pub fn everything() {
    let mut r = reg();
    let keys: Vec<String> = r.items.keys().cloned().collect();
    for key in keys {
        if materialize(&mut r, &key).is_err() {
            eprintln!(
                "[loader] warning: could not write {} to disk",
                r.items[&key].host.display()
            );
        }
    }
}

/// Writes the file of `no`, if it belongs to the layer.
fn write_in(no: &Node) -> Result<(), i64> {
    let mut r = reg();
    let found = r.items.values().find(|e| Arc::ptr_eq(&e.no, no));
    match found.map(|e| e.key.clone()) {
        Some(key) => materialize(&mut r, &key),
        None => Ok(()),
    }
}

/// The descriptor `fd` belongs to a layer file: write it now (`fsync`, `mmap`). The swap of the
/// descriptor happens on the next return to the table, which is this very one.
pub(super) fn ensure(fd: u64) -> Result<(), i64> {
    with(|t| {
        if let Some(Some(Fd::Ram { node, .. })) = t.fds.get(fd as usize) {
            let n = Arc::clone(node);
            write_in(&n)?;
            adopt(t);
        }
        Ok(())
    })
}

/// Writes everything the table `t` can send to another process and swaps the descriptors.
pub(super) fn everything_in_table(t: &mut Table) {
    everything();
    adopt(t);
}

/// First thing on each return to the table: writes what expired and swaps the descriptors.
pub(super) fn input(t: &mut Table) {
    if N.load(Ordering::Relaxed) != 0 {
        win();
    }
    if PENDING.load(Ordering::Relaxed) {
        adopt(t);
    }
}

fn win() {
    let mut r = reg();
    // Every syscall comes through here, and the list is long when many files were just created:
    // looking at them all each time made creating them quadratic.
    if r.scanned.is_some_and(|t| t.elapsed() < SCAN) {
        return;
    }
    r.scanned = Some(Instant::now());
    let expired: Vec<String> = r
        .items
        .values()
        .filter(|e| e.failed.is_none() && (e.created.elapsed() >= AGE || e.no.size() >= e.limit))
        .map(|e| e.key.clone())
        .collect();
    for key in expired {
        let _ = materialize(&mut r, &key);
    }
}

/// Swaps to `Fd::File` the descriptors of the files that have just gone to disk.
fn adopt(t: &mut Table) {
    if !PENDING.swap(false, Ordering::SeqCst) {
        return;
    }
    let list = std::mem::take(&mut *ADOPTED.lock().expect("adopted"));
    for (no, host, size, mtime) in list {
        // Someone wrote to the node after the copy (another thread, without the table): copy again.
        if (no.size() != size || no.meta.stat(0).mtime != mtime)
            && let Ok(f) = OpenOptions::new().write(true).open(&host)
        {
            let _ = copy(&no, &f);
        }
        // Duplicates share the position and, on disk, the same handle.
        let mut groups: Vec<(*const Cursor, Arc<Opened>)> = Vec::new();
        for slot in t.fds.iter_mut() {
            let Some(Fd::Ram {
                node,
                pos,
                mark,
                readable,
                writable,
                append,
                name,
            }) = slot
            else {
                continue;
            };
            if !Arc::ptr_eq(node, &no) {
                continue;
            }
            let key = Arc::as_ptr(pos);
            let f = match groups.iter().find(|(c, _)| *c == key) {
                Some((_, f)) => f.duplicate(),
                None => {
                    let open = open_host(&host, *readable, *writable, *append).and_then(|mut f| {
                        if !*append {
                            f.seek(SeekFrom::Start(*pos.lock().expect("no error")))?;
                        }
                        Ok(Opened::new(f))
                    });
                    open.and_then(|f| {
                        let c = f.duplicate()?;
                        groups.push((key, c));
                        Ok(f)
                    })
                }
            };
            let Ok(f) = f else { continue };
            *slot = Some(Fd::File {
                mark: mark.duplicate(Some(&f)),
                f,
                name: std::mem::take(name),
                append: *append,
                readable: *readable,
                writable: *writable,
            });
        }
    }
}

fn open_host(host: &Path, read: bool, write: bool, append: bool) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.read(read || !write);
    if write {
        if append {
            o.append(true);
        } else {
            o.write(true);
        }
    }
    o.open(host)
}

/// Called by the cache thread: writes what expired without waiting for the table.
pub fn tick() {
    if N.load(Ordering::Relaxed) == 0 && !PENDING.load(Ordering::Relaxed) {
        return;
    }
    if let Ok(mut g) = TABLE.try_lock()
        && let Some(t) = g.as_mut()
    {
        input(t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_inside_another_is_case_insensitive() {
        let a = low(Path::new(r"C:\Vol\Dir"));
        assert!(low(Path::new(r"c:\vol\dir\x")).starts_with(&a));
        assert!(!low(Path::new(r"c:\vol\dir2\x")).starts_with(&a));
    }
}
