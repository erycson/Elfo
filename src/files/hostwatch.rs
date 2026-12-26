//! inotify for what Windows changes in a bind mount: an editor on the host saving a file is what
//! hot reload waits for. Each volume with a watch is read with `ReadDirectoryChangesExW`, from
//! its root and with its subtree, so that no handle inside it stands in the way of a rename.
//!
//! Every process that holds an instance runs a thread for this, but an instance is told by only
//! one of them (see [`inotify::targets`]). What the guests themselves do is reported where they
//! do it; its echo in the notifications of Windows is told apart there.

use super::inotify::{self, HostEvent};
use std::collections::{HashMap, HashSet};
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{ERROR_OPERATION_ABORTED, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_REMOVED, FILE_ACTION_RENAMED_NEW_NAME,
    FILE_ACTION_RENAMED_OLD_NAME, FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_ATTRIBUTES,
    FILE_NOTIFY_CHANGE_CREATION, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
    FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_EXTENDED_INFORMATION,
    ReadDirectoryChangesExW, ReadDirectoryNotifyExtendedInformation,
};
use windows_sys::Win32::System::IO::{
    CancelIoEx, CreateIoCompletionPort, GetQueuedCompletionStatus, OVERLAPPED,
};

/// Room for the notices of one read; more than fit are told as an overflow.
const BUFFER: usize = 64 << 10;
/// Notices are gathered for this long: the two halves of a move come together, and a guest has
/// recorded what it did.
const GATHER: Duration = Duration::from_millis(20);
/// ... and until none came for this long.
const SETTLE: Duration = Duration::from_millis(5);
/// A file with no change for this long is closed by whoever wrote it, as far as anyone can tell.
const QUIET: Duration = Duration::from_millis(100);
/// How often what has no directory to read (a volume that is one file) is looked at.
const POLL: Duration = Duration::from_millis(100);

struct Root {
    /// The name of the volume's folder in the watches.
    name: String,
    folder: OwnedHandle,
    overlapped: Box<OVERLAPPED>,
    buffer: Box<[u64]>,
    /// Windows has the two above, until the read ends in the port.
    reading: bool,
}

// SAFETY: the structures belong to the read in progress and are only touched under the lock.
unsafe impl Send for Root {}

struct Notice {
    action: u32,
    name: String,
    id: i64,
    dir: bool,
    /// The metadata changed after the contents last did.
    attributes: bool,
}

#[derive(Default)]
struct State {
    /// The process the rest belongs to: none of it crosses a fork.
    pid: u32,
    port: usize,
    roots: Vec<Root>,
    /// Those nobody watches any more, whose read was called off but has not ended yet.
    leaving: Vec<Root>,
    /// Volumes of one file, with what it looked like: `(size, last write)`.
    files: HashMap<String, Option<(u64, u64)>>,
    pending: Vec<Notice>,
    since: Option<Instant>,
    /// When the last of them came.
    last: Option<Instant>,
    /// Files being written, and when the last change came.
    writing: HashMap<String, Instant>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// Reads the volumes with a watch, and no others, and starts the thread, once per process.
pub fn sync() {
    let mut guard = STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // Asked with the lock held: a volume another thread begins to watch is not let go of.
    let targets = inotify::targets();
    let me = std::process::id();
    if guard.as_ref().is_none_or(|s| s.pid != me) {
        // What a parent had open stays the parent's.
        std::mem::forget(guard.take());
        // SAFETY: a new completion port.
        let port =
            unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, std::ptr::null_mut(), 0, 1) };
        *guard = Some(State {
            pid: me,
            port: port as usize,
            ..State::default()
        });
        let spawned = std::thread::Builder::new().stack_size(1 << 18).spawn(watch);
        drop(spawned);
    }
    let Some(state) = guard.as_mut() else { return };
    let watched = |name: &str| {
        targets.iter().any(|t| {
            t.strip_prefix(name)
                .is_some_and(|r| r.is_empty() || r.starts_with('/'))
        })
    };
    // Windows goes on telling, for each change to the volume, whoever has asked once.
    let gone = state.roots.extract_if(.., |r| !watched(&r.name));
    for root in gone.filter(|r| r.reading) {
        // SAFETY: the read of this handle, which `leaving` keeps until it ends.
        unsafe { CancelIoEx(root.folder.as_raw_handle() as HANDLE, &*root.overlapped) };
        state.leaving.push(root);
    }
    state.files.retain(|name, _| watched(name));
    let Some(volumes) = super::VOLUMES.get() else {
        return;
    };
    for v in volumes {
        let name = super::disk_name(&v.host);
        if !watched(&name)
            || state.roots.iter().any(|r| r.name == name)
            || state.files.contains_key(&name)
        {
            continue;
        }
        if crate::hostfs::is_dir(&v.host) {
            if let Some(mut root) = open(&v.host, name, state.port) {
                arm(&mut root);
                state.roots.push(root);
            }
        } else {
            let seen = look(&name);
            state.files.insert(name, seen);
        }
    }
}

