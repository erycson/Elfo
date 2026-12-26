//! Running containers, as `docker ps`, `docker inspect` and `docker stop` see them.
//!
//! Each container has a small `key=value` file in `ELFO_HOME/run/<id>`, written by the outermost
//! process (the id is its pid). The health state lives next to the container (its own temp
//! folder, which the sandbox lets it write) and `ctl_dir` in the file says where.

use std::collections::BTreeMap;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_NOTIFY_CHANGE_FILE_NAME, FindCloseChangeNotification,
    FindFirstChangeNotificationW, FindNextChangeNotification, GetFileInformationByHandle,
};
use windows_sys::Win32::System::Threading::WaitForSingleObject;

pub const VAR_ID: &str = "ELFO_ID";
/// Where the container writes its health and reads `stop` (inside the sandbox it is the
/// container's own temp folder; `temp_dir()` there is the package one).
pub const VAR_CTL: &str = "ELFO_CTL";

pub fn ctl_dir() -> PathBuf {
    std::env::var_os(VAR_CTL).map_or_else(std::env::temp_dir, PathBuf::from)
}

/// Wakes as soon as a file is created, renamed or removed in a folder. Requests and their answers
/// are files, and looking for them on a timer alone made every `exec` take a quarter of a second.
pub struct DirWatch(HANDLE);

impl DirWatch {
    pub fn new(dir: &std::path::Path) -> Self {
        let path: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: NUL-terminated path; a folder that cannot be watched gives an invalid handle.
        Self(unsafe {
            FindFirstChangeNotificationW(path.as_ptr(), 0, FILE_NOTIFY_CHANGE_FILE_NAME)
        })
    }

    /// Returns at the next change, or after `most` with none.
    pub fn wait(&self, most: Duration) {
        if self.0 == INVALID_HANDLE_VALUE {
            return std::thread::sleep(most);
        }
        // SAFETY: the handle lives as long as `self`; re-arming comes before the caller looks, so
        // a change made meanwhile signals it again.
        unsafe {
            if WaitForSingleObject(self.0, most.as_millis() as u32) == WAIT_OBJECT_0 {
                FindNextChangeNotification(self.0);
            }
        }
    }
}

impl Drop for DirWatch {
    fn drop(&mut self) {
        if self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: opened in `new`, closed only here.
            unsafe { FindCloseChangeNotification(self.0) };
        }
    }
}

pub type Fields = BTreeMap<String, String>;

fn dir() -> PathBuf {
    crate::store::home().join("run")
}

fn file(id: u32) -> PathBuf {
    dir().join(id.to_string())
}

/// Where the registry has the run `id`, from any folder.
pub fn entry_path(id: u32) -> PathBuf {
    std::path::absolute(file(id)).unwrap_or_else(|_| file(id))
}

