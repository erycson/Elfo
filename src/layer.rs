//! The writable layer of a container outlives its process, as in Docker: `stop` and `start` keep the
//! files, and `diff`, `cp`, `export` and `commit` work on a stopped container.
//!
//! The guest's files live in RAM, so the container writes what it changed (the added and changed
//! files and the list of deleted ones) as `elfo-layer-<id>.tar` and `.changes` in `ELFO_HOME/layers`
//! (inside the AppContainer, in its control folder, the one it may write): when it ends, every few seconds while it runs, and when a `stop` or `kill` asks for it.
//! Whoever outlives it (the broker, the stopper) moves them to `containers/<name>/layer.*`. The
//! next start offers them back as `elfo-restore-<id>.*`. An `elfo-layer-<id>.none` says that nobody
//! will (`--rm`), and nothing is written.
//!
//! Older builds left these files in `%TEMP%`, where a temporary file cleaner takes them and nobody
//! removed them: every start sweeps what no record and no process can still want.

use crate::{containers, files, image, section, status, tar, threads};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, FILETIME, GetLastError, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Memory::PAGE_READONLY;
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    WaitForSingleObject,
};

/// Generated at every start; restoring an old copy would show stale addresses.
const GENERATED: [&str; 3] = ["/etc/hosts", "/etc/resolv.conf", "/etc/hostname"];

static TMPFS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The `tmpfs` mounts: Docker does not keep their content.
pub fn set_tmpfs(paths: &[String]) {
    *TMPFS.lock().expect("layer mutex poisoned") = paths
        .iter()
        .map(|p| p.trim_end_matches('/').to_string())
        .collect();
}

/// Whether `path` is a `tmpfs` mount or is in one.
pub fn in_tmpfs(path: &str) -> bool {
    under(&TMPFS.lock().expect("layer mutex poisoned"), path)
}

pub fn tmpfs() -> Vec<String> {
    TMPFS.lock().expect("layer mutex poisoned").clone()
}

/// Whether `path` is one of `tops` or is in one.
pub fn under(tops: &[String], path: &str) -> bool {
    tops.iter().any(|t| {
        path == t
            || path
                .strip_prefix(t.as_str())
                .is_some_and(|r| r.starts_with('/'))
    })
}

/// Whether `path` is made again at every start, and so is never in the layer.
pub fn generated(path: &str) -> bool {
    GENERATED.contains(&path)
}

fn skipped(path: &str) -> bool {
    generated(path) || in_tmpfs(path)
}

fn stash(dir: &Path, id: u32, kind: &str, ext: &str) -> PathBuf {
    dir.join(format!("elfo-{kind}-{id}.{ext}"))
}

/// The field of the registry that says where the layer files of the run are. Without it (the
/// AppContainer, older builds) they are in its control folder.
pub const DIR_FIELD: &str = "layer_dir";

/// Set for the test runs of the project: what older builds left in `%TEMP%` is not swept.
const VAR_KEEP_TEMP: &str = "ELFO_KEEP_TEMP";

/// Where a run outside the AppContainer leaves its layer files.
pub fn home_dir() -> PathBuf {
    let dir = crate::store::home().join("layers");
    std::path::absolute(&dir).unwrap_or(dir)
}

/// The same, for the process that is the container.
fn own_dir() -> PathBuf {
    match std::env::var_os(status::VAR_CTL) {
        Some(ctl) => PathBuf::from(ctl),
        None => home_dir(),
    }
}

/// The same, for another process.
fn dir_of(id: u32) -> Option<PathBuf> {
    status::get(id, DIR_FIELD)
        .or_else(|| status::get(id, "ctl_dir"))
        .map(PathBuf::from)
}

fn changes_text(list: &[(char, String)]) -> String {
    list.iter().map(|(k, p)| format!("{k} {p}\n")).collect()
}

fn parse_changes(text: &str) -> Vec<(char, String)> {
    text.lines()
        .filter_map(|l| {
            let mut c = l.chars();
            let k = c.next()?;
            Some((k, c.as_str().strip_prefix(' ')?.to_string()))
        })
        .collect()
}

fn write_atomic(path: &Path, data: &[u8]) -> bool {
    let tmp = path.with_extension("part");
    std::fs::write(&tmp, data).is_ok() && std::fs::rename(&tmp, path).is_ok()
}

/// The size of what goes through memory at a time.
pub const PIECE: usize = 1 << 20;