fn open(host: &Path, name: String, port: usize) -> Option<Root> {
    let folder = crate::hostfs::Open::new()
        .access_mode(FILE_LIST_DIRECTORY)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED)
        .open(host)
        .ok()?;
    let folder = OwnedHandle::from(folder);
    let key = 0;
    // SAFETY: a handle opened for overlapped reads and the port of this process.
    let joined =
        unsafe { CreateIoCompletionPort(folder.as_raw_handle() as HANDLE, port as HANDLE, key, 0) };
    (!joined.is_null()).then(|| Root {
        name,
        folder,
        // SAFETY: plain data.
        overlapped: Box::new(unsafe { std::mem::zeroed() }),
        buffer: vec![0u64; BUFFER / 8].into_boxed_slice(),
        reading: false,
    })
}

fn arm(root: &mut Root) {
    let filter = FILE_NOTIFY_CHANGE_FILE_NAME
        | FILE_NOTIFY_CHANGE_DIR_NAME
        | FILE_NOTIFY_CHANGE_SIZE
        | FILE_NOTIFY_CHANGE_LAST_WRITE
        | FILE_NOTIFY_CHANGE_ATTRIBUTES
        | FILE_NOTIFY_CHANGE_CREATION;
    // SAFETY: the buffer and the structure live as long as the root, which is not dropped while
    // it is `reading`.
    let asked = unsafe {
        ReadDirectoryChangesExW(
            root.folder.as_raw_handle() as HANDLE,
            root.buffer.as_mut_ptr().cast(),
            BUFFER as u32,
            1,
            filter,
            std::ptr::null_mut(),
            &mut *root.overlapped,
            None,
            ReadDirectoryNotifyExtendedInformation,
        )
    };
    root.reading = asked != 0;
}

/// The notices in the `len` bytes a read left in the buffer of `root`.
fn parse(root: &Root, len: usize, to: &mut Vec<Notice>) {
    let hidden = |name: &str| name.starts_with(crate::renames::HIDDEN);
    let base = root.buffer.as_ptr().cast::<u8>();
    let mut at = 0;
    // Of the two halves of a move, which come one after the other: where the first one is, and
    // whether it came from a name of the loader's own.
    let (mut left, mut from_hidden) = (None, false);
    // The structure itself is longer than a record with a short name.
    let head = std::mem::offset_of!(FILE_NOTIFY_EXTENDED_INFORMATION, FileName);
    while at + head < len {
        // SAFETY: each record and its name are inside `len`; only 4 bytes of alignment are sure.
        let (info, name) = unsafe {
            let p = base.add(at).cast::<FILE_NOTIFY_EXTENDED_INFORMATION>();
            let mut info: FILE_NOTIFY_EXTENDED_INFORMATION = std::mem::zeroed();
            let whole = size_of_val(&info).min(len - at);
            std::ptr::copy_nonoverlapping(base.add(at), (&raw mut info).cast(), whole);
            let chars = (&raw const (*p).FileName).cast::<u16>();
            let name: Vec<u16> = (0..info.FileNameLength as usize / 2)
                .map(|i| chars.add(i).read_unaligned())
                .collect();
            (info, String::from_utf16_lossy(&name).replace('\\', "/"))
        };
        // The steps of what a guest did, who tells of it: neither side of such a move counts.
        let aside = match info.Action {
            FILE_ACTION_RENAMED_OLD_NAME => {
                left = Some(to.len());
                hidden(&name)
            }
            FILE_ACTION_RENAMED_NEW_NAME => {
                let old = left.take();
                if hidden(&name)
                    && let Some(old) = old.filter(|old| *old < to.len())
                {
                    to.truncate(old);
                }
                hidden(&name) || from_hidden
            }
            _ => hidden(&name),
        };
        from_hidden = info.Action == FILE_ACTION_RENAMED_OLD_NAME && aside;
        if aside {
            if info.NextEntryOffset == 0 {
                break;
            }
            at += info.NextEntryOffset as usize;
            continue;
        }
        to.push(Notice {
            action: info.Action,
            name: format!("{}/{name}", root.name),
            id: info.FileId,
            dir: info.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0,
            // A write sets both times together.
            attributes: info.LastChangeTime - info.LastModificationTime > 10_000,
        });
        if info.NextEntryOffset == 0 {
            break;
        }
        at += info.NextEntryOffset as usize;
    }
}