/// The id of this container, if the process runs one.
pub fn current_id() -> Option<u32> {
    std::env::var(VAR_ID).ok()?.parse().ok()
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Machine-wide lock around the read-modify-write of the registry files: two processes updating the
/// same container (the one that started it and the container itself) would lose each other's fields.
struct Lock(windows_sys::Win32::Foundation::HANDLE);

impl Lock {
    fn take() -> Lock {
        use windows_sys::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
        let name: Vec<u16> = "Local\\elfo-registry-lock\0".encode_utf16().collect();
        // SAFETY: valid NUL-terminated name; the handle is closed in Drop.
        let h = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if !h.is_null() {
            // SAFETY: handle just created.
            unsafe { WaitForSingleObject(h, 10_000) };
        }
        Lock(h)
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: owned handle, released and closed once.
            unsafe {
                windows_sys::Win32::System::Threading::ReleaseMutex(self.0);
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

/// Tells one version of a file from another without opening its contents: volume, number on it,
/// time of the last change and size. A replaced file has another number.
type Stamp = [u32; 6];

fn stamp(path: &Path) -> Option<Stamp> {
    // No access at all is enough to ask, and asking for none is what keeps it cheap.
    let f = std::fs::OpenOptions::new().access_mode(0).open(path).ok()?;
    // SAFETY: plain C data, filled in by the call, and the handle of the file just opened.
    let i = unsafe {
        let mut i: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        if GetFileInformationByHandle(f.as_raw_handle() as HANDLE, &mut i) == 0 {
            return None;
        }
        i
    };
    Some([
        i.dwVolumeSerialNumber,
        i.nFileIndexHigh,
        i.nFileIndexLow,
        i.ftLastWriteTime.dwHighDateTime,
        i.ftLastWriteTime.dwLowDateTime,
        i.nFileSizeLow,
    ])
}

/// What this process last wrote to each file. The first reading of a file after a change waits
/// for the antivirus, some 6 ms, and starting a container reads back a dozen of its own changes.
static WRITTEN: Mutex<BTreeMap<PathBuf, (Stamp, Fields)>> = Mutex::new(BTreeMap::new());
/// Files remembered at most (the API server sees containers come and go).
const REMEMBERED: usize = 32;

/// Replaces the file in one step: who reads it sees the old fields or the new ones, never half.
pub fn write_fields(path: &Path, f: &Fields) {
    let text: String = f.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    let Some(stamp) = replace(path, &text) else {
        return;
    };
    // Without the lock the old entry stays, and its stamp no longer matches.
    let Ok(mut written) = WRITTEN.try_lock() else {
        return;
    };
    if written.len() >= REMEMBERED {
        written.clear();
    }
    match stamp {
        Some(s) => written.insert(path.to_path_buf(), (s, f.clone())),
        None => written.remove(path),
    };
}

/// Replaces the text of the file in one step, and says what the new one is known by. None if it
/// could not.
pub fn replace(path: &Path, text: &str) -> Option<Option<Stamp>> {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    // A name of its own: two writers must not share the temporary file.
    let tmp = path.with_extension(format!(
        "{}-{}.tmp",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::write(&tmp, text).ok()?;
    // Taken while the file is still only ours.
    let stamp = stamp(&tmp);
    // Readers do not take the lock, and Windows refuses to replace a file while one of them (or
    // the antivirus) holds it: wait for it to let go, or the update would be lost.
    for _ in 0..200 {
        match std::fs::rename(&tmp, path) {
            Ok(()) => return Some(stamp),
            // The folder went away with the container.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(_) => {}
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let _ = std::fs::remove_file(&tmp);
    None
}

pub fn read_fields(path: &Path) -> Fields {
    // Never waited for: it is only a shortcut, and a fork may copy it locked.
    if let Ok(written) = WRITTEN.try_lock()
        && let Some((s, f)) = written.get(path)
        && stamp(path) == Some(*s)
    {
        return f.clone();
    }
    let mut text = std::fs::read_to_string(path);
    // Another program (the antivirus) may hold it for a moment. Not there is an answer.
    for _ in 0..100 {
        match &text {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {}
            _ => break,
        }
        std::thread::sleep(Duration::from_millis(5));
        text = std::fs::read_to_string(path);
    }
    text.unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Registers the container run by this (outermost) process and sets `ELFO_ID` for the ones below.
pub fn register(image: &str, restart: &str) {
    let id = std::process::id();
    // SAFETY: still a single thread, before any work of the loader.
    unsafe { std::env::set_var(VAR_ID, id.to_string()) };
    let _ = std::fs::create_dir_all(dir());
    // An entry with this id is of a run that was killed: what it left is taken before its place.
    if file(id).exists() {
        settle(id);
    }
    // The others that were killed too, so that the sweep does not take what is still to be kept.
    list();
    let recorded = std::fs::read_dir(dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect();
    crate::layer::sweep(&recorded);
    // Windows reuses process ids: a `stop` or health left by an earlier holder is not ours.
    for kind in ["ctl", "health", "up"] {
        let _ = std::fs::remove_file(ctl_dir().join(format!("elfo-{kind}-{id}")));
    }
    crate::layer::forget_stale(&ctl_dir(), id);
    crate::layer::forget_stale(&crate::layer::home_dir(), id);
    let mut f = Fields::new();
    f.insert("pid".into(), id.to_string());
    f.insert("image".into(), image.to_string());
    f.insert("started".into(), now().to_string());
    f.insert("restart".into(), restart.to_string());
    // For the commands of other versions (see `same_processes` and `same_memory`).
    f.insert("tree".into(), format!("{:016x}", crate::tree::shape()));
    f.insert(
        "heap".into(),
        format!("{:016x}", crate::ram::common::shape()),
    );
    // Which record this entry is about: the name alone may be given to another container later.
    if let Ok(n) = std::env::var("ELFO_NAME")
        && let Some(cid) = crate::containers::read(&n).get("id")
    {
        f.insert("cid".into(), cid.clone());
    }
    // Under the sandbox the folder is the guest's own and the sandbox publishes it; announcing
    // the host's one first would send an early `exec` or `stop` to a place nobody reads.
    if !matches!(
        crate::sandbox::image_mode(),
        crate::sandbox::Mode::AppContainer
    ) {
        f.insert(
            "ctl_dir".into(),
            std::env::temp_dir().to_string_lossy().into_owned(),
        );
        // Not in `%TEMP%`: a cleaner would take what a killed loader last saved.
        f.insert(
            crate::layer::DIR_FIELD.into(),
            crate::layer::home_dir().to_string_lossy().into_owned(),
        );
    }
    if let Ok(pipe) = std::env::var(crate::attach::VAR_HELD) {
        f.insert(crate::attach::FIELD.into(), pipe);
        if let Ok(size) = std::env::var(crate::tty::VAR_SIZE) {
            f.insert(crate::tty::SIZE_FIELD.into(), size);
        }
    }
    write_fields(&file(id), &f);
}

/// The container record a registry entry is about. A name is free again once its container is
/// removed, and a loader that was killed, or is still leaving, must not touch the record of the
/// container that has the name now.
pub fn record_of(f: &Fields) -> Option<&str> {
    let name = f.get("name")?;
    (crate::containers::exists(name) && same_container(f, &crate::containers::read(name)))
        .then_some(name)
}

/// Marks the entry of a run that `restart` ends.
pub const RESTARTING: &str = "restarting";

/// Before the `stop` of a `restart`: a `--rm` container is not removed, as Docker, which turns
/// AutoRemove off until the container is up again.
pub fn restarting(id: u32) {
    set(id, RESTARTING, "1");
    crate::layer::keep(id);
}

/// Whether the end of this run removes the container (`--rm`).
fn goes_away(f: &Fields, name: &str) -> bool {
    !f.contains_key(RESTARTING) && crate::layer::goes_away(name)
}

/// Whether the entry's container id is the record's (entries of older builds carry none).
pub fn same_container(entry: &Fields, record: &Fields) -> bool {
    entry
        .get("cid")
        .is_none_or(|cid| record.get("id") == Some(cid))
}

/// What the manifest says about stopping and naming, kept for `stop`, `ps` and `inspect`.
pub fn record(id: u32, m: &crate::compose::Manifest) {
    let lock = Lock::take();
    let mut f = read_fields(&file(id));
    if let Some(s) = m.stop_signal {
        f.insert("stop_signal".into(), s.to_string());
    }
    if let Some(g) = m.stop_grace {
        f.insert("stop_grace".into(), g.to_string());
    }
    let service = std::env::var("ELFO_SERVICE").unwrap_or_default();
    let mut started = false;
    if let Ok(n) = std::env::var("ELFO_NAME") {
        // A container renamed while it runs keeps its new name across restarts.
        if record_of(&f).is_none() {
            f.insert("name".into(), n);
        }
        if let Some(n) = record_of(&f) {
            crate::containers::set(n, "started", &f.get("started").cloned().unwrap_or_default());
        }
        started = true;
    } else if !m.container_name.is_empty() {
        f.insert("name".into(), m.container_name.clone());
    } else if !m.project.is_empty() && !service.is_empty() {
        f.insert("name".into(), format!("{}-{service}-1", m.project));
    }
    if !m.project.is_empty() {
        f.insert("project".into(), m.project.clone());
        f.insert("service".into(), service);
    }
    if !m.ports.is_empty() {
        let p: Vec<String> = m.ports.iter().map(crate::ports::Port::field).collect();
        f.insert("ports".into(), p.join(","));
    }
    if !m.hostname.is_empty() {
        f.insert("hostname".into(), m.hostname.clone());
    }
    for (k, v) in &m.labels {
        f.insert(format!("label.{k}"), v.clone());
    }
    write_fields(&file(id), &f);
    drop(lock);
    if started {
        crate::resources::publish_hosts();
    }
}

/// The `start` event of the container `id`, once, and only for a start that worked: whoever
/// learns of it first announces it.
pub fn started(id: u32) {
    // Written under the lock, so that whoever finds it announced writes its `die` after it.
    let _lock = Lock::take();
    let mut f = read_fields(&file(id));
    let Some(name) = record_of(&f).map(str::to_string) else {
        return;
    };
    if f.contains_key("died") || f.insert("announced".into(), "1".into()).is_some() {
        return;
    }
    write_fields(&file(id), &f);
    crate::resources::container_event(&name, "start");
}

/// The restart policy is about to start the container again: the events of the run that ended
/// (none if it never started), and where its output ends, for those attached to it.
pub fn run_ended(id: u32, code: i32) {
    let Some(name) = get(id, "name").filter(|n| crate::containers::exists(n)) else {
        return;
    };
    let runs: u32 = get(id, "run_end")
        .and_then(|v| v.split(' ').next()?.parse().ok())
        .unwrap_or(0);
    let end = crate::containers::log_end(&name);
    set(id, "run_end", &format!("{} {end} {code}", runs + 1));
    if let Some(d) = get(id, "ctl_dir") {
        let _ = std::fs::remove_file(PathBuf::from(d).join(format!("elfo-up-{id}")));
    }
    if crate::containers::start_error(&crate::containers::read(&name)).is_none() {
        started(id);
        died(&name, code);
        set(id, "died", "1");
        unset(id, "announced");
    }
}

fn died(name: &str, code: i32) {
    let code = code.to_string();
    crate::resources::container_event_with(name, "die", &[("exitCode", &code)]);
}

pub fn unset(id: u32, key: &str) {
    let _lock = Lock::take();
    let mut f = read_fields(&file(id));
    f.remove(key);
    write_fields(&file(id), &f);
}

/// Every field of a container: the registry and the health the container wrote.
pub fn all_fields(id: u32) -> Fields {
    merged(id)
}

/// `docker kill`: SIGKILL ends the container at once; any other signal is handed to its first
/// process like `stop` does, without the grace period and without marking it stopped. A paused
/// container goes on, to get it, unless it says which signal stops it and this is another one:
/// that waits for `unpause` (`killWithSignal` of the daemon).
pub fn signal_id(id: u32, signal: u32) {
    if signal == 9 {
        set(id, "stopped", "1");
        kill_by_force(id, &Doomed::take(id));
        return;
    }
    if let Some(d) = get(id, "ctl_dir") {
        post_signal(&d, id, signal);
    }
    let stops = get(id, "stop_signal").and_then(|s| s.parse::<u32>().ok());
    if stops.is_none_or(|s| s == signal)
        && unpause(id)
        && let Some(name) = record_of(&read_fields(&file(id)))
    {
        crate::resources::container_event(name, "unpause");
    }
}

pub fn paused(id: u32) -> bool {
    get(id, "paused").is_some()
}

pub fn set(id: u32, key: &str, value: &str) {
    let _lock = Lock::take();
    let mut f = read_fields(&file(id));
    f.insert(key.to_string(), value.to_string());
    write_fields(&file(id), &f);
}

/// A field of the registry joined with the health the container wrote.
pub fn field(id: u32, key: &str) -> Option<String> {
    merged(id).remove(key)
}

pub fn get(id: u32, key: &str) -> Option<String> {
    read_fields(&file(id)).remove(key)
}

/// What the parent's OOM killer says of this container.
pub fn oom_stats() -> crate::oom::Report {
    let Some(id) = current_id() else {
        return crate::oom::Report::default();
    };
    let text =
        std::fs::read_to_string(ctl_dir().join(format!("elfo-oom-{id}"))).unwrap_or_default();
    crate::oom::Report::parse(&text)
}

/// Records that the OOM killer took a process of this container (`State.OOMKilled`).
pub fn oom_killed() {
    let Some(f) = current_id().map(|id| read_fields(&file(id))) else {
        return;
    };
    let Some(name) = record_of(&f) else {
        return;
    };
    crate::containers::set(name, "oom", "1");
    crate::resources::container_event(name, "oom");
}

/// The owner of the file takes it away when the container ends, and leaves the exit code in
/// the container's record (a `--rm` container goes away altogether).
pub fn finish(code: i32) {
    if let Some(id) = current_id()
        && id == std::process::id()
    {
        let f = read_fields(&file(id));
        crate::sandbox::output_taken();
        crate::layer::collect(id);
        crate::oci_hooks::ended();
        if let Some(name) = record_of(&f) {
            let failed = crate::containers::start_error(&crate::containers::read(name)).is_some();
            if failed {
                crate::containers::failed_start(name, code);
            } else {
                crate::containers::set(name, "finished", &now().to_string());
                crate::containers::set(name, "exit", &code.to_string());
                // Unless it was stopped between two runs of a restart policy.
                if !f.contains_key("died") {
                    // It may have ended before anybody saw it up.
                    started(id);
                    died(name, code);
                }
            }
            let awaited = failed && std::env::var_os(crate::containers::VAR_AWAITED).is_some();
            if !awaited && goes_away(&f, name) {
                crate::containers::remove(name);
            }
        }
        // The mark of `--rm` among them.
        crate::layer::forget(id);
        let _ = std::fs::remove_file(file(id));
        crate::resources::publish_hosts();
    }
}

/// Whether the process is still running.
pub fn is_running(pid: u32) -> bool {
    alive(pid)
}

fn alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    // SAFETY: handle opened and closed here.
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if h.is_null() {
            return false;
        }
        let r = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
        CloseHandle(h);
        r
    }
}

/// A process to be ended if it does not leave. Taken while it is known to run: Windows gives the
/// number of one that left to any other, of whatever program, but not while a handle is open.
struct Doomed(windows_sys::Win32::Foundation::HANDLE);

impl Doomed {
    fn take(pid: u32) -> Doomed {
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE};
        // SAFETY: closed in `drop`; null if it is gone.
        Doomed(unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) })
    }

    fn terminate(&self) {
        use windows_sys::Win32::System::Threading::TerminateProcess;
        if !self.0.is_null() {
            // SAFETY: open handle; refused for one that ended.
            unsafe { TerminateProcess(self.0, 137) };
        }
    }
}

impl Drop for Doomed {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: opened in `take`, closed once.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
        }
    }
}

/// Gives the container `id` the lowest number no running container has (PID namespaces).
pub fn take_number(id: u32) -> u32 {
    let _lock = Lock::take();
    let used: Vec<u32> = list()
        .iter()
        .filter(|(other, _)| *other != id)
        .filter_map(|(_, f)| f.get("pidslot")?.parse().ok())
        .collect();
    let number = (1..).find(|n| !used.contains(n)).unwrap_or(1);
    let mut f = read_fields(&file(id));
    f.insert("pidslot".into(), number.to_string());
    write_fields(&file(id), &f);
    number
}

/// The running containers; files of dead ones are removed.
pub fn list() -> Vec<(u32, Fields)> {
    let mut v = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir()) else {
        return v;
    };
    for e in rd.flatten() {
        let Some(id) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        // One whose layer the process above it is still writing is not over yet.
        if alive(id) || crate::salvage::watched(id) {
            v.push((id, merged(id)));
        } else {
            settle(id);
        }
    }
    v.sort_by_key(|(id, _)| *id);
    v
}

/// The process that held run `id` saw it end: if it was killed, its record is ended here, and not
/// only when somebody looks.
pub fn ended_from_outside(id: u32) {
    if id != std::process::id() && file(id).is_file() && !alive(id) {
        settle(id);
    }
}

/// The entry of a run that ended without saying so goes, and what it left is dealt with.
fn settle(id: u32) {
    // What it saved last: it ends up in the record, as if it had left by itself.
    let taken = crate::layer::collect(id);
    reap(id);
    // Else both stay, and whoever looks next tries again.
    if taken {
        crate::layer::forget(id);
        let _ = std::fs::remove_file(file(id));
    }
}

/// The registry entry of `id`, as written.
pub fn read_entry(id: u32) -> Fields {
    read_fields(&file(id))
}

/// A container that died without saying so (killed): its record gets the exit code 137.
fn reap(id: u32) {
    // Several may find it at once: one of them says that it ended.
    let lock = Lock::take();
    let f = &read_fields(&file(id));
    if let Some(name) = record_of(f)
        && !crate::containers::read(name).contains_key("finished")
    {
        crate::containers::set(name, "finished", &now().to_string());
        crate::containers::set(name, "exit", &KILLED.to_string());
        // Not one killed between two runs, whose end was told, nor one that was never up.
        if f.contains_key("announced") && !f.contains_key("died") {
            died(name, KILLED);
        }
        drop(lock);
        if goes_away(f, name) {
            crate::containers::remove(name);
        }
    }
}

/// The registry fields plus the health state the container wrote.
fn merged(id: u32) -> Fields {
    let mut f = read_fields(&file(id));
    if let Some(d) = f.get("ctl_dir") {
        let h = read_fields(&PathBuf::from(d).join(format!("elfo-health-{id}")));
        f.extend(h);
    }
    f
}

pub fn since(started: u64) -> String {
    let s = now().saturating_sub(started);
    match s {
        0..60 => format!("{s} seconds"),
        60..3600 => format!("{} minutes", s / 60),
        3600..86400 => format!("{} hours", s / 3600),
        _ => format!("{} days", s / 86400),
    }
}

/// Id of a running container given its id or its name.
pub fn resolve(name: &str) -> Option<u32> {
    // Not any process that has the number: the caller may be about to end it.
    let known = |pid: &u32| alive(*pid) && file(*pid).is_file();
    if let Some(pid) = name.parse::<u32>().ok()
        && let Some(id) = of_first(pid).or(Some(pid).filter(known))
    {
        return Some(id);
    }
    list()
        .into_iter()
        .find(|(_, f)| f.get("name").is_some_and(|n| n == name))
        .map(|(id, _)| id)
}

/// With a restart policy and no sandbox: the process that is the container, where `child` is the
/// one that holds its output.
pub const HELD: &str = "held";

/// The process that a supervisor has going (restart policy).
pub const CHILD: &str = "child";

/// The process that runs the container's first process, where another one started it.
pub const ROOT: &str = "root";

/// What a container that was killed ends with (128 + `SIGKILL`).
pub const KILLED: i32 = 137;

/// Starts the process of a run of container `id` and records it as `key`. In one step for those
/// that stop the container: one that is stopped starts nothing more (`None`), and whoever stops it
/// later finds this process recorded.
pub fn start_run(
    id: Option<u32>,
    key: &str,
    command: &mut std::process::Command,
) -> Option<std::io::Result<std::process::Child>> {
    let Some(id) = id else {
        return Some(command.spawn());
    };
    let _lock = Lock::take();
    let mut f = read_fields(&file(id));
    if f.contains_key("stopped") {
        return None;
    }
    let child = command.spawn();
    if let Ok(c) = &child {
        if key == CHILD {
            // Those of the run before.
            f.remove(HELD);
            f.remove(ROOT);
        }
        f.insert(key.into(), c.id().to_string());
        write_fields(&file(id), &f);
    }
    Some(child)
}

/// The run a supervisor (restart policy) has going for container `id`.
fn supervised(id: u32) -> Option<u32> {
    get(id, HELD)
        .or_else(|| get(id, CHILD))
        .and_then(|c| c.parse().ok())
}

/// The Windows process of the container's pid 1: that of the loader itself with no sandbox. While
/// a run is still starting, the one that starts it.
fn first_process(id: u32) -> u32 {
    first_of(id, &read_fields(&file(id)))
}

/// The same, given the registry entry `f` of container `id`.
pub fn first_of(id: u32, f: &Fields) -> u32 {
    [ROOT, HELD, CHILD]
        .iter()
        .find_map(|key| f.get(*key)?.parse().ok())
        .unwrap_or(id)
}

/// `State.Pid` of container `id`: 0 with no process, as between two runs of a restart policy.
pub fn pid_of_first(id: u32) -> u32 {
    let pid = first_process(id);
    if alive(pid) { pid } else { 0 }
}

/// The processes that keep container `id` and are not in it: those between the one the registry
/// knows and the first process, both ends as they are now.
pub fn keepers(id: u32) -> Vec<u32> {
    let f = read_fields(&file(id));
    let first = first_of(id, &f);
    [CHILD, HELD]
        .iter()
        .filter_map(|key| f.get(*key)?.parse().ok())
        .chain([id])
        .filter(|&pid| pid != first)
        .collect()
}

/// The running container whose first process is the Windows process `pid`.
pub fn of_first(pid: u32) -> Option<u32> {
    (list().into_iter())
        .find(|(id, f)| first_of(*id, f) == pid)
        .map(|(id, _)| id)
}

/// Whether the version of Elfo that started container `id` keeps its processes as this one does
/// (see [`crate::tree::shape`]). `false` for one of 0.2.4 or before, which says nothing.
pub fn same_processes(id: u32) -> bool {
    get(id, "tree").is_some_and(|v| v == format!("{:016x}", crate::tree::shape()))
}

/// What is said of a container that this command line cannot meet.
pub const OTHER_VERSION: &str = "another version of Elfo started it, restart it with this one";

/// The tasks of container `id`; `None` when another version of Elfo keeps them its own way.
pub fn tasks(id: u32) -> Option<u64> {
    same_processes(id).then(|| crate::tree::tasks_of(first_process(id)))
}

/// Whether container `id` knows how to be asked to pause and for its processes: 0.2.4 and
/// before, which write no `tree`, do not.
pub fn answers(id: u32) -> bool {
    get(id, "tree").is_some()
}

/// The same of the memory that containers share: IPC namespaces and volumes in memory.
pub fn same_memory(id: u32) -> bool {
    get(id, "heap").is_some_and(|v| v == format!("{:016x}", crate::ram::common::shape()))
}

/// Says once which of the other containers are not in the namespace `what` that container `id`
/// shares with them, because another version of Elfo started them. `misses` finds those.
pub fn tell_left_out(id: u32, what: &str, misses: impl Fn(u32, &Fields) -> bool) {
    let own = get(id, "name");
    let names: std::collections::BTreeSet<String> = (list().into_iter())
        .filter(|(other, f)| *other != id && f.get("name") != own.as_ref() && misses(*other, f))
        .filter_map(|(_, mut f)| f.remove("name"))
        .collect();
    if !names.is_empty() {
        let names = names.into_iter().collect::<Vec<_>>().join(", ");
        eprintln!("[loader] {what} leaves out {names}: {OTHER_VERSION}");
    }
}

/// `docker unpause`; false for one that is not paused.
pub fn unpause(id: u32) -> bool {
    let Some(suspended) = get(id, "paused") else {
        return false;
    };
    // 0.2.4 and before wrote `1`, with every process of the run suspended.
    let suspended: Vec<u32> = if suspended == "1" {
        crate::procs::tree(id)
    } else {
        (suspended.split(',').filter_map(|p| p.parse().ok())).collect()
    };
    crate::procs::thaw_tree(id, &suspended);
    unset(id, "paused");
    true
}

/// Stops a container: signal, grace period, then a hard kill.
pub fn stop_id(id: u32) -> i32 {
    let loader = Doomed::take(id);
    // The supervisor must not bring it back.
    set(id, "stopped", "1");
    if let Some(d) = get(id, "ctl_dir") {
        let signal = get(id, "stop_signal").and_then(|s| s.parse().ok());
        post_signal(&d, id, signal.unwrap_or(15));
    }
    // As Docker: a paused container is thawed to get the signal.
    unpause(id);
    let grace = get(id, "stop_grace")
        .and_then(|g| g.parse::<u64>().ok())
        .unwrap_or(10);
    let limit = Instant::now() + Duration::from_secs(grace);
    // Under a supervisor, the run it supervises; else the container's first process, so the
    // loader that started it stays to record how it ended.
    let target = |id| supervised(id).unwrap_or_else(|| first_process(id));
    while alive(target(id)) && Instant::now() < limit {
        std::thread::sleep(Duration::from_millis(100));
    }
    if alive(target(id)) {
        kill_by_force(id, &loader);
    } else {
        await_end(id, &loader);
    }
    0
}

/// SIGKILL from outside. The container is asked to end all its processes itself, so that they
/// give back what they hold and what they wrote is kept, as on Linux. One that does not answer
/// (paused, hung) loses its first process, the loader that started it staying to clean up and
/// record the end; that loader only if it does not leave either.
fn kill_by_force(id: u32, loader: &Doomed) {
    let run = || supervised(id).unwrap_or(id);
    let known = first_process(id);
    let (first, whole) = (Doomed::take(known), Doomed::take(run()));
    // One suspended whole cannot act on it.
    if get(id, "paused").is_none_or(|suspended| suspended == "-")
        && let Some(d) = get(id, "ctl_dir")
    {
        post_signal(&d, id, 9);
        wait_end(id, run(), Duration::from_secs(3));
    }
    if alive(run()) {
        crate::layer::checkpoint(id);
        // One that was still starting had not said which process is the container.
        let now = first_process(id);
        if now != known {
            Doomed::take(now).terminate();
        }
        first.terminate();
        wait_end(id, run(), Duration::from_secs(5));
        whole.terminate();
    }
    await_end(id, loader);
}

/// Waits for process `pid` of container `id` to end, longer than `patience` only while the
/// container writes its layer: Docker has it on the disk already, and here it is lost if cut.
fn wait_end(id: u32, pid: u32, patience: Duration) {
    crate::layer::wait(supervised(id).unwrap_or(id), patience, || !alive(pid));
}

/// Waits for the loader of container `id` to leave, ending it if it stays.
fn await_end(id: u32, loader: &Doomed) {
    // With a supervisor, the supervisor leaves by itself when it sees `stopped`.
    wait_end(id, id, Duration::from_secs(5));
    loader.terminate();
    // With no loader left to record the end, the listing does.
    let _ = list();
}

/// Written by the container: health state, and read back by `ps` and `inspect`.
pub fn write_health(status: &str, streak: u32, last_exit: i32, log: &str) {
    let Some(id) = current_id() else {
        return;
    };
    let path = ctl_dir().join(format!("elfo-health-{id}"));
    if read_fields(&path).get("health").map(String::as_str) != Some(status)
        && let Some(n) = record_of(&read_fields(&file(id)))
    {
        crate::resources::container_event(n, &format!("health_status: {status}"));
    }
    let mut f = Fields::new();
    f.insert("health".into(), status.to_string());
    f.insert("failing_streak".into(), streak.to_string());
    f.insert("last_exit".into(), last_exit.to_string());
    // The last probes, as the JSON list of `State.Health.Log` (one line).
    f.insert("health_log".into(), log.to_string());
    write_fields(&path, &f);
}

/// Written by the container once its program is in place: from here on the other containers that
/// share a namespace with it find its first process.
pub fn mark_up() {
    if let Some(id) = current_id() {
        let _ = std::fs::write(ctl_dir().join(format!("elfo-up-{id}")), "1");
        // In a sandbox the records are out of reach: the process above sees the file.
        if !crate::sandbox::is_child() {
            started(id);
        }
    }
}

pub fn is_up(id: u32) -> bool {
    get(id, "ctl_dir").is_some_and(|d| PathBuf::from(d).join(format!("elfo-up-{id}")).is_file())
}

/// Adds a signal to the control file of the container: one per line, in the order sent. Whoever
/// writes has the file to itself, so none is lost or cut.
/// The file that says the container is to be paused, and the one where it answers with the
/// processes that hold their threads.
pub fn freezer_files(dir: &Path, id: u32) -> (PathBuf, PathBuf) {
    (
        dir.join(format!("elfo-freeze-{id}")),
        dir.join(format!("elfo-frozen-{id}")),
    )
}

/// The `unpause` of a version of Elfo that does not know of the request to freeze takes the pause
/// back and leaves the request, in `dir`: it is dropped here, for the threads to go on.
pub fn drop_forgotten_freeze(dir: &Path, id: u32) {
    let (ask, _) = freezer_files(dir, id);
    if ask.is_file() {
        let record = read_fields(&file(id));
        // A record that could not be read says nothing of the pause.
        if record.contains_key("pid") && !record.contains_key("paused") {
            let _ = std::fs::remove_file(ask);
        }
    }
}

/// Asks container `id` to pause its processes, or to let them go on, and waits for it: the
/// processes that hold their threads.
pub fn ask_freezer(id: u32, freeze: bool) -> Vec<u32> {
    let Some(dir) = get(id, "ctl_dir") else {
        return Vec::new();
    };
    let (ask, answer) = freezer_files(Path::new(&dir), id);
    if freeze {
        let _ = std::fs::write(&ask, "");
    } else {
        let _ = std::fs::remove_file(&ask);
    }
    let limit = Instant::now() + Duration::from_secs(5);
    while answer.is_file() != freeze && alive(id) && Instant::now() < limit {
        std::thread::sleep(Duration::from_millis(2));
    }
    std::fs::read_to_string(&answer)
        .unwrap_or_default()
        .split_whitespace()
        .filter_map(|p| p.parse().ok())
        .collect()
}

fn post_signal(dir: &str, id: u32, signal: u32) {
    let path = PathBuf::from(dir).join(format!("elfo-ctl-{id}"));
    let limit = Instant::now() + Duration::from_secs(2);
    loop {
        let open = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .share_mode(0)
            .open(&path);
        match open {
            Ok(mut f) => {
                let _ = f.write_all(format!("{signal}\n").as_bytes());
                return;
            }
            // Another sender, or the container taking the file.
            Err(_) if Instant::now() < limit => std::thread::sleep(Duration::from_millis(1)),
            Err(_) => return,
        }
    }
}

/// The signals left in the control file, oldest first; consumed here.
pub fn take_signals() -> Vec<u32> {
    let Some(id) = current_id() else {
        return Vec::new();
    };
    take_from(&ctl_dir().join(format!("elfo-ctl-{id}")))
}

fn take_from(path: &Path) -> Vec<u32> {
    // Renamed first: what is sent from here on goes to a new file. A sender that still has the
    // file open refuses the rename for an instant.
    let taken = path.with_extension("taking");
    for _ in 0..50 {
        match std::fs::rename(path, &taken) {
            Ok(()) => break,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(_) => std::thread::sleep(Duration::from_millis(1)),
        }
    }
    let Ok(text) = std::fs::read_to_string(&taken) else {
        return Vec::new();
    };
    let _ = std::fs::remove_file(&taken);
    text.lines().filter_map(|l| l.trim().parse().ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(v: &str) -> Fields {
        Fields::from([("k".to_string(), v.to_string())])
    }

    /// A file that another program has for itself is read once it lets go.
    #[test]
    fn fields_are_read_after_who_holds_the_file() {
        use std::os::windows::fs::OpenOptionsExt;
        let path = std::env::temp_dir().join(format!("elfo-held-fields-{}", std::process::id()));
        std::fs::write(&path, "k=v\n").unwrap();
        let alone = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let read = std::thread::scope(|s| {
            let read = s.spawn(|| read_fields(&path));
            std::thread::sleep(Duration::from_millis(50));
            drop(alone);
            read.join().unwrap()
        });
        let _ = std::fs::remove_file(&path);
        assert_eq!(read, fields("v"));
        assert_eq!(read_fields(&path), Fields::new());
    }

    #[test]
    fn signals_sent_before_they_are_taken_are_all_kept() {
        let dir = std::env::temp_dir().join(format!("elfo-signals-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let folder = dir.to_str().unwrap();
        let path = dir.join("elfo-ctl-7");
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| (0..20).for_each(|_| post_signal(folder, 7, 10)));
            }
        });
        post_signal(folder, 7, 9);
        let taken = take_from(&path);
        assert_eq!((taken.len(), taken.last()), (161, Some(&9)));
        assert!(take_from(&path).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_change_by_another_process_is_seen() {
        let dir = std::env::temp_dir().join(format!("elfo-fields-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state");
        write_fields(&path, &fields("one"));
        assert_eq!(read_fields(&path), fields("one"));
        // As another loader does it: a new file of the same size takes the name, at once.
        std::fs::write(dir.join("other"), "k=two\n").unwrap();
        std::fs::rename(dir.join("other"), &path).unwrap();
        assert_eq!(read_fields(&path), fields("two"));
        // Written in place, as older builds do.
        write_fields(&path, &fields("six"));
        std::fs::write(&path, "k=three\n").unwrap();
        assert_eq!(read_fields(&path), fields("three"));
        write_fields(&path, &fields("six"));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(read_fields(&path), Fields::new());
        // Nothing is left behind, and a folder that went away does not hold the writer.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
        write_fields(&path, &fields("six"));
    }
}
