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
    let root = root();
    match fs::read_to_string(alias(name)) {
        Ok(folder) => root.join(folder),
        Err(_) => root.join(name),
    }
}

// A rename keeps the folder of the record, which a running container has open (Windows does not
// rename such a folder): `.names\<name>` says which folder it is, and `name` in it what the
// container is called now.
fn alias(name: &str) -> PathBuf {
    root().join(".names").join(name)
}

/// What the record kept in `folder` is called.
fn name_in(folder: &std::path::Path, otherwise: &str) -> String {
    fs::read_to_string(folder.join("name")).unwrap_or_else(|_| otherwise.to_string())
}

/// What the daemon says of a name that it does not accept.
fn invalid_name(name: &str) -> String {
    format!("Invalid container name ({name}), only [a-zA-Z0-9][a-zA-Z0-9_.-] are allowed")
}

/// What it says of one that another container has.
fn name_taken(name: &str) -> String {
    let id = read(name).remove("id").unwrap_or_default();
    format!(
        "Conflict. The container name \"/{name}\" is already in use by container \"{id}\". \
         You have to remove (or rename) that container to be able to reuse that name."
    )
}

/// Gives the container `old` the name `new`, which must be free.
pub fn rename(old: &str, new: &str) -> Result<(), String> {
    if new.is_empty() {
        return Err("Neither old nor new names may be empty".into());
    }
    if new == old {
        return Err("Renaming a container with the same name as its current name".into());
    }
    let refused = |why: String| Err(format!("Error when allocating new name: {why}"));
    if new.starts_with('.') || new.contains(['/', '\\', ':', '~']) {
        return refused(invalid_name(new));
    }
    if exists(new) {
        return refused(name_taken(new));
    }
    let folder = dir(old);
    let io = |e: std::io::Error| format!("rename {old}: {e}");
    fs::create_dir_all(root().join(".names")).map_err(io)?;
    if folder.file_name().is_some_and(|f| f == new) {
        let _ = fs::remove_file(alias(new));
    } else {
        let target = folder.file_name().unwrap_or_default().to_string_lossy();
        fs::write(alias(new), target.as_bytes()).map_err(io)?;
    }
    fs::write(folder.join("name"), new).map_err(io)?;
    let _ = fs::remove_file(alias(old));
    Ok(())
}

pub fn log_path(name: &str) -> PathBuf {
    dir(name).join("log")
}

/// The log of a container, rotated as `--log-opt max-size/max-file` say: `log` is the current
/// file, `log.1`… the older ones, `log.base` how many bytes were already thrown away.
pub struct LogFile {
    path: PathBuf,
    file: fs::File,
    len: u64,
    /// Position of the next byte in all that was ever written.
    pos: u64,
    max: u64,
    files: u32,
}

fn rotated(path: &std::path::Path, n: u32) -> PathBuf {
    path.with_extension(n.to_string())
}

impl LogFile {
    /// `max` 0: never rotated.
    pub fn open(path: PathBuf, max: u64, files: u32) -> std::io::Result<LogFile> {
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let len = file.metadata()?.len();
        let (base, older) = older_of(&path);
        let pos = base + older.iter().map(|d| d.len() as u64).sum::<u64>() + len;
        Ok(LogFile {
            path,
            file,
            len,
            pos,
            max,
            files: files.max(1),
        })
    }

