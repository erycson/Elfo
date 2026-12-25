//! Local store of images and named volumes, in `ELFO_HOME` (default `%USERPROFILE%\.elfo`).
//! An image is the OCI/`docker save` tar kept under each of its names (`name:tag`).

use std::fs;
use std::path::{Path, PathBuf};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

pub fn home() -> PathBuf {
    if let Some(h) = std::env::var_os("ELFO_HOME") {
        return PathBuf::from(h);
    }
    let base = std::env::var_os("USERPROFILE").unwrap_or_else(|| ".".into());
    PathBuf::from(base).join(".elfo")
}

/// The name as Docker shows it: without the parts that mean Docker Hub.
fn familiar(name: &str) -> &str {
    for hub in ["docker.io/", "index.docker.io/"] {
        if let Some(rest) = name.strip_prefix(hub) {
            return rest.strip_prefix("library/").unwrap_or(rest);
        }
    }
    name
}

/// `name` without a tag becomes `name:latest`; `docker.io/library/name` is `name`.
pub fn name_full(name: &str) -> String {
    let name = familiar(name);
    let last = name.rsplit('/').next().unwrap_or(name);
    if last.contains(':') || name.contains('@') {
        name.to_string()
    } else {
        format!("{name}:latest")
    }
}

fn file_safe(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '+'
            }
        })
        .collect()
}

pub fn image_path(name: &str) -> PathBuf {
    home()
        .join("images")
        .join(format!("{}.tar", file_safe(&name_full(name))))
}

/// The image stored under that name, if any.
pub fn find_image(name: &str) -> Option<PathBuf> {
    Some(image_path(name)).filter(|p| p.is_file())
}

/// The name an image with no name (Docker's `<none>`) is kept under: its ID.
pub fn untagged(id: &str) -> String {
    format!("sha256:{}", id.trim_start_matches("sha256:"))
}

pub fn is_untagged(name: &str) -> bool {
    name.starts_with("sha256:")
}

/// What is stored beside the tar of an image.
const BESIDE: [&str; 7] = [
    "name", "meta", "digest", "flat", "scans", "scans2", "scans3",
];

/// Deletes the image kept under `name`.
pub fn remove(name: &str) -> Result<(), String> {
    let p = image_path(name);
    for x in BESIDE {
        let _ = fs::remove_file(p.with_extension(x));
    }
    fs::remove_file(&p).map_err(|e| format!("{}: {e}", p.display()))
}

/// The stored names of the image `id`.
fn names_of(id: &str) -> Vec<String> {
    let same = |n: &String| crate::images::meta(n).is_ok_and(|m| m.id == id);
    list()
        .unwrap_or_default()
        .into_iter()
        .filter(same)
        .collect()
}

/// As in Docker, an image that loses its last name to another one stays, with no name.
fn orphan(name: &str, new: &str) {
    let Ok(old) = crate::images::meta(name) else {
        return;
    };
    if old.id == new || names_of(&old.id).iter().any(|n| n != name) {
        return;
    }
    let (from, to) = (image_path(name), image_path(&untagged(&old.id)));
    if fs::rename(&from, &to).is_ok() {
        for x in ["meta", "digest"] {
            let _ = fs::rename(from.with_extension(x), to.with_extension(x));
        }
        let _ = fs::write(to.with_extension("name"), untagged(&old.id));
    }
}

/// Stores the bytes of an image tar under a name.
pub fn keep(name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let full = name_full(name);
    let p = image_path(&full);
    fs::create_dir_all(p.parent().expect("parent folder"))
        .map_err(|e| format!("{}: {e}", p.display()))?;
    let id = crate::image::id_of(bytes)?;
    if is_untagged(&full) {
        // An image that has a name needs no entry without one.
        if let Some(known) = names_of(&id).first() {
            return Ok(image_path(known));
        }
    } else {
        orphan(&full, &id);
    }
    // What the registry said of the image this name had before is not true of this one.
    let _ = fs::remove_file(p.with_extension("digest"));
    fs::write(&p, bytes).map_err(|e| format!("{}: {e}", p.display()))?;
    fs::write(p.with_extension("name"), &full).map_err(|e| e.to_string())?;
    if !is_untagged(&full) && image_path(&untagged(&id)).is_file() {
        let _ = remove(&untagged(&id));
    }
    Ok(p)
}

/// Names the tar itself carries: `RepoTags` of `docker save`, or else the names annotated in
/// the `index.json` of an OCI layout.
pub fn tar_names(bytes: &[u8]) -> Result<Vec<String>, String> {
    let items = crate::tar::read(bytes).map_err(|e| format!("not an image ({e})"))?;
    let json = |name: &str| {
        items
            .iter()
            .find(|i| i.path.trim_start_matches("./") == name)
            .and_then(|i| serde_json::from_slice::<serde_json::Value>(&i.data).ok())
            .unwrap_or_default()
    };
    let manifest = json("manifest.json");
    let mut names: Vec<String> = manifest
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|m| m["RepoTags"].as_array().into_iter().flatten())
        .filter_map(|t| t.as_str().map(str::to_string))
        .collect();
    if names.is_empty() {
        let index = json("index.json");
        names = index["manifests"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| {
                let at = |key: &str| m["annotations"][key].as_str();
                at("io.containerd.image.name").or_else(|| at("org.opencontainers.image.ref.name"))
            })
            .map(str::to_string)
            .collect();
    }
    names.dedup();
    Ok(names)
}