/// A file being written by a thread of the loader: a `fork` does not wait for the disk.
pub struct Unhurried(pub File);

impl Write for Unhurried {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        threads::run_blocking(|| self.0.write(data))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Writes the entries `paths` of the container as a layer. The files go through piece by piece:
/// the layer may be larger than the memory the container is allowed.
fn write_tar(to: &Path, paths: impl Iterator<Item = impl AsRef<str>>) -> io::Result<()> {
    let file = Unhurried(File::create(to)?);
    let mut layer = tar::Stream::new(BufWriter::with_capacity(PIECE, file));
    let mut piece = vec![0; PIECE];
    for path in paths {
        // One deleted since it was listed is not there: a reader finds no content for it.
        let Some(entry) = files::take(path.as_ref()) else {
            continue;
        };
        let (item, size) = (image::item_of(&entry.node), entry.size);
        let content = Pieces {
            from: entry,
            piece: &mut piece,
            at: 0,
            end: 0,
        };
        layer.write(&item, size, content)?;
    }
    layer.close()?.flush()
}

/// Reads `from` a whole `piece` at a time: each read of it looks the file up.
struct Pieces<'a> {
    from: files::Taken,
    piece: &'a mut [u8],
    at: usize,
    end: usize,
}

impl Read for Pieces<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.at == self.end {
            (self.at, self.end) = (0, self.from.read(self.piece)?);
        }
        let n = buf.len().min(self.end - self.at);
        buf[..n].copy_from_slice(&self.piece[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// Everything the container's filesystem has, as a single layer.
pub fn write_all(to: &Path) -> io::Result<()> {
    write_tar(to, files::all_names().iter())
}

/// Writes the layer and then its list, which is what tells a reader that the layer is complete.
fn write_layer(layer: &Path, list_file: &Path) -> bool {
    let list = files::layer_changes(&skipped);
    let part = layer.with_extension("part");
    let there = list.iter().filter(|(k, _)| *k != 'D').map(|(_, p)| p);
    if write_tar(&part, there).is_err() {
        let _ = std::fs::remove_file(&part);
        return false;
    }
    std::fs::rename(&part, layer).is_ok() && write_atomic(list_file, changes_text(&list).as_bytes())
}

/// Held by the thread that writes the layer; the state of the files at the last `autosave`.
fn saving() -> MutexGuard<'static, Option<u64>> {
    static SAVING: Mutex<Option<u64>> = Mutex::new(None);
    // Whoever has it may be waiting for a fork, and the fork for this thread.
    threads::run_blocking(|| SAVING.lock().expect("layer mutex poisoned"))
}

/// Whether anybody will want the layer: a `--rm` container goes with its files.
pub fn kept(id: u32) -> bool {
    // Only the yes lasts: a `restart` may come to want it (`keep`).
    static KEPT: OnceLock<()> = OnceLock::new();
    KEPT.get().is_some()
        || !stash(&own_dir(), id, "layer", "none").exists() && {
            let _ = KEPT.set(());
            true
        }
}

/// The run `id` of a `--rm` container ends to start again: its files stay.
pub fn keep(id: u32) {
    if let Some(dir) = dir_of(id) {
        let _ = std::fs::remove_file(stash(&dir, id, "layer", "none"));
    }
}

fn save_as(id: u32) -> bool {
    let dir = own_dir();
    let _ = std::fs::create_dir_all(&dir);
    write_layer(
        &stash(&dir, id, "layer", "tar"),
        &stash(&dir, id, "layer", "changes"),
    )
}

/// The container writes its layer (called inside the container).
pub fn save() -> bool {
    let Some(id) = status::current_id() else {
        return false;
    };
    let _alone = saving();
    !kept(id) || save_as(id)
}

/// The same, as the container ends: nobody writes it again.
pub fn save_last() {
    if let Some(id) = status::current_id().filter(|&id| kept(id)) {
        let alone = saving();
        if save_as(id) {
            // The process above has nothing to add.
            let _ = std::fs::write(stash(&own_dir(), id, "layer", "saved"), "");
        }
        std::mem::forget(alone);
    }
}

/// Every few seconds, inside the container: saves the layer if it changed since the last time.
pub fn autosave() {
    let Some(id) = status::current_id().filter(|&id| kept(id)) else {
        return;
    };
    let mut last = saving();
    let sig = files::changes_signature(&skipped);
    if *last != Some(sig) && save_as(id) {
        *last = Some(sig);
    }
}

/// Whether the layer of container `id`, whose loader ended, is to be written by another: it did
/// not as it went, and somebody will want it.
pub fn wants_salvage(id: u32) -> bool {
    let entry = status::read_entry(id);
    let (Some(name), Some(dir)) = (entry.get("name"), dir_of(id)) else {
        return false;
    };
    !stash(&dir, id, "layer", "saved").exists()
        && status::record_of(&entry).is_some()
        && (entry.contains_key(status::RESTARTING) || !goes_away(name))
}

/// Writes the layer of container `id` from outside it: `list` are its changes and `put` adds the
/// entry of a path to the archive. An error leaves what was saved before.
pub fn write_from(
    id: u32,
    list: &[(char, String)],
    mut put: impl FnMut(&str, &mut tar::Stream<BufWriter<File>>) -> io::Result<()>,
) {
    let Some(dir) = dir_of(id) else {
        return;
    };
    let part = stash(&dir, id, "layer", "part");
    let written = File::create(&part).and_then(|file| {
        let mut layer = tar::Stream::new(BufWriter::with_capacity(PIECE, file));
        for (_, path) in list.iter().filter(|(k, _)| *k != 'D') {
            put(path, &mut layer)?;
        }
        layer.close()?.flush()
    });
    if written.is_err()
        || std::fs::rename(&part, stash(&dir, id, "layer", "tar")).is_err()
        || !write_atomic(
            &stash(&dir, id, "layer", "changes"),
            changes_text(list).as_bytes(),
        )
    {
        let _ = std::fs::remove_file(&part);
    }
}

/// How far container `id` is in writing its layer: a number that moves while it does.
fn progress(id: u32) -> u64 {
    dir_of(id).map_or(0, |dir| {
        let part = stash(&dir, id, "layer", "part");
        std::fs::metadata(part).map_or(0, |m| m.len())
    })
}

/// Windows reuses process ids: what an earlier holder of this one left is not of this container
/// (`--rm`'s mark would keep its files from being saved, another's layer would replace them).
pub fn forget_stale(dir: &Path, id: u32) {
    for (kind, ext) in [
        ("layer", "none"),
        ("layer", "tar"),
        ("layer", "changes"),
        ("layer", "part"),
        ("restore", "tar"),
        ("restore", "changes"),
    ] {
        let _ = std::fs::remove_file(stash(dir, id, kind, ext));
    }
}

/// Removes every file of the run `id`, which is over.
pub fn forget(id: u32) {
    if let Some(dir) = dir_of(id) {
        forget_stale(&dir, id);
    }
}

/// The run a layer file is of.
fn owner(name: &str) -> Option<u32> {
    let rest = name
        .strip_prefix("elfo-layer-")
        .or_else(|| name.strip_prefix("elfo-restore-"))?;
    let (id, ext) = rest.split_once('.')?;
    matches!(ext, "none" | "tar" | "changes" | "part")
        .then(|| id.parse().ok())
        .flatten()
}

/// Removes, up to `most`, the layer files of `dir` whose owner is gone: none of `recorded`, and no
/// process of that id that was there when the file was written.
fn sweep_dir(dir: &Path, recorded: &HashSet<u32>, most: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut started = HashMap::new();
    let mut left = most;
    for entry in entries.flatten() {
        if left == 0 {
            break;
        }
        let Some(id) = entry.file_name().to_str().and_then(owner) else {
            continue;
        };
        if recorded.contains(&id) {
            continue;
        }
        if let Some(start) = *started.entry(id).or_insert_with(|| started_at(id)) {
            // A copy keeps the time of what it was made from: the later of the two is when this
            // file came to be.
            let written = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok().max(m.created().ok()));
            if written.is_none_or(|at| start <= at) {
                continue;
            }
        }
        if std::fs::remove_file(entry.path()).is_ok() {
            left -= 1;
        }
    }
}

