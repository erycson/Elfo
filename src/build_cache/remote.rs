//! `--cache-from` / `--cache-to`: the entries of the build cache carried by a registry, by a
//! folder in the OCI image layout or by the image itself (`inline`). What travels is an OCI
//! image manifest with one layer per entry, its key in an annotation.

use super::cloud;
use crate::{registry, sha256};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::Path;

pub const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const CONFIG: &str = "application/vnd.elfo.cache.config.v1+json";
const LAYER: &str = "application/vnd.oci.image.layer.v1.tar+gzip";
const KEY: &str = "dev.elfo.cache.key";
/// The field of an image's config where `inline` cache lives: key to the layer's diff id.
pub const INLINE: &str = "dev.elfo.cache";

/// Blobs by digest.
pub type Blobs = Vec<(String, Vec<u8>)>;

/// One `--cache-from` or `--cache-to` value.
pub struct Spec {
    pub kind: String,
    attrs: BTreeMap<String, String>,
}

impl Spec {
    /// `type=…,key=value`; a text without `=` is the reference of a registry.
    pub fn parse(text: &str) -> Spec {
        let mut attrs: BTreeMap<String, String> = text
            .split(',')
            .map(|part| match part.split_once('=') {
                Some((k, v)) => (k.to_string(), v.to_string()),
                None => ("ref".to_string(), part.to_string()),
            })
            .collect();
        let kind = attrs.remove("type").unwrap_or_else(|| "registry".into());
        Spec { kind, attrs }
    }

    pub fn get(&self, name: &str) -> &str {
        self.attrs.get(name).map_or("", String::as_str)
    }

    /// `mode=max`: every step, not only those whose layer is in the image.
    pub fn all_steps(&self) -> bool {
        self.get("mode") == "max"
    }

    pub fn ignores_errors(&self) -> bool {
        self.get("ignore-error") == "true"
    }

    pub(super) fn folder(&self, names: [&str; 2]) -> Result<&Path, String> {
        names
            .iter()
            .map(|n| self.get(n))
            .find(|v| !v.is_empty())
            .map(Path::new)
            .ok_or_else(|| format!("type=local cache needs {}=<folder>", names[0]))
    }

    pub(super) fn reference(&self) -> Result<&str, String> {
        Some(self.get("ref"))
            .filter(|r| !r.is_empty())
            .ok_or_else(|| "type=registry cache needs ref=<name>".to_string())
    }
}

pub(super) fn gzip(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    e.write_all(data).map_err(|e| e.to_string())?;
    e.finish().map_err(|e| e.to_string())
}

fn gunzip(data: &[u8]) -> Result<Vec<u8>, String> {
    if !data.starts_with(&[0x1f, 0x8b]) {
        return Ok(data.to_vec());
    }
    let mut out = Vec::new();
    flate2::read::MultiGzDecoder::new(data)
        .read_to_end(&mut out)
        .map_err(|e| format!("cache layer: {e}"))?;
    Ok(out)
}

fn descriptor(kind: &str, data: &[u8]) -> (String, Value) {
    let digest = format!("sha256:{}", sha256::hex(data));
    let d = json!({"mediaType": kind, "digest": digest, "size": data.len()});
    (digest, d)
}

/// The manifest and the blobs that carry these entries.
fn pack(entries: &[(String, Vec<u8>)]) -> Result<(Vec<u8>, Blobs), String> {
    let config = b"{}".to_vec();
    let (digest, config_of) = descriptor(CONFIG, &config);
    let mut blobs = vec![(digest, config)];
    let mut layers = Vec::new();
    for (key, layer) in entries {
        let packed = gzip(layer)?;
        let (digest, mut d) = descriptor(LAYER, &packed);
        d["annotations"] = json!({KEY: key});
        layers.push(d);
        blobs.push((digest, packed));
    }
    let manifest = json!({
        "schemaVersion": 2,
        "mediaType": MANIFEST,
        "config": config_of,
        "layers": layers,
    });
    Ok((manifest.to_string().into_bytes(), blobs))
}

/// The media type of BuildKit's cache config: what marks a manifest as one of its caches.
const BUILDKIT_CONFIG: &str = "application/vnd.buildkit.cacheconfig.v0";

