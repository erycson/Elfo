//! The writable layer of a container outlives its process, as in Docker: `stop` and `start` keep the
//! files, and `diff`, `cp`, `export` and `commit` work on a stopped container.
//!
//! The guest's files live in RAM, so the container writes what it changed (the added and changed
//! files and the list of deleted ones) as `elfo-layer-<id>.tar` and `.changes` in its control
//! folder: when it ends, every few seconds while it runs, and when a `stop` or `kill` asks for it.
//! Whoever outlives it (the broker, the stopper) moves them to `containers/<name>/layer.*`. The
//! next start offers them back as `elfo-restore-<id>.*`.

use crate::image::Node;
use crate::{containers, files, image, status, tar};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Generated at every start; restoring an old copy would show stale addresses.
const GENERATED: [&str; 3] = ["/etc/hosts", "/etc/resolv.conf", "/etc/hostname"];

static TMPFS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static LAST: Mutex<Option<u64>> = Mutex::new(None);

/// The `tmpfs` mounts: Docker does not keep their content.
pub fn set_tmpfs(paths: &[String]) {
    *TMPFS.lock().expect("layer mutex poisoned") = paths
        .iter()
        .map(|p| p.trim_end_matches('/').to_string())
        .collect();
}

fn skipped(path: &str) -> bool {
    GENERATED.contains(&path)
        || TMPFS.lock().expect("layer mutex poisoned").iter().any(|t| {
            path == t
                || path
                    .strip_prefix(t.as_str())
                    .is_some_and(|r| r.starts_with('/'))
        })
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

/// The container writes its layer (called inside the container).
pub fn save() -> bool {
    let Some(id) = status::current_id() else {
        return false;
    };
    let dir = status::ctl_dir();
    let (list, nodes) = files::export_changes(&skipped);
    let layer = image::layer_of(&nodes);
    // The list goes last: it is what tells a reader that the layer is complete.
    write_atomic(&stash(&dir, id, "layer", "tar"), &layer)
        && write_atomic(
            &stash(&dir, id, "layer", "changes"),
            changes_text(&list).as_bytes(),
        )
}

/// Every few seconds, inside the container: saves the layer if it changed since the last time.
pub fn autosave() {
    if status::current_id().is_none() {
        return;
    }
    let sig = files::changes_signature(&skipped);
    let mut last = LAST.lock().expect("layer mutex poisoned");
    if *last != Some(sig) && save() {
        *last = Some(sig);
    }
}

/// Moves what the container saved into its record (by whoever outlives it).
pub fn collect(id: u32) {
    let (Some(name), Some(ctl)) = (status::get(id, "name"), status::get(id, "ctl_dir")) else {
        return;
    };
    let ctl = PathBuf::from(ctl);
    let keep =
        containers::exists(&name) && containers::spec(&name).get("rm").is_none_or(|r| r != "1");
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
}

/// Before a container starts: leaves its saved layer where it will look for it.
pub fn offer(id: u32) {
    let (Some(name), Some(ctl)) = (status::get(id, "name"), status::get(id, "ctl_dir")) else {
        return;
    };
    let src = containers::dir(&name);
    let ctl = PathBuf::from(ctl);
    for ext in ["tar", "changes"] {
        let from = src.join(format!("layer.{ext}"));
        if from.is_file() {
            let _ = std::fs::copy(&from, stash(&ctl, id, "restore", ext));
        }
    }
}

type Saved = (Vec<(char, String)>, BTreeMap<String, Node>);

/// Reads a saved layer: the list of changes and the nodes of the added and changed entries.
pub fn read(tar_path: &Path, changes_path: &Path) -> Option<Saved> {
    let list = parse_changes(&std::fs::read_to_string(changes_path).ok()?);
    let items = tar::read(&std::fs::read(tar_path).ok()?).ok()?;
    let mut nodes = BTreeMap::new();
    image::apply_layer(&items, &mut nodes).ok()?;
    Some((list, nodes))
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
    if let Some((list, nodes)) = read(&t, &c) {
        files::import_changes(&list, &nodes);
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
    if let Some((list, nodes)) = read(&layer, &list_file) {
        files::import_changes(&list, &nodes);
    } else if !state.contains_key("started") {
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
        let (list, nodes) = files::export_changes(&skipped);
        write_atomic(&layer, &image::layer_of(&nodes));
        write_atomic(&list_file, changes_text(&list).as_bytes());
    }
    Ok((code, out, err))
}

/// A running container is asked to save its layer now (before it is stopped by force), and the
/// answer is collected. Waits a few seconds at most.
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
    let limit = Instant::now() + Duration::from_secs(3);
    while Instant::now() < limit && !base.with_extension("exit").is_file() {
        std::thread::sleep(Duration::from_millis(20));
    }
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