/// When the process that has the id now started. `None`: there is none. One that cannot be asked
/// counts as there since ever.
fn started_at(id: u32) -> Option<SystemTime> {
    // SAFETY: the handle is opened and closed here; the times are plain data.
    unsafe {
        let h = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            id,
        );
        if h.is_null() {
            return (GetLastError() == ERROR_ACCESS_DENIED).then_some(SystemTime::UNIX_EPOCH);
        }
        let running = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
        let mut times: [FILETIME; 4] = std::mem::zeroed();
        let [created, exited, kernel, user] = &mut times;
        let told = GetProcessTimes(h, created, exited, kernel, user) != 0;
        CloseHandle(h);
        let ticks = (u64::from(times[0].dwHighDateTime) << 32) | u64::from(times[0].dwLowDateTime);
        // Hundreds of nanoseconds from 1601 to 1970.
        let since = ticks.saturating_sub(116_444_736_000_000_000);
        running.then(|| {
            SystemTime::UNIX_EPOCH + Duration::from_nanos(if told { since * 100 } else { 0 })
        })
    }
}

/// What older builds left in the `temp` folder, which is shared by every home of the user. Only a
/// file of a run whose process id no process has, last written before the machine started or more
/// than a day ago, and that no record found in any home speaks of.
fn sweep_old_temp(temp: &Path, recorded: &HashSet<u32>, most: usize) {
    let Ok(entries) = std::fs::read_dir(temp) else {
        return;
    };
    let now = SystemTime::now();
    // SAFETY: no preconditions.
    let up = Duration::from_millis(unsafe { GetTickCount64() });
    let age = up.min(Duration::from_secs(24 * 60 * 60));
    let before = now.checked_sub(age).unwrap_or(SystemTime::UNIX_EPOCH);
    let mut alive = HashMap::new();
    let old: Vec<(u32, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let id = entry.file_name().to_str().and_then(owner)?;
            let data = entry.metadata().ok()?;
            let written = data.modified().ok().max(data.created().ok())?;
            (!recorded.contains(&id)
                && written < before
                && !*alive.entry(id).or_insert_with(|| started_at(id).is_some()))
            .then(|| (id, entry.path()))
        })
        .take(most)
        .collect();
    if old.is_empty() {
        return;
    }
    // Looked for only now: a start with nothing old pays nothing for it.
    let elsewhere = recorded_elsewhere();
    for (_, path) in old.iter().filter(|(id, _)| !elsewhere.contains(id)) {
        let _ = std::fs::remove_file(path);
    }
}

