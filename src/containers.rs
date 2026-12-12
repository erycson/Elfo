//! Container records, kept in `ELFO_HOME/containers/<name>/` so that a container outlives its
//! process, as in Docker: `docker ps -a`, `start`, `logs` and `rm` work on stopped ones too.
//!
//! * `spec`  — how to run it: the Compose file, the service and project, and `rm`.
//! * `state` — `id`, `image`, `created`, `started`, `finished`, `exit` (key=value).
//! * `log`   — the output of a detached container (appended on every start).
//!
//! A running container is also in the registry (`status`), which knows its pid.

use crate::status::{self, Fields};
use std::fs::{self, OpenOptions};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn root() -> PathBuf {
    crate::store::home().join("containers")
}

pub fn dir(name: &str) -> PathBuf {
    root().join(name)
}

pub fn log_path(name: &str) -> PathBuf {
    dir(name).join("log")
}

pub fn exists(name: &str) -> bool {
    dir(name).join("spec").is_file()
}

pub fn names() -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(root())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("spec").is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    v.sort_by_key(|n| {
        (
            read(n).get("created").and_then(|c| c.parse::<u64>().ok()),
            n.clone(),
        )
    });
    v
}

pub fn read(name: &str) -> Fields {
    status::read_fields(&dir(name).join("state"))
}

pub fn spec(name: &str) -> Fields {
    status::read_fields(&dir(name).join("spec"))
}

fn write(path: PathBuf, f: &Fields) {
    let text: String = f.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    let _ = fs::write(path, text);
}

