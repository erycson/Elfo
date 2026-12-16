//! The build cache: what each step changed, under a key made of everything it started from.
//! An entry is a layer with whiteouts, `<key>.tar`, in `ELFO_HOME\buildcache`; [`remote`]
//! carries them elsewhere.

mod actions;
pub mod buildkit;
mod cloud;
pub mod records;
pub mod remote;

use crate::image::{self, Node};
use crate::{sha256, store};
use std::collections::BTreeMap;
use std::os::windows::fs::FileTimesExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

type Nodes = BTreeMap<String, Node>;

pub fn dir() -> PathBuf {
    store::home().join("buildcache")
}

/// A key out of several texts; their lengths keep `["ab", "c"]` apart from `["a", "bc"]`.
pub fn key(parts: &[&str]) -> String {
    let mut all = Vec::new();
    for p in parts {
        all.extend_from_slice(&(p.len() as u64).to_le_bytes());
        all.extend_from_slice(p.as_bytes());
    }
    sha256::hex(&all)
}

/// What turns `before` into `after`: the new and changed entries, and a whiteout for each
/// removed one.
pub fn diff(before: &Nodes, after: &Nodes) -> Vec<Node> {
    let mut out = Vec::new();
    let mut gone: Option<String> = None;
    for path in before.keys() {
        if after.contains_key(path) {
            continue;
        }
        // Below a folder already removed there is nothing left to say.
        if gone.as_ref().is_some_and(|g| path.starts_with(g.as_str())) {
            continue;
        }
        gone = Some(format!("{path}/"));
        let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
        out.push(Node {
            path: format!("{parent}/.wh.{name}"),
            mode: crate::files::S_IFREG,
            uid: 0,
            gid: 0,
            data: Vec::new().into(),
        });
    }
    out.extend(
        after
            .iter()
            .filter(|(path, n)| before.get(*path) != Some(n))
            .map(|(_, n)| n.clone()),
    );
    out
}

/// The content of a set of entries.
pub fn digest(nodes: &[Node]) -> String {
    let parts: Vec<String> = nodes
        .iter()
        .map(|n| {
            format!(
                "{} {} {} {} {}",
                n.path,
                n.mode,
                n.uid,
                n.gid,
                sha256::hex(&n.data)
            )
        })
        .collect();
    key(&parts.iter().map(String::as_str).collect::<Vec<_>>())
}

fn touch(path: &Path) {
    if let Ok(f) = std::fs::File::options().write(true).open(path) {
        let _ = f.set_modified(SystemTime::now());
    }
}

/// The layer kept under `key`.
pub fn get(key: &str) -> Option<Vec<u8>> {
    let local = dir().join(format!("{key}.tar"));
    let data = std::fs::read(&local).ok()?;
    touch(&local);
    Some(data)
}

pub fn has(key: &str) -> bool {
    dir().join(format!("{key}.tar")).is_file()
}

/// Written under another name first: a build running at the same time never reads half of it.
fn write(folder: &Path, name: &str, data: &[u8]) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("{}: {e}", folder.display());
    std::fs::create_dir_all(folder).map_err(failed)?;
    let part = folder.join(format!("{name}.{}", std::process::id()));
    std::fs::write(&part, data).map_err(failed)?;
    std::fs::rename(&part, folder.join(name)).map_err(|e| {
        let _ = std::fs::remove_file(&part);
        failed(e)
    })
}

pub fn put(key: &str, layer: &[u8]) -> Result<(), String> {
    let name = format!("{key}.tar");
    write(&dir(), &name, layer)?;
    // The creation time of the file is when the step ran. NTFS may hand a file the one of the
    // file it replaced (tunneling), so it is set.
    let now = SystemTime::now();
    let times = std::fs::FileTimes::new().set_modified(now).set_created(now);
    std::fs::File::options()
        .write(true)
        .open(dir().join(name))
        .and_then(|f| f.set_times(times))
        .map_err(|e| format!("{}: {e}", dir().display()))
}

/// When the entry under `key` was made, in seconds since 1970: the time of its step in the
/// images built from it.
pub fn created(key: &str) -> Option<u64> {
    let meta = std::fs::metadata(dir().join(format!("{key}.tar"))).ok()?;
    let at = meta.created().ok()?;
    Some(at.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs())
}

pub fn layer(diff: &[Node]) -> Vec<u8> {
    image::layer_of(diff)
}

