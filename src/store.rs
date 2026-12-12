//! Local store of images and named volumes, in `ELFO_HOME` (default `%USERPROFILE%\.elfo`).
//! An image is the OCI/`docker save` tar kept under each of its names (`name:tag`).

use std::fs;
use std::path::{Path, PathBuf};

pub fn home() -> PathBuf {
    if let Some(h) = std::env::var_os("ELFO_HOME") {
        return PathBuf::from(h);
    }
    let base = std::env::var_os("USERPROFILE").unwrap_or_else(|| ".".into());
    PathBuf::from(base).join(".elfo")
}

/// `name` without a tag becomes `name:latest`.
pub fn name_full(name: &str) -> String {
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

/// Stores the bytes of an image tar under a name.
pub fn keep(name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let p = image_path(name);
    fs::create_dir_all(p.parent().expect("parent folder"))
        .map_err(|e| format!("{}: {e}", p.display()))?;
    fs::write(&p, bytes).map_err(|e| format!("{}: {e}", p.display()))?;
    fs::write(p.with_extension("name"), name_full(name)).map_err(|e| e.to_string())?;
    Ok(p)
}

/// Names the tar itself carries: `RepoTags` from `docker save` and the OCI `ref.name` annotation.
pub fn tar_names(bytes: &[u8]) -> Result<Vec<String>, String> {
    let items = crate::tar::read(bytes).map_err(|e| format!("not an image ({e})"))?;
    let mut names = Vec::new();
    for i in &items {
        let c = i.path.trim_start_matches("./");
        if c == "manifest.json"
            && let Ok(j) = serde_json::from_slice::<serde_json::Value>(&i.data)
        {
            for m in j.as_array().into_iter().flatten() {
                for t in m["RepoTags"].as_array().into_iter().flatten() {
                    names.extend(t.as_str().map(str::to_string));
                }
            }
        }
        if c == "index.json"
            && let Ok(j) = serde_json::from_slice::<serde_json::Value>(&i.data)
        {
            for m in j["manifests"].as_array().into_iter().flatten() {
                if let Some(n) = m["annotations"]["org.opencontainers.image.ref.name"].as_str() {
                    names.push(n.to_string());
                }
            }
        }
    }
    Ok(names)
}

/// `load <tar> [-t name]`: copies the image into the store. Returns the names written.
pub fn load(tar: &Path, name: Option<&str>) -> Result<Vec<String>, String> {
    let bytes = fs::read(tar).map_err(|e| format!("{}: {e}", tar.display()))?;
    // Check it really is an image before storing.
    crate::image::read_bytes(&bytes)?;
    let mut names = match name {
        Some(n) => vec![n.to_string()],
        None => tar_names(&bytes)?,
    };
    if names.is_empty() {
        return Err("the image carries no name: use load <tar> -t name[:tag]".to_string());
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

/// Folder of a named volume (created the first time).
pub fn volume(name: &str) -> Result<PathBuf, String> {
    if name.is_empty() || name.contains(['/', '\\', ':']) || name.starts_with('.') {
        return Err(format!("invalid volume name: {name}"));
    }
    let p = home().join("volumes").join(name);
    // The AppContainer child only recomputes the path: the parent creates the folder.
    if !crate::sandbox::is_child() {
        fs::create_dir_all(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    Ok(p)
}

/// Folder of the anonymous volume of the container `ELFO_NAME` at the guest path `guest` (`-v /data`,
/// `VOLUME /data`). It lives with the container record and goes away with it.
pub fn anonymous(guest: &str) -> Result<PathBuf, String> {
    let name = std::env::var("ELFO_NAME")
        .map_err(|_| format!("volume {guest}: an anonymous volume needs a named container"))?;
    let hash = guest.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, c| {
        (h ^ u64::from(c)).wrapping_mul(0x0100_0000_01b3)
    });
    // Only the path: the folder is created when the volume is mounted.
    Ok(crate::containers::dir(&name)
        .join("anon")
        .join(format!("{hash:016x}")))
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