    /// `stderr`: which of the container's streams wrote it, for those attached to it.
    pub fn write(&mut self, data: &[u8], stderr: bool) {
        use std::io::Write;
        // When these bytes were written, for `logs -t/--since/--until`.
        if let Ok(mut times) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path.with_extension("times"))
        {
            let mark = if stderr { " e" } else { "" };
            let _ = times.write_all(format!("{} {}{mark}\n", self.pos, now_nanos()).as_bytes());
        }
        for line in data.split_inclusive(|&b| b == b'\n') {
            if self.max > 0 && self.len > 0 && self.len + line.len() as u64 > self.max {
                self.rotate();
            }
            if self.file.write_all(line).is_ok() {
                self.len += line.len() as u64;
                self.pos += line.len() as u64;
            }
        }
    }

    /// Copies and truncates, so that other handles of the file stay valid.
    fn rotate(&mut self) {
        let size = |p: &std::path::Path| fs::metadata(p).map_or(0, |m| m.len());
        let oldest = self.files - 1;
        let dropped = if oldest == 0 {
            size(&self.path)
        } else {
            let p = rotated(&self.path, oldest);
            let n = size(&p);
            let _ = fs::remove_file(p);
            n
        };
        for n in (1..oldest).rev() {
            let _ = fs::rename(rotated(&self.path, n), rotated(&self.path, n + 1));
        }
        if oldest > 0 {
            let _ = fs::copy(&self.path, rotated(&self.path, 1));
        }
        let base = self.path.with_extension("base");
        let old: u64 = fs::read_to_string(&base)
            .ok()
            .and_then(|t| t.parse().ok())
            .unwrap_or(0);
        let _ = fs::write(&base, (old + dropped).to_string());
        if let Ok(f) = OpenOptions::new().write(true).open(&self.path) {
            let _ = f.set_len(0);
        }
        self.len = 0;
        // The times of the bytes thrown away go with them.
        let path = self.path.with_extension("times");
        let text = fs::read_to_string(&path).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        // The last record at or before the new start still dates the bytes kept.
        let first = lines
            .partition_point(|l| parse_time_line(l).is_some_and(|(p, ..)| p <= old + dropped))
            .saturating_sub(1);
        let kept: String = lines[first..].iter().map(|l| format!("{l}\n")).collect();
        let _ = fs::write(path, kept);
    }
}

fn now_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64)
}

/// `position nanoseconds [e]`: where a write starts, when it was and whether it was to stderr.
fn parse_time_line(l: &str) -> Option<(u64, u64, bool)> {
    let mut words = l.split(' ');
    let pos = words.next()?.parse().ok()?;
    let nanos = words.next()?.parse().ok()?;
    Some((pos, nanos, words.next() == Some("e")))
}

/// The bytes of a log from position `offset` (which moves past them) to `limit`, cut where the
/// stream changes: `(is stderr, bytes)`. `data` starts at position `base`.
fn streams(
    base: u64,
    data: &[u8],
    times: &str,
    offset: &mut u64,
    limit: u64,
) -> Vec<(bool, Vec<u8>)> {
    let times: Vec<(u64, u64, bool)> = times.lines().filter_map(parse_time_line).collect();
    let end = (base + data.len() as u64).min(limit);
    let mut at = (*offset).max(base);
    let mut out = Vec::new();
    while at < end {
        let next = times.partition_point(|&(p, ..)| p <= at);
        let stderr = next.checked_sub(1).is_some_and(|i| times[i].2);
        let stop = times.get(next).map_or(end, |&(p, ..)| p.min(end));
        out.push((
            stderr,
            data[(at - base) as usize..(stop - base) as usize].to_vec(),
        ));
        at = stop;
    }
    *offset = (*offset).max(end);
    out
}

/// Follows a log, each stream apart. What was written is read to its end even if the record goes
/// away meanwhile (`--rm`).
pub struct LogTail {
    name: String,
    offset: u64,
    base: u64,
    log: Option<fs::File>,
    times: Option<fs::File>,
    /// How long both files were at the last read.
    seen: Option<(u64, u64)>,
}

impl LogTail {
    /// Of all that is kept, or of what comes from now on.
    pub fn new(name: &str, from_now: bool) -> LogTail {
        let path = log_path(name);
        let held = |p: PathBuf| {
            OpenOptions::new()
                .create(true)
                .append(true)
                .read(true)
                .open(p)
                .ok()
        };
        LogTail {
            name: name.to_string(),
            offset: if from_now { log_end(name) } else { 0 },
            base: older_of(&path).0,
            log: held(path.clone()),
            times: held(path.with_extension("times")),
            seen: None,
        }
    }

    /// What is new, up to position `limit`: `(is stderr, bytes)`.
    pub fn read(&mut self, limit: u64) -> Vec<(bool, Vec<u8>)> {
        let len = |f: &Option<fs::File>| {
            (f.as_ref().and_then(|f| f.metadata().ok())).map_or(0, |m| m.len())
        };
        let now = (len(&self.log), len(&self.times));
        if self.seen.replace(now) == Some(now) {
            return Vec::new();
        }
        let (data, times) = self.kept();
        let new = streams(self.base, &data, &times, &mut self.offset, limit);
        if self.offset >= limit {
            // There may be more after it.
            self.seen = None;
        }
        new
    }