/// `(path, size, last use)` of every entry.
pub fn entries() -> Vec<(PathBuf, u64, SystemTime)> {
    let Ok(list) = std::fs::read_dir(dir()) else {
        return Vec::new();
    };
    list.filter_map(Result::ok)
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            let used = meta.modified().ok()?;
            meta.is_file().then(|| (e.path(), meta.len(), used))
        })
        .collect()
}

/// `(id, type, description)` of an entry, as `docker buildx du` shows it.
pub fn record(path: &Path) -> (String, &'static str, &'static str) {
    let id = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    if id.starts_with("mount-") {
        (id, "exec.cachemount", "cache mount of a RUN")
    } else {
        (id, "regular", "layer of a build step")
    }
}

/// Whether an entry passes the `--filter`s of `du` and `prune`: any of the filters, each a list
/// of conditions that must all hold (`id=`, `type==`, `description~=`, `!=`).
pub fn matches(path: &Path, filters: &[String]) -> bool {
    let (id, kind, description) = record(path);
    let holds = |condition: &str| {
        let Some(at) = condition.find(['=', '!', '~']) else {
            // `inuse`, `shared`, `mutable`: nothing kept here is any of them.
            return false;
        };
        let (field, rest) = condition.split_at(at);
        let value = rest.trim_start_matches(['=', '!', '~']);
        let value = value.trim_matches('"');
        let have = match field {
            "id" => id.as_str(),
            "type" => kind,
            "description" => description,
            _ => return false,
        };
        match &rest[..rest.len().min(2)] {
            "!=" => have != value,
            "~=" => have.contains(value),
            _ => have == value,
        }
    };
    // `buildx du` sends an empty filter when it was given none.
    let mut given = filters.iter().filter(|f| !f.is_empty()).peekable();
    given.peek().is_none() || given.any(|f| f.split(',').all(holds))
}

/// Removes the entries unused for `idle`, the least recently used first, until what is left fits
/// in `keep` bytes. Returns how many and how much went.
pub fn prune(idle: Duration, keep: u64) -> (usize, u64) {
    prune_matching(idle, keep, &[])
}

/// [`prune`], of the entries that pass `filters` only.
pub fn prune_matching(idle: Duration, keep: u64, filters: &[String]) -> (usize, u64) {
    let mut all = entries();
    all.sort_by_key(|e| e.2);
    let mut total: u64 = all.iter().map(|e| e.1).sum();
    let (mut count, mut bytes) = (0, 0);
    for (path, size, used) in all {
        if total <= keep || used.elapsed().is_ok_and(|age| age < idle) || !matches(&path, filters) {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= size;
            count += 1;
            bytes += size;
        }
    }
    (count, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::{S_IFDIR, S_IFREG};

    #[test]
    fn filters_of_du_and_prune() {
        let is = |file: &str, filters: &[&str]| {
            let filters: Vec<String> = filters.iter().map(|f| f.to_string()).collect();
            matches(Path::new(file), &filters)
        };
        assert!(is("abc.tar", &[]));
        assert!(is("abc.tar", &[""]));
        assert!(is("abc.tar", &["id==abc", "type==exec.cachemount"]));
        assert!(is("mount-1.tar", &["type=exec.cachemount"]));
        assert!(is("abc.tar", &["type!=exec.cachemount,id~=b"]));
        assert!(!is("abc.tar", &["type==regular,id==abd"]));
        assert!(!is("abc.tar", &["inuse"]));
    }

    fn node(path: &str, mode: u32, data: &str) -> (String, Node) {
        let n = Node {
            path: path.to_string(),
            mode,
            uid: 0,
            gid: 0,
            data: data.as_bytes().to_vec().into(),
        };
        (path.to_string(), n)
    }

    #[test]
    fn a_diff_applied_gives_the_new_state() {
        let before: Nodes = [
            node("/d", S_IFDIR | 0o755, ""),
            node("/d/a", S_IFREG | 0o644, "1"),
            node("/d-e", S_IFREG | 0o644, "2"),
            node("/x", S_IFDIR | 0o755, ""),
            node("/x/y", S_IFREG | 0o644, "3"),
        ]
        .into();
        let after: Nodes = [
            node("/d", S_IFDIR | 0o700, ""),
            node("/d-e", S_IFREG | 0o644, "2"),
            node("/n", S_IFREG | 0o644, "4"),
        ]
        .into();
        let d = diff(&before, &after);
        let items = crate::tar::read(&layer(&d)).expect("tar");
        let mut got = before.clone();
        image::apply_layer(&items, &mut got).expect("apply");
        assert_eq!(got, after);
    }

    #[test]
    fn keys_do_not_join_their_parts() {
        assert_ne!(key(&["ab", "c"]), key(&["a", "bc"]));
    }
}