/// `(size, last write)` of the file a watch names.
fn look(name: &str) -> Option<(u64, u64)> {
    let m = std::fs::metadata(name.get(1..)?).ok()?;
    Some((m.file_size(), m.last_write_time()))
}

/// The gathered notices as changes: the two halves of a move together.
fn changes(notices: Vec<Notice>) -> Vec<HostEvent> {
    // What left one folder and arrived in another is the same file.
    let mut arrived: HashMap<i64, Vec<usize>> = HashMap::new();
    for (i, n) in notices.iter().enumerate() {
        if n.action == FILE_ACTION_ADDED && n.id != 0 {
            arrived.entry(n.id).or_default().push(i);
        }
    }
    // A name that is removed and taken again in one go was replaced, not deleted.
    let taken: HashMap<&str, usize> = notices
        .iter()
        .enumerate()
        .filter(|(_, n)| {
            !n.dir && matches!(n.action, FILE_ACTION_RENAMED_NEW_NAME | FILE_ACTION_ADDED)
        })
        .map(|(i, n)| (n.name.as_str(), i))
        .collect();
    let mut moved = HashSet::new();
    let mut out = Vec::new();
    let mut old: Option<String> = None;
    for (i, n) in notices.iter().enumerate() {
        match n.action {
            FILE_ACTION_ADDED if moved.contains(&i) => {}
            FILE_ACTION_ADDED => out.push(HostEvent::Added(n.name.clone(), n.dir)),
            // It arrives after it left: what came before is how the file was made.
            FILE_ACTION_REMOVED => match arrived
                .get(&n.id)
                .and_then(|all| all.iter().copied().find(|&to| to > i))
            {
                Some(to) => {
                    moved.insert(to);
                    let to = notices[to].name.clone();
                    out.push(HostEvent::Moved(n.name.clone(), to, n.dir));
                }
                None if taken.get(n.name.as_str()).is_some_and(|&t| t > i) => {
                    out.push(HostEvent::Replaced(n.name.clone()));
                }
                None => out.push(HostEvent::Removed(n.name.clone(), n.dir)),
            },
            // The time of a folder changes with its contents, which is not an event.
            FILE_ACTION_MODIFIED if !n.dir => {
                out.push(HostEvent::Modified(n.name.clone(), n.attributes));
            }
            FILE_ACTION_RENAMED_OLD_NAME => old = Some(n.name.clone()),
            FILE_ACTION_RENAMED_NEW_NAME => match old.take() {
                Some(from) => out.push(HostEvent::Moved(from, n.name.clone(), n.dir)),
                None => out.push(HostEvent::Added(n.name.clone(), n.dir)),
            },
            _ => {}
        }
    }
    out
}