    /// What the process that starts the container said (warnings), before the first thing the
    /// container wrote. It is not marked in the log.
    pub fn preamble(&mut self) -> String {
        let (data, times) = self.kept();
        let first = (times.lines().filter_map(parse_time_line))
            .map(|t| t.0)
            .find(|&at| at >= self.offset)
            .unwrap_or(u64::MAX);
        let place = |at: u64| (at.saturating_sub(self.base) as usize).min(data.len());
        String::from_utf8_lossy(&data[place(self.offset)..place(first)]).into_owned()
    }

    /// All that is in the log, and the marks of when each part was written.
    fn kept(&mut self) -> (Vec<u8>, String) {
        let (data, times) = if exists(&self.name) {
            let (base, data) = log_contents(&self.name);
            self.base = base;
            let times = log_path(&self.name).with_extension("times");
            (data, fs::read(times).unwrap_or_default())
        } else {
            use std::io::{Read, Seek, SeekFrom};
            let all = |f: &mut Option<fs::File>| {
                let mut data = Vec::new();
                if let Some(f) = f
                    && f.seek(SeekFrom::Start(0)).is_ok()
                {
                    let _ = f.read_to_end(&mut data);
                }
                data
            };
            (all(&mut self.log), all(&mut self.times))
        };
        (data, String::from_utf8_lossy(&times).into_owned())
    }
}

/// The position after all that was written to the log.
pub fn log_end(name: &str) -> u64 {
    let (base, data) = log_contents(name);
    base + data.len() as u64
}

/// What rotation left behind: the position of the first byte kept and the older files.
fn older_of(path: &std::path::Path) -> (u64, Vec<Vec<u8>>) {
    let base = fs::read_to_string(path.with_extension("base"))
        .ok()
        .and_then(|t| t.parse().ok())
        .unwrap_or(0);
    let older = (1..).take_while(|&n| rotated(path, n).is_file()).count() as u32;
    let files = (1..=older)
        .rev()
        .map(|n| fs::read(rotated(path, n)).unwrap_or_default())
        .collect();
    (base, files)
}

/// Everything still kept of a container's log, oldest first, and the position of its first byte
/// in all that was ever written.
pub fn log_contents(name: &str) -> (u64, Vec<u8>) {
    let path = log_path(name);
    let (base, older) = older_of(&path);
    let mut data = older.concat();
    data.extend(fs::read(&path).unwrap_or_default());
    (base, data)
}

/// A line of the log.
pub struct LogLine {
    /// The nanoseconds since 1970 at which it was written, when the writer recorded them.
    pub at: Option<u64>,
    pub stderr: bool,
    pub text: String,
}

/// The whole lines written after position `offset`, which moves past them.
pub fn log_after(name: &str, offset: &mut u64) -> Vec<LogLine> {
    let (base, data) = log_contents(name);
    let start = (offset.saturating_sub(base) as usize).min(data.len());
    let end = data.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let end = end.max(start);
    *offset = base + end as u64;
    let times: Vec<(u64, u64, bool)> = fs::read_to_string(log_path(name).with_extension("times"))
        .unwrap_or_default()
        .lines()
        .filter_map(parse_time_line)
        .collect();
    let mut at = base + start as u64;
    data[start..end]
        .split_inclusive(|&b| b == b'\n')
        .map(|line| {
            let i = times.partition_point(|&(p, ..)| p <= at);
            at += line.len() as u64;
            let text = String::from_utf8_lossy(line);
            let write = i.checked_sub(1).map(|i| times[i]);
            LogLine {
                at: write.map(|w| w.1),
                stderr: write.is_some_and(|w| w.2),
                text: text.trim_end_matches(['\n', '\r']).to_string(),
            }
        })
        .collect()
}

/// The position after the last `lines` lines: where `--tail` starts reading.
pub fn log_tail(name: &str, lines: usize) -> u64 {
    let (base, data) = log_contents(name);
    let all: Vec<&[u8]> = data.split_inclusive(|&b| b == b'\n').collect();
    let skipped: usize = all[..all.len().saturating_sub(lines)]
        .iter()
        .map(|l| l.len())
        .sum();
    base + skipped as u64
}

