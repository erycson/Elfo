//! The writable layer of a container outlives its process, as in Docker: `stop` and `start` keep the
//! files, and `diff`, `cp`, `export` and `commit` work on a stopped container.
//!
//! The guest's files live in RAM, so the container writes what it changed (the added and changed
//! files and the list of deleted ones) as `elfo-layer-<id>.tar` and `.changes` in its control
//! folder: when it ends, every few seconds while it runs, and when a `stop` or `kill` asks for it.
//! Whoever outlives it (the broker, the stopper) moves them to `containers/<name>/layer.*`. The
//! next start offers them back as `elfo-restore-<id>.*`. An `elfo-layer-<id>.none` says that nobody
//! will (`--rm`), and nothing is written.

use crate::{containers, files, image, section, status, tar, threads};
use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Memory::PAGE_READONLY;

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
    TMPFS.lock().expect("layer mutex poisoned").iter().any(|t| {
        path == t
            || path
                .strip_prefix(t.as_str())
                .is_some_and(|r| r.starts_with('/'))
    })
}

fn skipped(path: &str) -> bool {
    GENERATED.contains(&path) || in_tmpfs(path)
}

fn stash(dir: &Path, id: u32, kind: &str, ext: &str) -> PathBuf {
    dir.join(format!("elfo-{kind}-{id}.{ext}"))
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
fn kept(id: u32) -> bool {
    // Only the yes lasts: a `restart` may come to want it (`keep`).
    static KEPT: OnceLock<()> = OnceLock::new();
    KEPT.get().is_some()
        || !stash(&status::ctl_dir(), id, "layer", "none").exists() && {
            let _ = KEPT.set(());
            true
        }
}

/// The run `id` of a `--rm` container ends to start again: its files stay.
pub fn keep(id: u32) {
    if let Some(ctl) = status::get(id, "ctl_dir") {
        let _ = std::fs::remove_file(stash(Path::new(&ctl), id, "layer", "none"));
    }
}

fn save_as(id: u32) -> bool {
    let dir = status::ctl_dir();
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
        save_as(id);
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

/// How far container `id` is in writing its layer: a number that moves while it does.
fn progress(id: u32) -> u64 {
    status::get(id, "ctl_dir").map_or(0, |ctl| {
        let part = stash(Path::new(&ctl), id, "layer", "part");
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

/// Moves what the container saved into its record (by whoever outlives it).
pub fn collect(id: u32) {
    let (Some(name), Some(ctl)) = (status::get(id, "name"), status::get(id, "ctl_dir")) else {
        return;
    };
    let ctl = PathBuf::from(ctl);
    let keep = containers::exists(&name)
        && (status::get(id, status::RESTARTING).is_some() || !goes_away(&name));
    let dest = containers::dir(&name);
    for ext in ["tar", "changes"] {
        let from = stash(&ctl, id, "layer", ext);
        if keep && from.is_file() {
            let to = dest.join(format!("layer.{ext}"));
            let tmp = to.with_extension("part");
            if std::fs::copy(&from, &tmp).is_ok() {
                let _ = std::fs::rename(&tmp, &to);
            }
        }
        let _ = std::fs::remove_file(from);
    }
    // One cut short.
    let _ = std::fs::remove_file(stash(&ctl, id, "layer", "part"));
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
    let (Some(name), Some(ctl)) = (status::get(id, "name"), status::get(id, "ctl_dir")) else {
        return;
    };
    let src = containers::dir(&name);
    let ctl = PathBuf::from(ctl);
    if goes_away(&name) {
        let _ = std::fs::write(stash(&ctl, id, "layer", "none"), "");
    }
    for ext in ["tar", "changes"] {
        let from = src.join(format!("layer.{ext}"));
        if from.is_file() {
            let _ = std::fs::copy(&from, stash(&ctl, id, "restore", ext));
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
    let dir = status::ctl_dir();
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
}