/// Whether `data` is a cache BuildKit wrote: an image manifest or an index naming a cache
/// config, or the config itself, as the object stores keep it.
fn is_buildkit(data: &[u8]) -> bool {
    let Ok(v) = serde_json::from_slice::<Value>(data) else {
        return false;
    };
    let is_config = |d: &Value| d["mediaType"] == BUILDKIT_CONFIG;
    is_config(&v["config"])
        || v["manifests"]
            .as_array()
            .is_some_and(|m| m.iter().any(is_config))
        || (v["schemaVersion"].is_null() && v["records"].is_array())
}

/// Elfo's format replaces only Elfo's: a BuildKit cache under the same name is left alone.
fn refuse_foreign(at: &str, there: Option<Vec<u8>>) -> Result<(), String> {
    match there {
        Some(data) if is_buildkit(&data) => Err(format!(
            "{at} holds a BuildKit cache, which would be lost: use another name"
        )),
        _ => Ok(()),
    }
}

/// Keeps the entries of a manifest the local cache does not have; `blob` reads by digest.
/// An image with `inline` cache names its layers in the config.
/// A blob of a cache, which is what its digest says: a store or a folder may hold anything.
fn fetch(
    blob: &mut dyn FnMut(&str) -> Result<Vec<u8>, String>,
    digest: &str,
) -> Result<Vec<u8>, String> {
    let hex = digest
        .strip_prefix("sha256:")
        .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| format!("cache: unexpected digest {digest}"))?;
    let data = blob(digest)?;
    if sha256::hex(&data) != hex.to_ascii_lowercase() {
        return Err(format!("cache: blob {digest} does not match its digest"));
    }
    Ok(data)
}

fn keep(
    manifest: &Value,
    blob: &mut dyn FnMut(&str) -> Result<Vec<u8>, String>,
) -> Result<usize, String> {
    let layers = manifest["layers"].as_array().cloned().unwrap_or_default();
    let digest = |v: &Value| v["digest"].as_str().unwrap_or_default().to_string();
    let mut wanted: Vec<(String, String)> = layers
        .iter()
        .filter_map(|l| Some((l["annotations"][KEY].as_str()?.to_string(), digest(l))))
        .collect();
    if wanted.is_empty() {
        let config: Value = serde_json::from_slice(&fetch(blob, &digest(&manifest["config"]))?)
            .map_err(|e| format!("cache: {e}"))?;
        let diffs = config["rootfs"]["diff_ids"].as_array();
        for (key, diff) in config[INLINE].as_object().into_iter().flatten() {
            let at = diffs.and_then(|d| d.iter().position(|x| x == diff));
            if let Some(layer) = at.and_then(|i| layers.get(i)) {
                wanted.push((key.clone(), digest(layer)));
            }
        }
    }
    let mut kept = 0;
    for (key, digest) in wanted {
        // The key names a file of the cache folder.
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if !super::has(&key) {
            super::put(&key, &gunzip(&fetch(blob, &digest)?)?)?;
        }
        kept += 1;
    }
    Ok(kept)
}

pub(super) fn blob_file(folder: &Path, digest: &str) -> Result<std::path::PathBuf, String> {
    let hex = digest
        .strip_prefix("sha256:")
        .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| format!("cache: unexpected digest {digest}"))?;
    Ok(folder.join("blobs").join("sha256").join(hex))
}

fn read_index(folder: &Path) -> Result<Vec<Value>, String> {
    let path = folder.join("index.json");
    let text = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let index: Value =
        serde_json::from_slice(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(index["manifests"].as_array().cloned().unwrap_or_default())
}

const TAG: &str = "org.opencontainers.image.ref.name";

/// The manifest a layout has under `tag`, if any.
pub(super) fn tagged(folder: &Path, tag: &str) -> Result<Option<Vec<u8>>, String> {
    if !folder.join("index.json").is_file() {
        return Ok(None);
    }
    let digest = read_index(folder)?
        .iter()
        .find(|m| m["annotations"][TAG] == tag)
        .and_then(|m| m["digest"].as_str().map(str::to_string));
    let Some(digest) = digest else {
        return Ok(None);
    };
    Ok(std::fs::read(blob_file(folder, &digest)?).ok())
}

/// Writes a manifest and its blobs as an OCI image layout, under `tag`.
pub(super) fn write_layout(
    folder: &Path,
    tag: &str,
    manifest: &[u8],
    blobs: &[(String, Vec<u8>)],
) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("{}: {e}", folder.display());
    std::fs::create_dir_all(folder.join("blobs").join("sha256")).map_err(failed)?;
    let (digest, mut d) = descriptor(MANIFEST, manifest);
    for (digest, data) in blobs.iter().chain([&(digest, manifest.to_vec())]) {
        let file = blob_file(folder, digest)?;
        if !file.is_file() {
            super::write(
                file.parent().unwrap_or(folder),
                &file.file_name().unwrap_or_default().to_string_lossy(),
                data,
            )?;
        }
    }
    d["annotations"] = json!({TAG: tag});
    let mut all = read_index(folder).unwrap_or_default();
    all.retain(|m| m["annotations"][TAG] != tag);
    all.push(d);
    let index = json!({"schemaVersion": 2, "manifests": all}).to_string();
    super::write(folder, "index.json", index.as_bytes())?;
    super::write(folder, "oci-layout", b"{\"imageLayoutVersion\":\"1.0.0\"}")
}

