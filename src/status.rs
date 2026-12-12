//! Running containers, as `docker ps`, `docker inspect` and `docker stop` see them.
//!
//! Each container has a small `key=value` file in `ELFO_HOME/run/<id>`, written by the outermost
//! process (the id is its pid). The health state lives next to the container (its own temp
//! folder, which the sandbox lets it write) and `ctl_dir` in the file says where.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const VAR_ID: &str = "ELFO_ID";
/// Where the container writes its health and reads `stop` (inside the sandbox it is the
/// container's own temp folder; `temp_dir()` there is the package one).
pub const VAR_CTL: &str = "ELFO_CTL";

fn ctl_dir() -> PathBuf {
    std::env::var_os(VAR_CTL).map_or_else(std::env::temp_dir, PathBuf::from)
}

pub type Fields = BTreeMap<String, String>;

fn dir() -> PathBuf {
    crate::store::home().join("run")
}

fn file(id: u32) -> PathBuf {
    dir().join(id.to_string())
}

/// The id of this container, if the process runs one.
pub fn current_id() -> Option<u32> {
    std::env::var(VAR_ID).ok()?.parse().ok()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn write_fields(path: &std::path::Path, f: &Fields) {
    let text: String = f.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

pub fn read_fields(path: &std::path::Path) -> Fields {
    std::fs::read_to_string(path)
        .unwrap_or_default()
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
    let mut f = Fields::new();
    f.insert("pid".into(), id.to_string());
    f.insert("image".into(), image.to_string());
    f.insert("started".into(), now().to_string());
    f.insert("restart".into(), restart.to_string());
    f.insert(
        "ctl_dir".into(),
        std::env::temp_dir().to_string_lossy().into_owned(),
    );
    write_fields(&file(id), &f);
}

/// What the manifest says about stopping and naming, kept for `stop`, `ps` and `inspect`.
pub fn record(id: u32, m: &crate::compose::Manifest) {
    let mut f = read_fields(&file(id));
    if let Some(s) = m.stop_signal {
        f.insert("stop_signal".into(), s.to_string());
    }
    if let Some(g) = m.stop_grace {
        f.insert("stop_grace".into(), g.to_string());
    }
    let service = std::env::var("ELFO_SERVICE").unwrap_or_default();
    if !m.container_name.is_empty() {
        f.insert("name".into(), m.container_name.clone());
    } else if !m.project.is_empty() && !service.is_empty() {
        f.insert("name".into(), format!("{}-{service}-1", m.project));
    }
    if !m.project.is_empty() {
        f.insert("project".into(), m.project.clone());
        f.insert("service".into(), service);
    }
    for (k, v) in &m.labels {
        f.insert(format!("label.{k}"), v.clone());
    }
    write_fields(&file(id), &f);
}

pub fn set(id: u32, key: &str, value: &str) {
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

/// The owner of the file takes it away when the container ends.
pub fn unregister() {
    if let Some(id) = current_id()
        && id == std::process::id()
    {
        let _ = std::fs::remove_file(file(id));
    }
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

fn terminate(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    // SAFETY: handle opened and closed here.
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !h.is_null() {
            TerminateProcess(h, 137);
            CloseHandle(h);
        }
    }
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
        if alive(id) {
            v.push((id, merged(id)));
        } else {
            let _ = std::fs::remove_file(e.path());
        }
    }
    v.sort_by_key(|(id, _)| *id);
    v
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

fn since(started: u64) -> String {
    let s = now().saturating_sub(started);
    match s {
        0..60 => format!("{s} seconds"),
        60..3600 => format!("{} minutes", s / 60),
        3600..86400 => format!("{} hours", s / 3600),
        _ => format!("{} days", s / 86400),
    }
}

pub fn ps() -> i32 {
    println!("{:<10} {:<28} {:<28} STATUS", "CONTAINER", "NAME", "IMAGE");
    for (id, f) in list() {
        let up = f
            .get("started")
            .and_then(|s| s.parse().ok())
            .map_or_else(String::new, since);
        let health = f
            .get("health")
            .map_or_else(String::new, |h| format!(" ({h})"));
        println!(
            "{id:<10} {:<28} {:<28} Up {up}{health}",
            f.get("name").map_or("", String::as_str),
            f.get("image").map_or("", String::as_str)
        );
    }
    0
}

pub fn inspect(id: &str) -> i32 {
    let Some(id) = resolve(id) else {
        eprintln!("[loader] no such container: {id}");
        return 1;
    };
    for (k, v) in merged(id) {
        println!("{k}={v}");
    }
    0
}

/// `docker stop`: SIGTERM, then SIGKILL after the grace period (10 s).
pub fn stop(name: &str) -> i32 {
    let Some(id) = resolve(name) else {
        eprintln!("[loader] no such container: {name}");
        return 1;
    };
    stop_id(id)
}

/// Id of a running container given its id or its name.
pub fn resolve(name: &str) -> Option<u32> {
    if let Some(id) = name.parse::<u32>().ok().filter(|&i| alive(i)) {
        return Some(id);
    }
    list()
        .into_iter()
        .find(|(_, f)| f.get("name").is_some_and(|n| n == name))
        .map(|(id, _)| id)
}

/// Stops a container: signal, grace period, then a hard kill.
pub fn stop_id(id: u32) -> i32 {
    // The supervisor must not bring it back.
    set(id, "stopped", "1");
    if let Some(d) = get(id, "ctl_dir") {
        let signal = get(id, "stop_signal").unwrap_or_else(|| "15".to_string());
        let _ = std::fs::write(PathBuf::from(d).join(format!("elfo-ctl-{id}")), signal);
    }
    let grace = get(id, "stop_grace")
        .and_then(|g| g.parse::<u64>().ok())
        .unwrap_or(10);
    let limit = Instant::now() + Duration::from_secs(grace);
    let target = |id| {
        get(id, "child")
            .and_then(|c| c.parse::<u32>().ok())
            .unwrap_or(id)
    };
    while alive(target(id)) && Instant::now() < limit {
        std::thread::sleep(Duration::from_millis(100));
    }
    if alive(target(id)) {
        terminate(target(id));
    }
    // With a supervisor, the supervisor leaves by itself when it sees `stopped`.
    while alive(id) && Instant::now() < limit + Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(100));
    }
    0
}

/// Written by the container: health state, and read back by `ps` and `inspect`.
pub fn write_health(status: &str, streak: u32, last_exit: i32) {
    let Some(id) = current_id() else {
        return;
    };
    let mut f = Fields::new();
    f.insert("health".into(), status.to_string());
    f.insert("failing_streak".into(), streak.to_string());
    f.insert("last_exit".into(), last_exit.to_string());
    write_fields(&ctl_dir().join(format!("elfo-health-{id}")), &f);
}

/// The signal the `stop` command left in the control file (a number); consumed here.
pub fn take_signal() -> Option<u32> {
    let id = current_id()?;
    let p = ctl_dir().join(format!("elfo-ctl-{id}"));
    let text = std::fs::read_to_string(&p).ok()?;
    std::fs::remove_file(p).ok()?;
    Some(text.trim().parse().unwrap_or(15))
}