fn watch() {
    let port = {
        let _p = crate::threads::port_host();
        let guard = STATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.as_ref().map_or(0, |s| s.port)
    } as HANDLE;
    let mut looked = Instant::now();
    let mut wait = SETTLE;
    loop {
        let (mut bytes, mut key) = (0u32, 0usize);
        let mut done: *mut OVERLAPPED = std::ptr::null_mut();
        // SAFETY: valid outputs; the wait holds no lock, so a fork goes on meanwhile.
        let ok = unsafe {
            GetQueuedCompletionStatus(
                port,
                &mut bytes,
                &mut key,
                &mut done,
                wait.as_millis() as u32,
            )
        };
        let error = std::io::Error::last_os_error().raw_os_error();
        let _p = crate::threads::port_host();
        // Another holder of an instance may have ended, and left it to this one.
        let look_again = looked.elapsed() >= POLL;
        if look_again {
            looked = Instant::now();
            sync();
        }
        let mut guard = STATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(state) = guard.as_mut() else { return };
        if !done.is_null() {
            state
                .leaving
                .retain(|r| !std::ptr::eq(&*r.overlapped, done));
            let mut pending = std::mem::take(&mut state.pending);
            if let Some(root) = state
                .roots
                .iter_mut()
                .find(|r| std::ptr::eq(&*r.overlapped, done))
            {
                root.reading = false;
                if ok != 0 && bytes == 0 {
                    inotify::host_overflow();
                } else if ok != 0 {
                    parse(root, bytes as usize, &mut pending);
                }
                // Also after the thread that issued the read ended.
                if ok != 0 || error == Some(ERROR_OPERATION_ABORTED as i32) {
                    arm(root);
                }
            }
            state.pending = pending;
            if !state.pending.is_empty() {
                state.since.get_or_insert_with(Instant::now);
                state.last = Some(Instant::now());
            }
        }
        // Once they stop coming, so that the steps of one operation are seen together.
        if state.since.is_some_and(|s| {
            s.elapsed() >= GATHER && state.last.is_some_and(|l| l.elapsed() >= SETTLE)
                || s.elapsed() >= QUIET
        }) {
            state.since = None;
            for event in changes(std::mem::take(&mut state.pending)) {
                if let Some(name) = inotify::from_host(&event, &state.writing) {
                    state.writing.insert(name, Instant::now());
                }
            }
        }
        if look_again {
            for (name, seen) in &mut state.files {
                let now = look(name);
                if now == *seen {
                    continue;
                }
                let event = match now {
                    Some(_) => HostEvent::Modified(name.clone(), false),
                    None => HostEvent::Removed(name.clone(), false),
                };
                *seen = now;
                if let Some(name) = inotify::from_host(&event, &state.writing) {
                    state.writing.insert(name, Instant::now());
                }
            }
        }
        state.writing.retain(|name, at| {
            let quiet = at.elapsed() >= QUIET;
            if quiet {
                inotify::host_closed(name);
            }
            !quiet
        });
        // A notice ends the wait: the rest is only for what is under way.
        wait = match state.since.is_some() || !state.writing.is_empty() {
            true => SETTLE,
            false => POLL,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_move_goes_from_what_left_to_what_came_after() {
        let notice = |action, name: &str| Notice {
            action,
            name: name.to_string(),
            id: 7,
            dir: false,
            attributes: false,
        };
        // Made, renamed and removed in one go: one move, not another one back.
        let all = changes(vec![
            notice(FILE_ACTION_ADDED, "d/f"),
            notice(FILE_ACTION_RENAMED_OLD_NAME, "d/f"),
            notice(FILE_ACTION_RENAMED_NEW_NAME, "d/g"),
            notice(FILE_ACTION_REMOVED, "d/g"),
        ]);
        assert!(matches!(
            &all[..],
            [HostEvent::Added(..), HostEvent::Moved(a, b, _), HostEvent::Removed(..)]
                if a == "d/f" && b == "d/g"
        ));
        // Between two folders Windows tells of a removal and a creation.
        let all = changes(vec![
            notice(FILE_ACTION_REMOVED, "d/f"),
            notice(FILE_ACTION_ADDED, "d/sub/f"),
            notice(FILE_ACTION_REMOVED, "d/sub/f"),
        ]);
        assert!(matches!(
            &all[..],
            [HostEvent::Moved(a, b, _), HostEvent::Removed(..)] if a == "d/f" && b == "d/sub/f"
        ));
    }
}