/// The runs the registries of other homes know: the default one and those that the runs of the
/// AppContainer name.
fn recorded_elsewhere() -> HashSet<u32> {
    let mut homes = crate::sandbox::homes_of_runs();
    if let Some(user) = std::env::var_os("USERPROFILE") {
        homes.push(PathBuf::from(user).join(".elfo"));
    }
    homes.sort();
    homes.dedup();
    homes
        .iter()
        .filter_map(|home| std::fs::read_dir(home.join("run")).ok())
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .collect()
}

/// At the start of a container: the layer files that nothing can still want, here and where older
/// builds left them. `recorded` are the runs the registry knows.
pub fn sweep(recorded: &HashSet<u32>) {
    // So that a start never pays for thousands of them at once.
    const MOST: usize = 500;
    sweep_dir(&home_dir(), recorded, MOST);
    if std::env::var_os(VAR_KEEP_TEMP).is_none() {
        sweep_old_temp(&std::env::temp_dir(), recorded, MOST);
    }
}

/// Moves what the container saved into its record (by whoever outlives it). False: it could not be
/// written there, and stays where it was.
pub fn collect(id: u32) -> bool {
    let entry = status::read_entry(id);
    let (Some(name), Some(dir)) = (entry.get("name"), dir_of(id)) else {
        return true;
    };
    let mut done = true;
    // Not into the record of a container that was given the name later.
    let keep = status::record_of(&entry).is_some()
        && (entry.contains_key(status::RESTARTING) || !goes_away(name));
    let dest = containers::dir(name);
    for ext in ["tar", "changes"] {
        let from = stash(&dir, id, "layer", ext);
        let to = dest.join(format!("layer.{ext}"));
        if keep && from.is_file() {
            let tmp = to.with_extension(format!("part{}", std::process::id()));
            if std::fs::copy(&from, &tmp)
                .and_then(|_| std::fs::rename(&tmp, &to))
                .is_err()
            {
                // It stays, for another try.
                let _ = std::fs::remove_file(&tmp);
                done = false;
                continue;
            }
        }
        let _ = std::fs::remove_file(from);
    }
    // One cut short.
    let _ = std::fs::remove_file(stash(&dir, id, "layer", "part"));
    if done {
        let _ = std::fs::remove_file(stash(&dir, id, "layer", "saved"));
    }
    done
}