/// What `logging` of the service asks of the process that writes the log, before it starts it.
pub fn prepare_log(c: Option<&crate::compose::Manifest>) {
    let Ok(name) = std::env::var("ELFO_NAME") else {
        return;
    };
    if !exists(&name) {
        return;
    }
    let driver = c.map_or("", |c| c.logging.as_str());
    set(&name, "logdriver", driver);
    let remote = c.filter(|_| crate::logdriver::REMOTE.contains(&driver));
    let cached = !remote.is_some_and(|c| {
        c.log_opts
            .iter()
            .any(|(k, v)| k == "cache-disabled" && v == "true")
    });
    let readable = driver != "none" && cached;
    set(&name, "logread", if readable { "" } else { "no" });
    let (max, files) = match c {
        // Nothing can read the log: a little is kept, for the terminals attached to it.
        _ if !readable => (1 << 20, 1),
        _ => c.map_or((0, 1), |c| (c.log_size, c.log_files)),
    };
    let config = remote.map(|c| driver_config(&name, c).to_string());
    // SAFETY: there is still only one thread, before any loader work.
    unsafe {
        match config {
            Some(config) => std::env::set_var(crate::sandbox::VAR_TEE_DRIVER, config),
            None => std::env::remove_var(crate::sandbox::VAR_TEE_DRIVER),
        }
        std::env::set_var(crate::sandbox::VAR_TEE_ROTATE, format!("{max}:{files}"));
        if std::env::var_os(crate::sandbox::VAR_TEE_LOG).is_none() {
            std::env::set_var(crate::sandbox::VAR_TEE_LOG, log_path(&name));
            std::env::set_var(crate::sandbox::VAR_TEE_QUIET, "1");
        }
    }
}

/// What a logging driver is told of the container.
fn driver_config(name: &str, c: &crate::compose::Manifest) -> serde_json::Value {
    let state = read(name);
    let image = spec(name)
        .get("image")
        .cloned()
        .unwrap_or_else(|| c.image.clone());
    let pairs = |list: &[(String, String)]| -> serde_json::Map<String, serde_json::Value> {
        list.iter()
            .map(|(k, v)| (k.clone(), serde_json::json!(v)))
            .collect()
    };
    // Only if an option asks for it: the whole goes in a variable of the environment.
    let wants_env = c
        .log_opts
        .iter()
        .any(|(k, _)| k == "env" || k == "env-regex");
    let env: Vec<String> = c
        .env
        .iter()
        .filter(|_| wants_env)
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    let command: Vec<&str> = c
        .entrypoint
        .iter()
        .chain(&c.cmd)
        .map(String::as_str)
        .collect();
    serde_json::json!({
        "driver": c.logging,
        "options": pairs(&c.log_opts),
        "id": state.get("id"),
        "name": name,
        "image_id": crate::images::meta(&image).map(|m| m.id).unwrap_or_default(),
        "image": image,
        "command": command.join(" "),
        "created": state.get("created").and_then(|t| t.parse::<u64>().ok()),
        "labels": pairs(&c.labels),
        "env": env,
    })
}

pub fn exists(name: &str) -> bool {
    let folder = dir(name);
    folder.join("spec").is_file() && name_in(&folder, name) == name
}

/// `logs` cannot read what this container writes (`none`, or no cache of a remote driver).
pub fn unreadable(state: &Fields) -> bool {
    state.get("logread").is_some_and(|v| v == "no")
}