/// `load <tar> [-t name]`: copies the image into the store. Returns the names written.
pub fn load(tar: &Path, name: Option<&str>) -> Result<Vec<String>, String> {
    let bytes = fs::read(tar).map_err(|e| format!("{}: {e}", tar.display()))?;
    // `docker save a b c`: each image is stored by itself, under its own names.
    if let Some(images) = crate::image::split(&bytes)? {
        if name.is_some() {
            return Err("-t names one image, and this archive holds several".to_string());
        }
        let mut names = Vec::new();
        for (tags, one) in images {
            crate::image::read_bytes(&one)?;
            let mut tags: Vec<String> = tags.iter().map(|t| name_full(t)).collect();
            if tags.is_empty() {
                tags.push(untagged(&crate::image::id_of(&one)?));
            }
            for full in tags {
                keep(&full, &one)?;
                names.push(full);
            }
        }
        return Ok(names);
    }
    // Check it really is an image before storing.
    crate::image::read_bytes(&bytes)?;
    let mut names = match name {
        Some(n) => vec![n.to_string()],
        None => tar_names(&bytes)?,
    };
    if names.is_empty() {
        names.push(untagged(&crate::image::id_of(&bytes)?));
    }
    names.iter_mut().for_each(|n| *n = name_full(n));
    for n in &names {
        keep(n, &bytes)?;
    }
    Ok(names)
}

/// Names of the images in the store.
pub fn list() -> Result<Vec<String>, String> {
    let mut v = Vec::new();
    let Ok(rd) = fs::read_dir(home().join("images")) else {
        return Ok(v);
    };
    for e in rd.filter_map(Result::ok) {
        if e.path().extension().is_some_and(|x| x == "name")
            && let Ok(n) = fs::read_to_string(e.path())
        {
            v.push(n);
        }
    }
    v.sort();
    Ok(v)
}

/// Makes names in the folder (and in those created under it) case sensitive: a volume is ext4 in
/// Docker. NTFS only takes it on an empty folder; elsewhere the names stay as Windows has them.
pub fn case_sensitive(dir: &Path) {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_CASE_SENSITIVE_INFORMATION: u32 = 71;
    let Ok(f) = fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)
    else {
        return;
    };
    let mut flags = 1u32;
    // SAFETY: an open folder; FILE_CASE_SENSITIVE_INFORMATION is one ULONG.
    unsafe {
        let mut status: IO_STATUS_BLOCK = std::mem::zeroed();
        crate::files::cache::NtSetInformationFile(
            f.as_raw_handle() as _,
            &mut status,
            (&raw mut flags).cast(),
            4,
            FILE_CASE_SENSITIVE_INFORMATION,
        )
    };
}

/// Folder of a named volume (created the first time).
pub fn volume(name: &str) -> Result<PathBuf, String> {
    if name.is_empty() || name.contains(['/', '\\', ':']) || name.starts_with('.') {
        return Err(format!("invalid volume name: {name}"));
    }
    let p = home().join("volumes").join(name);
    // The AppContainer child only recomputes the path: the parent creates the folder.
    if !crate::sandbox::is_child() {
        fs::create_dir_all(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        case_sensitive(&p);
    }
    Ok(p)
}

/// Folder of the anonymous volume of the container `ELFO_NAME` at the guest path `guest` (`-v /data`,
/// `VOLUME /data`). As in Docker it is an ordinary volume with a 64-hex name, listed by `volume ls`;
/// it outlives the container unless `rm -v` (or `--rm`) removes it. The container's record lists
/// its anonymous volumes (`anon-volumes`).
pub fn anonymous(guest: &str) -> Result<PathBuf, String> {
    let name = std::env::var("ELFO_NAME")
        .map_err(|_| format!("volume {guest}: an anonymous volume needs a named container"))?;
    let volume = crate::sha256::hex(format!("{name} {guest}").as_bytes());
    // Only the path: the folder is created when the volume is mounted.
    let path = home().join("volumes").join(&volume);
    // Without the sandbox this process owns the record; in the sandbox the broker notes it.
    crate::containers::note_anonymous(&name, &volume);
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_get_latest() {
        assert_eq!(name_full("app"), "app:latest");
        assert_eq!(name_full("app:2"), "app:2");
        assert_eq!(name_full("localhost:5000/app"), "localhost:5000/app:latest");
        assert_eq!(name_full("a/b@sha256:ff"), "a/b@sha256:ff");
    }

    #[test]
    fn volume_rejects_path() {
        assert!(volume("../x").is_err());
        assert!(volume("").is_err());
    }
}