pub fn set(name: &str, key: &str, value: &str) {
    let mut f = read(name);
    f.insert(key.to_string(), value.to_string());
    write(dir(name).join("state"), &f);
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A 12-digit hexadecimal id (Docker's short id) from the name and the time.
fn new_id(name: &str) -> String {
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.bytes().chain(n.to_le_bytes()) {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{:012x}", h & 0xffff_ffff_ffff)
}

/// A random `adjective_noun` name, as Docker makes.
pub fn generate_name() -> String {
    const A: [&str; 12] = [
        "brave", "calm", "eager", "fancy", "gentle", "happy", "jolly", "keen", "lucid", "mellow",
        "noble", "quick",
    ];
    const N: [&str; 12] = [
        "elf", "oak", "fern", "moss", "lark", "wren", "ember", "brook", "pine", "dusk", "mist",
        "thorn",
    ];
    let mut seed = now() ^ u64::from(std::process::id()) << 20;
    loop {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        let name = format!(
            "{}_{}",
            A[(seed >> 33) as usize % 12],
            N[(seed >> 40) as usize % 12]
        );
        if !exists(&name) {
            return name;
        }
    }
}

/// Creates the record. `file` is the Compose file to run, `service` and `project` select the
/// service in it (empty for a file of one service).
pub fn create(
    name: &str,
    file: &str,
    service: &str,
    project: &str,
    image: &str,
    rm: bool,
) -> Result<(), String> {
    if name.is_empty() || name.contains(['/', '\\', ':']) {
        return Err(format!("invalid container name: {name}"));
    }
    if exists(name) {
        return Err(format!(
            "the container name \"{name}\" is already in use (remove it with `loader rm {name}`)"
        ));
    }
    fs::create_dir_all(dir(name)).map_err(|e| e.to_string())?;
    let mut s = Fields::new();
    s.insert("file".into(), file.to_string());
    s.insert("service".into(), service.to_string());
    s.insert("project".into(), project.to_string());
    s.insert("rm".into(), if rm { "1" } else { "0" }.into());
    write(dir(name).join("spec"), &s);
    let mut st = Fields::new();
    st.insert("id".into(), new_id(name));
    st.insert("image".into(), image.to_string());
    st.insert("created".into(), now().to_string());
    write(dir(name).join("state"), &st);
    crate::resources::container_event(name, "create");
    Ok(())
}

pub fn set_spec(name: &str, key: &str, value: &str) {
    let mut s = spec(name);
    s.insert(key.to_string(), value.to_string());
    write(dir(name).join("spec"), &s);
}

/// The anonymous volumes of the container (names), as noted when they were mounted.
pub fn anonymous_volumes(name: &str) -> Vec<String> {
    fs::read_to_string(dir(name).join("anon-volumes"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// Remembers that the container mounts the anonymous volume (only once its record exists).
pub fn note_anonymous(name: &str, volume: &str) {
    if exists(name) && !anonymous_volumes(name).iter().any(|v| v == volume) {
        use std::io::Write;
        if let Ok(mut f) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir(name).join("anon-volumes"))
        {
            let _ = writeln!(f, "{volume}");
        }
    }
}

/// Removes the container and its anonymous volumes (`rm -v`, `--rm`, `compose down`).
pub fn remove(name: &str) {
    for v in anonymous_volumes(name) {
        crate::resources::remove_volume_files(&v);
    }
    remove_keeping_volumes(name);
}

/// Removes the container; its anonymous volumes stay, as with Docker's plain `rm`.
pub fn remove_keeping_volumes(name: &str) {
    // The volumes keep their data but give the name back (a new container with the same name
    // and `-v /data` starts with an empty volume, as in Docker).
    for v in anonymous_volumes(name) {
        crate::resources::detach_volume(&v);
    }
    if exists(name) {
        crate::resources::container_event(name, "destroy");
    }
    let _ = fs::remove_dir_all(dir(name));
}

/// The record named `s`, by name, by id (or a prefix of it) or by the pid of a running container.
pub fn resolve(s: &str) -> Option<String> {
    if exists(s) {
        return Some(s.to_string());
    }
    if let Some(pid) = s.parse::<u32>().ok().filter(|p| status::is_running(*p))
        && let Some(n) = status::get(pid, "name")
        && exists(&n)
    {
        return Some(n);
    }
    let all = names();
    let hit: Vec<&String> = all
        .iter()
        .filter(|n| !s.is_empty() && read(n).get("id").is_some_and(|id| id.starts_with(s)))
        .collect();
    (hit.len() == 1).then(|| hit[0].clone())
}

/// The pid of the container if it is running.
pub fn running(name: &str) -> Option<u32> {
    status::list()
        .into_iter()
        .find(|(_, f)| f.get("name").is_some_and(|n| n == name))
        .map(|(id, _)| id)
}

/// Starts a detached container (its output goes to the log). The caller keeps the `Child`.
pub fn start(name: &str, hide_console: bool) -> Result<Child, String> {
    use std::os::windows::process::CommandExt;
    let s = spec(name);
    let file = s.get("file").ok_or("container has no spec")?;
    crate::resources::check_networks(name)?;
    if running(name).is_some() {
        return Err(format!("container {name} is already running"));
    }
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path(name))
        .map_err(|e| e.to_string())?;
    let err = log.try_clone().map_err(|e| e.to_string())?;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
    const DETACHED_PROCESS: u32 = 0x8;
    let flags = CREATE_NEW_PROCESS_GROUP | if hide_console { DETACHED_PROCESS } else { 0 };
    let mut c = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    c.args(["run", "-f", file])
        .env_remove(status::VAR_ID)
        .env_remove(status::VAR_CTL)
        .env_remove("ELFO_SERVICE")
        .env_remove("ELFO_PROJECT")
        .env("ELFO_NAME", name)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(err)
        .creation_flags(flags);
    if let Some(sv) = s.get("service").filter(|v| !v.is_empty()) {
        c.env("ELFO_SERVICE", sv);
    }
    if let Some(p) = s.get("project").filter(|v| !v.is_empty()) {
        c.env("ELFO_PROJECT", p);
    }
    let mut st = read(name);
    st.remove("finished");
    st.remove("exit");
    write(dir(name).join("state"), &st);
    not_inheritable();
    c.spawn().map_err(|e| format!("{name}: {e}"))
}

/// Detached services must not keep the caller's pipes open (its `output()` would wait for them).
/// Besides the standard handles, every inheritable handle of this process stops being so: a
/// process created by another thread of the caller (a parallel test, a script) may have passed us
/// the write end of somebody else's pipe, and the long-lived service would hold it until it ends.
pub fn not_inheritable() {
    use windows_sys::Win32::Foundation::{
        GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation,
    };
    // Handle values are multiples of four; a process of this kind has far fewer than this.
    for value in (4usize..0x8000).step_by(4) {
        let h = value as HANDLE;
        let mut flags = 0u32;
        // SAFETY: a plain query; a value that is not a handle only makes it fail.
        if unsafe { GetHandleInformation(h, &mut flags) } != 0 && flags & HANDLE_FLAG_INHERIT != 0 {
            // SAFETY: clearing the flag changes only whether children inherit the handle.
            unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0) };
        }
    }
}

/// Status text as `docker ps` shows it.
pub fn status_text(name: &str) -> String {
    let st = read(name);
    if let Some(pid) = running(name) {
        let up = st
            .get("started")
            .and_then(|s| s.parse().ok())
            .map_or_else(String::new, crate::status::since);
        let health = status::field(pid, "health").map_or_else(String::new, |h| format!(" ({h})"));
        if status::get(pid, "paused").is_some() {
            return format!("Up {up} (Paused)");
        }
        return format!("Up {up}{health}");
    }
    match (st.get("exit"), st.get("finished")) {
        (Some(code), Some(t)) => {
            let ago = t
                .parse::<u64>()
                .map_or_else(|_| String::new(), crate::status::since);
            format!("Exited ({code}) {ago} ago")
        }
        _ => "Created".to_string(),
    }
}