pub fn names() -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(root())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("spec").is_file())
        .filter_map(|e| {
            let folder = e.file_name().into_string().ok()?;
            Some(name_in(&e.path(), &folder))
        })
        .collect();
    // Read once each: another process may write to a record meanwhile.
    v.sort_by_cached_key(|n| {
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
    status::write_fields(&path, f);
}

pub fn set(name: &str, key: &str, value: &str) {
    let mut f = read(name);
    f.insert(key.to_string(), value.to_string());
    write(dir(name).join("state"), &f);
}

/// Takes `key` out of the state of container `name`.
pub fn unset(name: &str, key: &str) {
    let mut f = read(name);
    if f.remove(key).is_some() {
        write(dir(name).join("state"), &f);
    }
}

/// Set by `start` for the process it waits on: the record of a `--rm` container that fails to
/// start is then `start`'s to remove, once it has read why.
pub const VAR_AWAITED: &str = "ELFO_AWAITED";

/// What the environment says of one start of a container, and of no other that comes from it.
pub const OF_A_START: [&str; 6] = [
    VAR_AWAITED,
    crate::attach::VAR_AWAITED,
    crate::attach::VAR_HELD,
    crate::sandbox::VAR_TEE_LOG,
    crate::sandbox::VAR_TEE_QUIET,
    crate::tty::VAR_SIZE,
];

/// Whether the container ran and ended. One whose first start failed is still `created`.
pub fn exited(st: &Fields) -> bool {
    st.contains_key("finished") && !st.contains_key("failed")
}

/// Why the last start failed.
pub fn start_error(st: &Fields) -> Option<String> {
    let error = st.get("error").filter(|e| !e.is_empty())?;
    Some(error.replace('\u{1}', "\n"))
}

pub fn set_start_error(name: &str, error: &str) {
    // Without what the client says before it. A field of the record is one line.
    let error = error.strip_prefix(crate::engine::DAEMON).unwrap_or(error);
    let line = error.trim_end().replace('\r', "").replace('\n', "\u{1}");
    set(name, "error", &line);
}

/// A container that ended before its program was in place: the start failed, also when nothing
/// recorded why.
pub fn ended_early(name: &str, code: i32) {
    if start_error(&read(name)).is_none() {
        let how = format!("the container ended before its program started (status {code})");
        set_start_error(name, &how);
    }
}

/// The status `docker run` ends with when the start fails.
pub fn start_status(error: &str) -> i32 {
    let has = |words: &[&str]| words.iter().any(|w| error.contains(w));
    if has(&[
        "not found in the image PATH",
        "(errno 2)",
        "no such file or directory",
        "executable file not found",
    ]) {
        127
    } else if has(&["(errno 13)", "permission denied"]) {
        126
    } else {
        125
    }
}

/// The record of a container whose start failed, as Docker leaves it: `created`, or `exited`
/// if it had run before or what is missing is a device, with the status of the failure.
pub fn failed_start(name: &str, status: i32) {
    let mut st = read(name);
    let device = start_error(&st).is_some_and(|e| e.contains("error gathering device information"));
    let code = if status == 125 { 128 } else { status };
    st.insert("exit".into(), code.to_string());
    st.insert("finished".into(), now().to_string());
    if device {
        st.entry("started".into())
            .or_insert_with(|| now().to_string());
    } else if !st.contains_key("ran") {
        st.insert("failed".into(), "1".into());
    }
    write(dir(name).join("state"), &st);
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
        return Err(crate::engine::daemon(invalid_name(name)));
    }
    let taken = || crate::engine::daemon(name_taken(name));
    if exists(name) {
        return Err(taken());
    }
    // The folder of this name may still hold a container that was renamed.
    let _ = fs::remove_file(alias(name));
    let moved = root().join(name).join("spec").is_file();
    if moved {
        let folder = (1..)
            .map(|n| format!("{name}~{n}"))
            .find(|f| !root().join(f).join("spec").is_file())
            .expect("a free folder");
        fs::create_dir_all(root().join(".names")).map_err(|e| e.to_string())?;
        fs::write(alias(name), &folder).map_err(|e| e.to_string())?;
    }
    fs::create_dir_all(dir(name)).map_err(|e| e.to_string())?;
    // Of two creations at once, one gets the name.
    fs::File::create_new(dir(name).join("spec")).map_err(|_| taken())?;
    if moved {
        // The folder is called otherwise; the record says what the container is called.
        fs::write(dir(name).join("name"), name).map_err(|e| e.to_string())?;
    }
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
    remove_folder(&dir(name));
    let _ = fs::remove_file(alias(name));
}