/// Writes `digest` (a manifest) and what it names as a layout at `folder`, read by `blob`.
pub fn fetch_layout(
    folder: &Path,
    digest: &str,
    blob: &mut dyn FnMut(&str) -> Result<Vec<u8>, String>,
) -> Result<(), String> {
    let manifest = blob(digest)?;
    let parsed: Value = serde_json::from_slice(&manifest).map_err(|e| format!("cache: {e}"))?;
    let mut blobs = Vec::new();
    let layers = parsed["layers"].as_array().into_iter().flatten();
    for d in layers.chain([&parsed["config"]]) {
        let digest = d["digest"].as_str().ok_or("cache: blob without digest")?;
        blobs.push((digest.to_string(), blob(digest)?));
    }
    write_layout(folder, "latest", &manifest, &blobs)
}

/// The descriptor of the `latest` manifest of a layout, and every blob it names (itself last).
pub fn layout_blobs(folder: &Path) -> Result<(String, Blobs), String> {
    let mut descriptor = read_index(folder)?
        .into_iter()
        .find(|m| m["annotations"][TAG] == "latest")
        .ok_or("no cache was written")?;
    descriptor.as_object_mut().map(|d| d.remove("annotations"));
    let read = |d: &Value| {
        let digest = d["digest"].as_str().unwrap_or_default();
        let file = blob_file(folder, digest)?;
        let data = std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        Ok::<_, String>((digest.to_string(), data))
    };
    let manifest = read(&descriptor)?;
    let parsed: Value = serde_json::from_slice(&manifest.1).map_err(|e| format!("cache: {e}"))?;
    let layers = parsed["layers"].as_array().into_iter().flatten();
    let mut blobs = layers
        .chain([&parsed["config"]])
        .map(read)
        .collect::<Result<Vec<_>, _>>()?;
    blobs.push(manifest);
    Ok((descriptor.to_string(), blobs))
}

/// The object stores: the manifest under its name, the blobs by their digest.
fn import_store(store: &dyn cloud::Store) -> Result<usize, String> {
    let name = store.manifest();
    let manifest = store.get(&name)?.ok_or(format!("no cache at {name}"))?;
    let manifest = serde_json::from_slice(&manifest).map_err(|e| format!("cache: {e}"))?;
    keep(&manifest, &mut |d| {
        store
            .get(&object(d))?
            .ok_or_else(|| format!("cache: blob {d} is gone"))
    })
}

fn export_store(store: &dyn cloud::Store, entries: &[(String, Vec<u8>)]) -> Result<(), String> {
    let name = store.manifest();
    refuse_foreign(&name, store.get(&name)?)?;
    let (manifest, blobs) = pack(entries)?;
    for (digest, data) in &blobs {
        let at = object(digest);
        if !store.has(&at)? {
            store.put(&at, data)?;
        }
    }
    store.put(&store.manifest(), &manifest)
}

fn object(digest: &str) -> String {
    format!("blobs/{}", digest.trim_start_matches("sha256:"))
}