/// Whether the container is removed when it ends (`--rm`).
pub fn goes_away(name: &str) -> bool {
    containers::spec(name).get("rm").is_some_and(|r| r == "1")
}

/// Before a container starts: leaves its saved layer where it will look for it.
pub fn offer(id: u32) {
    // What an earlier run of this container saved and nobody outlived it to take, under a restart
    // policy.
    collect(id);
    let (Some(name), Some(dir)) = (status::get(id, "name"), dir_of(id)) else {
        return;
    };
    let src = containers::dir(&name);
    let _ = std::fs::create_dir_all(&dir);
    if goes_away(&name) {
        let _ = std::fs::write(stash(&dir, id, "layer", "none"), "");
    }
    for ext in ["tar", "changes"] {
        let from = src.join(format!("layer.{ext}"));
        if from.is_file() {
            let _ = std::fs::copy(&from, stash(&dir, id, "restore", ext));
        }
    }
}

/// Hands `f` what the file has where it is on the disk: no copy of it in memory. `f` keeps nothing
/// of it, although the type lets it. `None`: it cannot be read.
pub fn in_place<R>(path: &Path, f: impl FnOnce(&'static [u8]) -> R) -> Option<R> {
    use std::os::windows::io::AsRawHandle;
    let file = File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    let view = section::create_for_file(file.as_raw_handle().cast(), PAGE_READONLY)
        .and_then(|s| section::map(&s, 0, size, PAGE_READONLY, None))
        .ok()?;
    // SAFETY: `size` bytes of the view, mapped until `f` is done with them.
    let r = f(unsafe { std::slice::from_raw_parts(view.base as *const u8, size as usize) });
    section::unmap(view.base);
    Some(r)
}

/// Puts a saved layer over the files there are. False: there is none, or it cannot be read.
fn put_back(tar_path: &Path, changes_path: &Path) -> bool {
    let Ok(list) = std::fs::read_to_string(changes_path) else {
        return false;
    };
    in_place(tar_path, |bytes| {
        let nodes = image::nodes_of(bytes)?;
        files::import_changes(&parse_changes(&list), &nodes);
        Ok::<_, String>(())
    })
    .is_some_and(|r| r.is_ok())
}

/// Inside the container, right after the image is mounted: puts the saved layer back.
pub fn restore() {
    let Some(id) = status::current_id() else {
        return;
    };
    let dir = own_dir();
    let (t, c) = (
        stash(&dir, id, "restore", "tar"),
        stash(&dir, id, "restore", "changes"),
    );
    if !put_back(&t, &c) && c.is_file() {
        eprintln!("[loader] warning: the files the container had changed cannot be read");
    }
    let _ = std::fs::remove_file(t);
    let _ = std::fs::remove_file(c);
}

/// `working_dir` of the container's service, when it sets one.
fn workdir_of(name: &str) -> Option<String> {
    let spec = containers::spec(name);
    let text = std::fs::read_to_string(spec.get("file")?).ok()?;
    let manifest = match spec.get("service").filter(|s| !s.is_empty()) {
        Some(service) => crate::compose::parse_service(&text, spec.get("project")?, service),
        None => crate::compose::parse(&text),
    };
    Some(manifest.ok()?.workdir).filter(|w| !w.is_empty())
}

/// Answers a request about the files of a container that is not running: the image and the saved
/// layer are put in RAM in this very process and the same code that serves a running container
/// runs over them. Returns the exit code, the standard output and the error text.
pub fn serve_stopped(
    name: &str,
    req: &serde_json::Value,
    input: Option<&[u8]>,
) -> Result<(i32, Vec<u8>, String), String> {
    let state = containers::read(name);
    let image_name = state.get("image").cloned().unwrap_or_default();
    let file = crate::images::resolve(&image_name)?;
    let img = image::read(&crate::store::image_path(&file))?;
    files::init(PathBuf::from("."), &["/".to_string()]);
    img.seed_layer()?;
    files::mark_baseline();
    let dir = containers::dir(name);
    let (layer, list_file) = (dir.join("layer.tar"), dir.join("layer.changes"));
    if !put_back(&layer, &list_file) && !state.contains_key("started") {
        // Docker makes the working folder as it creates the container; here it is made when the
        // files of one that never ran are first asked for, and by its start.
        let workdir = workdir_of(name).unwrap_or_else(|| img.config.workdir.clone());
        // One that is a file is told by the start.
        let _ = crate::loader::make_workdir(&workdir);
    }
    let base = dir.join(format!("elfo-op-offline-{}", std::process::id()));
    if let Some(d) = input {
        std::fs::write(base.with_extension("in"), d).map_err(|e| e.to_string())?;
    }
    let code = crate::requests::serve(req, &base);
    let out = std::fs::read(base.with_extension("out")).unwrap_or_default();
    let err = std::fs::read_to_string(base.with_extension("err")).unwrap_or_default();
    for ext in ["in", "out", "err"] {
        let _ = std::fs::remove_file(base.with_extension(ext));
    }
    if code == 0 && req["kind"] == "cp-in" {
        write_layer(&layer, &list_file);
    }
    Ok((code, out, err))
}

/// Waits until `done`, at most `patience` counted from when the layer of container `id` last grew.
pub fn wait(id: u32, patience: Duration, done: impl Fn() -> bool) {
    let mut last = progress(id);
    let mut limit = Instant::now() + patience;
    while !done() && Instant::now() < limit {
        std::thread::sleep(Duration::from_millis(20));
        let now = progress(id);
        if now != last {
            (last, limit) = (now, Instant::now() + patience);
        }
    }
}

/// A running container is asked to save its layer now (before it is stopped by force), and the
/// answer is collected. Waits a few seconds at most from the last sign of it being written.
pub fn checkpoint(id: u32) {
    let Some(ctl) = status::get(id, "ctl_dir").map(PathBuf::from) else {
        return;
    };
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let base = ctl.join(format!("elfo-op-{id}-{n}"));
    let tmp = base.with_extension("tmp");
    if std::fs::write(&tmp, r#"{"kind":"save"}"#).is_err()
        || std::fs::rename(&tmp, base.with_extension("req")).is_err()
    {
        return;
    }
    wait(id, Duration::from_secs(3), || {
        base.with_extension("exit").is_file()
    });
    for ext in ["exit", "out", "err", "req", "run", "tmp"] {
        let _ = std::fs::remove_file(base.with_extension(ext));
    }
    collect(id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_survive_text() {
        let list = vec![('A', "/a b".to_string()), ('D', "/x".to_string())];
        assert_eq!(parse_changes(&changes_text(&list)), list);
    }

    #[test]
    fn generated_files_and_tmpfs_are_not_kept() {
        set_tmpfs(&["/run/".to_string()]);
        assert!(skipped("/etc/hosts"));
        assert!(skipped("/run"));
        assert!(skipped("/run/x"));
        assert!(!skipped("/runner"));
        assert!(!skipped("/etc/passwd"));
        set_tmpfs(&[]);
    }

    #[test]
    fn layer_files_are_told_by_name() {
        assert_eq!(owner("elfo-layer-12.none"), Some(12));
        assert_eq!(owner("elfo-restore-7.changes"), Some(7));
        assert_eq!(owner("elfo-layer-12.txt"), None);
        assert_eq!(owner("elfo-oom-12"), None);
        assert_eq!(owner("elfo-layer-x.tar"), None);
    }

    #[test]
    fn only_files_of_owners_that_are_gone_are_swept() {
        use std::os::windows::process::CommandExt;
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "target/tmp/elfo-layer-sweep-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("folder");
        let write = |name: String| {
            let path = dir.join(name);
            std::fs::write(&path, b"x").expect("file");
            path
        };
        // No process has an id that is not a multiple of four.
        let dead = write("elfo-layer-4294967293.tar".into());
        let recorded = write("elfo-layer-4294967289.tar".into());
        let other = write("elfo-oom-4294967293".into());
        let ours = write(format!("elfo-layer-{}.none", std::process::id()));
        // A process that took the id after the file was written.
        let reused = dir.join("reused");
        std::fs::write(&reused, b"x").expect("file");
        std::thread::sleep(Duration::from_millis(50));
        let mut child = std::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()
            .expect("ping");
        let taken = dir.join(format!("elfo-layer-{}.changes", child.id()));
        std::fs::rename(&reused, &taken).expect("rename");
        sweep_dir(&dir, &HashSet::from([4294967289]), usize::MAX);
        let found = [&dead, &recorded, &other, &ours, &taken].map(|p| p.exists());
        let _ = child.kill();
        let _ = child.wait();
        std::fs::remove_dir_all(&dir).expect("remove");
        assert_eq!(found, [false, true, true, true, false]);
    }
}