/// Removes the folder of a record. Windows refuses while somebody else (another `elfo` reading it,
/// the antivirus) has a file of it open, and the record left behind would keep the name taken: as
/// Docker, the caller does not go on before it is gone.
fn remove_folder(path: &std::path::Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while let Err(e) = fs::remove_dir_all(path) {
        if e.kind() == std::io::ErrorKind::NotFound {
            break;
        }
        if std::time::Instant::now() > deadline {
            eprintln!("[loader] could not remove {}: {e}", path.display());
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// The record named `s`, by name, by id (or a prefix of it) or by the pid of a running container.
pub fn resolve(s: &str) -> Option<String> {
    if exists(s) {
        return Some(s.to_string());
    }
    if let Some(pid) = s.parse::<u32>().ok()
        && let Some(id) = status::of_first(pid).or(status::is_running(pid).then_some(pid))
        && let Some(n) = status::get(id, "name")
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
    let entries = status::list();
    let record = read(name);
    entries
        .into_iter()
        // Not a container removed a moment ago that had this name and is still leaving.
        .find(|(_, f)| {
            f.get("name").is_some_and(|n| n == name)
                && (record.is_empty() || status::same_container(f, &record))
        })
        .map(|(id, _)| id)
}

/// Starts a detached container (its output goes to the log). The caller keeps the `Child`.
pub fn start(name: &str, hide_console: bool) -> Result<Child, String> {
    start_awaited(name, hide_console, None)
}

/// `start` that waits for those who are to see all of the output (`attach::await_these`).
pub fn start_awaited(
    name: &str,
    hide_console: bool,
    awaited: Option<&str>,
) -> Result<Child, String> {
    // In Docker it is the daemon that starts it.
    launch(name, hide_console, awaited).map_err(crate::engine::daemon)
}

fn launch(name: &str, hide_console: bool, awaited: Option<&str>) -> Result<Child, String> {
    use std::os::windows::process::CommandExt;
    let s = spec(name);
    let file = s.get("file").ok_or("container has no spec")?;
    crate::resources::check_networks(name)?;
    if running(name).is_some() {
        return Err(format!("container {name} is already running"));
    }
    crate::netns::join(name)?;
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
    for var in OF_A_START {
        c.env_remove(var);
    }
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
    c.env(VAR_AWAITED, "1");
    if let Some(awaited) = awaited {
        c.env(crate::attach::VAR_AWAITED, awaited);
    }
    let mut st = read(name);
    if exited(&st) {
        st.insert("ran".into(), "1".into());
    }
    st.remove("failed");
    st.remove("finished");
    st.remove("exit");
    st.remove("oom");
    st.remove("restarts");
    st.remove("error");
    write(dir(name).join("state"), &st);
    not_inheritable();
    let mut child = c.spawn().map_err(|e| format!("{name}: {e}"))?;
    // Back only when its program is in place (or it is already over, or being restarted), as
    // `docker run -d` does: `wait`, `exec`, `stop` and a container joining it find it.
    let begin = std::time::Instant::now();
    let up =
        || running(name).is_some_and(|p| status::is_up(p) || status::get(p, "restarted").is_some());
    while !up()
        && !read(name).contains_key("finished")
        && matches!(child.try_wait(), Ok(None))
        && begin.elapsed() < std::time::Duration::from_secs(30)
    {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // So the event is there when `start` returns.
    if let Some(id) = running(name).filter(|&id| status::is_up(id)) {
        status::started(id);
    }
    // Ended without a record of its end: killed on the way.
    if let Ok(Some(status)) = child.try_wait()
        && exists(name)
        && !read(name).contains_key("finished")
    {
        ended_early(name, status.code().unwrap_or(1));
        failed_start(name, 125);
    }
    // A start that failed is the error of `start`.
    if let Some(error) = start_error(&read(name)) {
        if spec(name).get("rm").is_some_and(|r| r == "1") {
            remove(name);
        }
        return Err(error);
    }
    Ok(child)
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

/// `-i`: the container has an input that those attached to it write to.
pub fn takes_input(name: &str) -> bool {
    spec(name).get("stdin").is_some_and(|v| v == "1")
        || crate::engine::service_doc(name)["stdin_open"] == true
}

/// Docker's `StdinOnce`: that input ends with the first of them. So it is unless the container was
/// created to be detached.
pub fn input_once(name: &str) -> bool {
    spec(name).get("stdin_once").is_some_and(|v| v == "1")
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
        (Some(code), Some(t)) if exited(&st) => {
            let ago = t
                .parse::<u64>()
                .map_or_else(|_| String::new(), crate::status::since);
            format!("Exited ({code}) {ago} ago")
        }
        _ => "Created".to_string(),
    }
}