/// Brings the entries of `spec` into the local cache. Returns how many it names.
pub fn import(spec: &Spec) -> Result<usize, String> {
    if let Some(store) = cloud::open(spec) {
        return import_store(store?.as_ref());
    }
    match spec.kind.as_str() {
        "registry" => {
            let mut remote = registry::Repository::open(spec.reference()?, "pull")?;
            let manifest = remote.manifest()?;
            keep(&manifest, &mut |d| remote.blob(d))
        }
        "local" => {
            let folder = spec.folder(["src", "source"])?;
            let digest = match spec.get("digest") {
                "" => {
                    let tag = Some(spec.get("tag")).filter(|t| !t.is_empty());
                    read_index(folder)?
                        .iter()
                        .find(|m| m["annotations"][TAG] == tag.unwrap_or("latest"))
                        .and_then(|m| m["digest"].as_str().map(str::to_string))
                        .ok_or("no cache of that tag in index.json")?
                }
                digest => digest.to_string(),
            };
            let mut blob = |d: &str| {
                let file = blob_file(folder, d)?;
                std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))
            };
            let manifest =
                serde_json::from_slice(&blob(&digest)?).map_err(|e| format!("cache: {e}"))?;
            keep(&manifest, &mut blob)
        }
        // An image carries it: `--cache-from` names the image as a registry reference.
        "inline" => Ok(0),
        other => Err(format!("cache importer \"{other}\" is not supported")),
    }
}

/// Sends these entries (key and layer) where `spec` says.
pub fn export(spec: &Spec, entries: &[(String, Vec<u8>)]) -> Result<(), String> {
    if let Some(store) = cloud::open(spec) {
        return export_store(store?.as_ref(), entries);
    }
    match spec.kind.as_str() {
        "registry" => {
            let (manifest, blobs) = pack(entries)?;
            let reference = spec.reference()?;
            let mut remote = registry::Repository::open(reference, "pull,push")?;
            refuse_foreign(reference, remote.tagged()?)?;
            for (digest, data) in &blobs {
                remote.upload(digest, data)?;
            }
            remote.put_manifest(MANIFEST, &manifest)
        }
        "local" => {
            let folder = spec.folder(["dest", "destination"])?;
            let (manifest, blobs) = pack(entries)?;
            let tag = Some(spec.get("tag"))
                .filter(|t| !t.is_empty())
                .unwrap_or("latest");
            refuse_foreign(&folder.display().to_string(), tagged(folder, tag)?)?;
            write_layout(folder, tag, &manifest, &blobs)
        }
        // The builder writes it into the image's config.
        "inline" => Ok(()),
        other => Err(format!("cache exporter \"{other}\" is not supported")),
    }
}

/// The keys and layers of what changed, for `inline`: the config field of the image.
pub fn inline_field(entries: &[(String, Vec<u8>)]) -> String {
    let map: serde_json::Map<String, Value> = entries
        .iter()
        .map(|(k, layer)| (k.clone(), format!("sha256:{}", sha256::hex(layer)).into()))
        .collect();
    format!("\"{INLINE}\":{}", Value::Object(map))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_keeps_one_manifest_per_tag() {
        let folder = std::env::temp_dir().join(format!("elfo-cache-{}", std::process::id()));
        let entries = [("a".repeat(64), b"layer".to_vec())];
        for tag in ["latest", "other", "latest"] {
            let (manifest, blobs) = pack(&entries).expect("pack");
            write_layout(&folder, tag, &manifest, &blobs).expect("write");
        }
        assert_eq!(read_index(&folder).expect("index").len(), 2);
        let (manifest, blobs) = pack(&entries).expect("pack");
        assert_eq!(gunzip(&blobs[1].1).expect("gzip"), b"layer");
        let m: Value = serde_json::from_slice(&manifest).expect("json");
        assert_eq!(m["layers"][0]["annotations"][KEY], "a".repeat(64));
        std::fs::remove_dir_all(&folder).expect("remove");
    }

    #[test]
    fn a_buildkit_cache_is_recognised() {
        let config = r#"{"mediaType":"application/vnd.buildkit.cacheconfig.v0"}"#;
        assert!(is_buildkit(
            format!(r#"{{"schemaVersion":2,"config":{config}}}"#).as_bytes()
        ));
        assert!(is_buildkit(
            format!(r#"{{"schemaVersion":2,"manifests":[{config}]}}"#).as_bytes()
        ));
        assert!(is_buildkit(br#"{"layers":[],"records":[]}"#));
        let entries = [("a".repeat(64), b"layer".to_vec())];
        assert!(!is_buildkit(&pack(&entries).expect("pack").0));
    }

    #[test]
    fn a_bare_reference_is_a_registry() {
        let s = Spec::parse("localhost:5000/a:b");
        assert_eq!(
            (s.kind.as_str(), s.get("ref")),
            ("registry", "localhost:5000/a:b")
        );
    }
}
