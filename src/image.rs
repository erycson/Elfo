//! OCI image in a single file (step 7).
//!
//! `elfo build <rootfs> <compose.yml> -o app.tar` packs; `elfo run app.tar [-f compose.yml]
//! [args]` runs. The file is a container image in OCI format (a tar with `oci-layout`,
//! `index.json` and `blobs/sha256/*`) with a single uncompressed layer, plus the `docker save`
//! `manifest.json`. `run` also reads `docker save` images and multi-layer OCI layouts (including
//! distroless ones), honoring whiteout markers (`.wh.*`). Compressed layers are handled by
//! `decompress` (gzip and zstd).
//!
//! The image carries only what the program is: the rootfs and `Entrypoint`, `Cmd`, `Env`,
//! `WorkingDir`, `User`. Volumes, limits and ports come from the Compose file passed to `run`, as
//! in Docker. When running, the rootfs becomes the guest's layer, entirely in the loader's memory:
//! whatever the guest writes to it vanishes on exit. Persistence only through a volume (host
//! folder).

use crate::compose::{Manifest, VolumeDecl};
use crate::files::{self, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG, Volume};
use crate::json::{self, J};
use crate::mm::PAGE;
use crate::sha256;
use crate::tar::{self, Item};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

const TYPE_CONFIG: &str = "application/vnd.oci.image.config.v1+json";
const TYPE_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const TYPE_LAYER: &str = "application/vnd.oci.image.layer.v1.tar";

/// What the image says about how to run the program (the OCI configuration).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Config {
    pub entrypoint: Vec<String>,
    pub cmd: Vec<String>,
    pub env: Vec<(String, String)>,
    pub workdir: String,
    pub user: String,
    pub health: Option<crate::health::Health>,
    pub labels: Vec<(String, String)>,
    /// `80/tcp`, `53/udp`.
    pub exposed: Vec<String>,
    pub volumes: Vec<String>,
    /// Signal name or number from `STOPSIGNAL`.
    pub stop_signal: String,
    /// `ONBUILD` instructions, run when another image is built `FROM` this one.
    pub onbuild: Vec<String>,
    pub author: String,
    /// RFC 3339 time of creation.
    pub created: String,
    pub history: Vec<History>,
    /// `inline` build cache (the builder's, not the base image's): `"field":value`.
    pub inline_cache: String,
}

/// An entry of the image history (`docker history`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct History {
    pub created: String,
    pub created_by: String,
    pub comment: String,
    pub empty_layer: bool,
}

/// A rootfs entry, already resolved (no layers).
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    /// Absolute path in the guest (`/bin/app`).
    pub path: String,
    /// Mode with the type (`S_IFREG`, `S_IFDIR`, `S_IFLNK`).
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    /// File contents; for a link, the target. Borrowed from the mapped image when it can be.
    pub data: Cow<'static, [u8]>,
}

pub struct Image {
    /// SHA-256 of the configuration blob (what Docker calls the image ID).
    pub id: String,
    /// Bytes of the layers once uncompressed.
    pub size: u64,
    pub config: Config,
    pub inputs: Vec<Node>,
}

/// Normalizes a tar path to `/a/b`. `None` for the root; error if it escapes it (`..`).
fn normalize(c: &str) -> Result<Option<String>, String> {
    let mut out = String::new();
    for p in c.split('/') {
        match p {
            "" | "." => {}
            ".." => return Err(format!("invalid path in image: {c}")),
            p => {
                out.push('/');
                out.push_str(p);
            }
        }
    }
    Ok((!out.is_empty()).then_some(out))
}

/// Rootfs entries from a host folder, in order.
fn walk(dir: &Path, guest: &str, out: &mut Vec<Node>) -> Result<(), String> {
    let mut names: Vec<(String, PathBuf)> = fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .map(|e| {
            e.map(|e| {
                (
                    files::name_in_guest(&e.file_name().to_string_lossy()),
                    e.path(),
                )
            })
            .map_err(|e| format!("{}: {e}", dir.display()))
        })
        .collect::<Result<_, _>>()?;
    names.sort();
    for (name, host) in names {
        let path = format!("{}/{name}", guest.trim_end_matches('/'));
        let (mode, target) =
            files::host_info(&host).map_err(|e| format!("{}: {e}", host.display()))?;
        match mode & S_IFMT {
            S_IFDIR => {
                out.push(Node {
                    path: path.clone(),
                    mode,
                    uid: 0,
                    gid: 0,
                    data: Cow::default(),
                });
                walk(&host, &path, out)?;
            }
            S_IFLNK => out.push(Node {
                path,
                mode,
                uid: 0,
                gid: 0,
                data: target.unwrap_or_default().into_bytes().into(),
            }),
            S_IFREG => {
                let data = fs::read(&host).map_err(|e| format!("{}: {e}", host.display()))?;
                out.push(Node {
                    path,
                    mode,
                    uid: 0,
                    gid: 0,
                    data: data.into(),
                });
            }
            // Devices, FIFOs and sockets on disk are not part of an image.
            _ => {}
        }
    }
    Ok(())
}

fn digest(data: &[u8]) -> String {
    sha256::hex(data)
}

/// Packs the nodes into a tar layer (uncompressed).
pub fn layer_of(nodes: &[Node]) -> Vec<u8> {
    let mut layer = tar::Writer::default();
    for n in nodes {
        let mut item = item_of(n);
        if item.kind == tar::FILE {
            item.data = n.data.to_vec();
        }
        layer.write(&item);
    }
    layer.close()
}

/// The entry of a layer for `n`, without the content of a file.
pub fn item_of(n: &Node) -> Item {
    let name = &n.path[1..];
    let (kind, path, target) = match n.mode & S_IFMT {
        S_IFDIR => (tar::DIR, format!("{name}/"), String::new()),
        S_IFLNK => (
            tar::LINK,
            name.to_string(),
            String::from_utf8_lossy(&n.data).into_owned(),
        ),
        _ => (tar::FILE, name.to_string(), String::new()),
    };
    Item {
        path,
        kind,
        mode: n.mode & 0o7777,
        uid: n.uid,
        gid: n.gid,
        target,
        data: Vec::new(),
    }
}

/// The nodes of a layer that stays mapped at `layer`: their content is there, not copied.
pub fn nodes_of(layer: &'static [u8]) -> Result<BTreeMap<String, Node>, String> {
    let (items, data): (Vec<Item>, Vec<tar::Data>) = tar::entries(layer)?.into_iter().unzip();
    let content = |k: usize| match &data[k] {
        tar::Data::At(r) => Cow::Borrowed(&layer[r.clone()]),
        tar::Data::Own(v) => Cow::Owned(v.clone()),
    };
    let mut map = BTreeMap::new();
    apply_layer_with(&items, &content, &mut map)?;
    Ok(map)
}

/// The OCI (and `docker save`) image with a single layer; `name` goes in as `RepoTags`.
pub fn pack(layer: &[u8], cfg: &Config, name: Option<&str>) -> Vec<u8> {
    pack_layers(&[layer], cfg, name)
}

/// The same with several layers, the lowest first.
pub fn pack_layers(layers: &[&[u8]], cfg: &Config, name: Option<&str>) -> Vec<u8> {
    let hexes: Vec<String> = layers.iter().map(|l| digest(l)).collect();

    let env: Vec<String> = cfg.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let set = |names: &[String]| -> String {
        let m: serde_json::Map<String, serde_json::Value> = names
            .iter()
            .map(|n| (n.clone(), serde_json::json!({})))
            .collect();
        serde_json::Value::Object(m).to_string()
    };
    let labels: serde_json::Map<String, serde_json::Value> = cfg
        .labels
        .iter()
        .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
        .collect();
    let mut extra = String::new();
    if let Some(s) = &cfg.health {
        extra.push_str(&format!(",\"Healthcheck\":{}", s.json()));
    }
    if !cfg.labels.is_empty() {
        extra.push_str(&format!(
            ",\"Labels\":{}",
            serde_json::Value::Object(labels)
        ));
    }
    if !cfg.exposed.is_empty() {
        extra.push_str(&format!(",\"ExposedPorts\":{}", set(&cfg.exposed)));
    }
    if !cfg.volumes.is_empty() {
        extra.push_str(&format!(",\"Volumes\":{}", set(&cfg.volumes)));
    }
    if !cfg.stop_signal.is_empty() {
        extra.push_str(&format!(
            ",\"StopSignal\":{}",
            json::quotes(&cfg.stop_signal)
        ));
    }
    if !cfg.onbuild.is_empty() {
        extra.push_str(&format!(",\"OnBuild\":{}", json::texts_list(&cfg.onbuild)));
    }
    let created = if cfg.created.is_empty() {
        crate::engine::iso8601(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        )
    } else {
        cfg.created.clone()
    };
    // The history says which instruction made each layer. When its count does not agree with
    // the layers, the last instruction owns a single layer, or every layer gets an entry.
    let mut history: Vec<History> = cfg.history.clone();
    let made = history.iter().filter(|h| !h.empty_layer).count();
    if made != layers.len() {
        history.iter_mut().for_each(|h| h.empty_layer = true);
        match history.last_mut() {
            Some(last) if layers.len() == 1 => last.empty_layer = false,
            _ => history.extend(layers.iter().map(|_| History {
                created_by: "elfo build".into(),
                ..History::default()
            })),
        }
    }
    let history: Vec<serde_json::Value> = history
        .iter()
        .map(|h| {
            let mut v = serde_json::json!({
                "created": if h.created.is_empty() { &created } else { &h.created },
                "created_by": h.created_by,
            });
            if !h.comment.is_empty() {
                v["comment"] = serde_json::Value::String(h.comment.clone());
            }
            if h.empty_layer {
                v["empty_layer"] = serde_json::Value::Bool(true);
            }
            v
        })
        .collect();
    let author = if cfg.author.is_empty() {
        String::new()
    } else {
        format!("\"author\":{},", json::quotes(&cfg.author))
    };
    let cache = if cfg.inline_cache.is_empty() {
        String::new()
    } else {
        format!("{},", cfg.inline_cache)
    };
    let config = format!(
        "{{{cache}\"created\":{},{author}\"architecture\":\"amd64\",\"os\":\"linux\",\"config\":{{\"Entrypoint\":{},\"Cmd\":{},\"Env\":{},\"WorkingDir\":{},\"User\":{}{extra}}},\"rootfs\":{{\"type\":\"layers\",\"diff_ids\":{}}},\"history\":{}}}",
        json::quotes(&created),
        json::texts_list(&cfg.entrypoint),
        json::texts_list(&cfg.cmd),
        json::texts_list(&env),
        json::quotes(&cfg.workdir),
        json::quotes(&cfg.user),
        json::texts_list(
            &hexes
                .iter()
                .map(|h| format!("sha256:{h}"))
                .collect::<Vec<_>>()
        ),
        serde_json::Value::Array(history),
    );
    let config_hex = digest(config.as_bytes());
    let manifest = format!(
        "{{\"schemaVersion\":2,\"mediaType\":\"{TYPE_MANIFEST}\",\"config\":{{\"mediaType\":\"{TYPE_CONFIG}\",\"digest\":\"sha256:{config_hex}\",\"size\":{}}},\"layers\":[{}]}}",
        config.len(),
        hexes
            .iter()
            .zip(layers)
            .map(|(h, l)| format!(
                "{{\"mediaType\":\"{TYPE_LAYER}\",\"digest\":\"sha256:{h}\",\"size\":{}}}",
                l.len()
            ))
            .collect::<Vec<_>>()
            .join(",")
    );
    let manifest_hex = digest(manifest.as_bytes());
    let index = format!(
        "{{\"schemaVersion\":2,\"manifests\":[{{\"mediaType\":\"{TYPE_MANIFEST}\",\"digest\":\"sha256:{manifest_hex}\",\"size\":{}}}]}}",
        manifest.len()
    );
    // `docker save` format: manifest.json points at the configuration and the layers.
    let tags = name.map_or_else(|| "null".to_string(), |n| format!("[{}]", json::quotes(n)));
    let docker = format!(
        "[{{\"Config\":\"blobs/sha256/{config_hex}\",\"RepoTags\":{tags},\"Layers\":{}}}]",
        json::texts_list(
            &hexes
                .iter()
                .map(|h| format!("blobs/sha256/{h}"))
                .collect::<Vec<_>>()
        )
    );

    let mut tarball = tar::Writer::default();
    let mut put = |name: String, data: &[u8]| {
        tarball.write(&Item {
            path: name,
            kind: tar::FILE,
            mode: 0o644,
            data: data.to_vec(),
            ..Item::default()
        });
    };
    put("oci-layout".into(), b"{\"imageLayoutVersion\":\"1.0.0\"}");
    put("index.json".into(), index.as_bytes());
    put("manifest.json".into(), docker.as_bytes());
    put(format!("blobs/sha256/{config_hex}"), config.as_bytes());
    put(format!("blobs/sha256/{manifest_hex}"), manifest.as_bytes());
    for (i, (h, l)) in hexes.iter().zip(layers).enumerate() {
        // Equal layers are one blob.
        if !hexes[..i].contains(h) {
            put(format!("blobs/sha256/{h}"), l);
        }
    }
    tarball.close()
}

/// Packs `rootfs` into an OCI image; `Entrypoint`, `Cmd`, `Env`, `WorkingDir` and `User` come from
/// the Compose service. Returns how many entries the layer has.
pub fn build(rootfs: &Path, compose: &str, output: &Path) -> Result<usize, String> {
    let m = crate::compose::parse(compose)?;
    if m.entrypoint.is_empty() && m.cmd.is_empty() {
        return Err("the build Compose file needs an entrypoint or command".to_string());
    }
    if !rootfs.is_dir() {
        return Err(format!("{} is not a folder", rootfs.display()));
    }
    let mut nodes = Vec::new();
    walk(rootfs, "/", &mut nodes)?;

    let layer = layer_of(&nodes);
    let cfg = Config {
        entrypoint: m.entrypoint.clone(),
        cmd: m.cmd.clone(),
        env: m.env.clone(),
        workdir: m.workdir.clone(),
        user: m.user.clone(),
        health: if m.health_off { None } else { m.health.clone() },
        ..Config::default()
    };
    let tarball = pack(&layer, &cfg, None);
    fs::write(output, &tarball).map_err(|e| format!("{}: {e}", output.display()))?;
    Ok(nodes.len())
}

/// Looks up a blob by digest (`sha256:...`) and checks its contents against it.
fn blob<'a>(files: &'a BTreeMap<String, Cow<'a, [u8]>>, dig: &str) -> Result<&'a [u8], String> {
    let hex = dig
        .strip_prefix("sha256:")
        .ok_or_else(|| format!("unsupported digest: {dig}"))?;
    let data = files
        .get(&format!("blobs/sha256/{hex}"))
        .ok_or_else(|| format!("missing blob {dig}"))?;
    if digest(data) != hex {
        return Err(format!("blob {dig} is corrupted (digest mismatch)"));
    }
    Ok(data)
}

fn read_json(data: &[u8], o: &str) -> Result<J, String> {
    let t = std::str::from_utf8(data).map_err(|_| format!("{o}: not UTF-8"))?;
    json::parse(t).map_err(|e| format!("{o}: {e}"))
}

pub(crate) fn config_of(j: &J) -> Config {
    let c = j.get("config").or_else(|| j.get("Config"));
    let Some(c) = c else {
        return Config::default();
    };
    let env = c
        .texts("Env")
        .into_iter()
        .filter_map(|e| {
            e.split_once('=')
                .map(|(k, v)| (k.to_string(), v.to_string()))
        })
        .collect();
    Config {
        inline_cache: String::new(),
        entrypoint: c.texts("Entrypoint"),
        cmd: c.texts("Cmd"),
        env,
        workdir: c
            .get("WorkingDir")
            .and_then(J::text)
            .unwrap_or("")
            .to_string(),
        user: c.get("User").and_then(J::text).unwrap_or("").to_string(),
        health: image_health(c),
        labels: object_of(c.get("Labels"))
            .into_iter()
            .map(|(k, v)| (k, v.text().unwrap_or("").to_string()))
            .collect(),
        exposed: object_of(c.get("ExposedPorts"))
            .into_iter()
            .map(|(k, _)| k)
            .collect(),
        volumes: object_of(c.get("Volumes"))
            .into_iter()
            .map(|(k, _)| k)
            .collect(),
        stop_signal: c
            .get("StopSignal")
            .and_then(J::text)
            .unwrap_or("")
            .to_string(),
        onbuild: c.texts("OnBuild"),
        author: j.get("author").and_then(J::text).unwrap_or("").to_string(),
        created: j.get("created").and_then(J::text).unwrap_or("").to_string(),
        history: j
            .get("history")
            .map(J::list)
            .unwrap_or_default()
            .iter()
            .map(|h| History {
                created: h.get("created").and_then(J::text).unwrap_or("").to_string(),
                created_by: h
                    .get("created_by")
                    .and_then(J::text)
                    .unwrap_or("")
                    .to_string(),
                comment: h.get("comment").and_then(J::text).unwrap_or("").to_string(),
                empty_layer: matches!(h.get("empty_layer"), Some(J::Bool(true))),
            })
            .collect(),
    }
}

fn object_of(j: Option<&J>) -> Vec<(String, J)> {
    match j {
        Some(J::Obj(m)) => m.clone(),
        _ => Vec::new(),
    }
}

/// `Healthcheck` from the OCI configuration (durations in nanoseconds; 0 means the Docker default).
fn image_health(c: &J) -> Option<crate::health::Health> {
    let h = c.get("Healthcheck")?;
    let list = h.texts("Test");
    let test = crate::health::Health::test_of(&list).ok()?;
    let mut s = crate::health::Health::new(test.unwrap_or_default());
    s.off = list.first().is_some_and(|t| t == "NONE");
    let ns = |k: &str| {
        h.get(k)
            .and_then(J::number)
            .filter(|&n| n > 0.0)
            .map_or(std::time::Duration::ZERO, |n| {
                std::time::Duration::from_nanos(n as u64)
            })
    };
    s.interval = ns("Interval");
    s.time = ns("Timeout");
    s.start = ns("StartPeriod");
    s.start_interval = ns("StartInterval");
    if let Some(n) = h.get("Retries").and_then(J::number).filter(|&n| n > 0.0) {
        s.attempts = n as u32;
    }
    Some(s)
}

/// Applies a layer on top of what already exists: new entries replace, `.wh.name` removes and
/// `.wh..wh..opq` empties the folder (only what came from earlier layers).
pub fn apply_layer(items: &[Item], map: &mut BTreeMap<String, Node>) -> Result<(), String> {
    apply_layer_with(items, &|k| Cow::Owned(items[k].data.clone()), map)
}

/// The same, with the content of entry `k` coming from `content`.
fn apply_layer_with(
    items: &[Item],
    content: &dyn Fn(usize) -> Cow<'static, [u8]>,
    map: &mut BTreeMap<String, Node>,
) -> Result<(), String> {
    // Only the keys under `c` are visited: an image has tens of thousands of entries, and each
    // file asks this. '0' is the character after '/'.
    let remove_below = |map: &mut BTreeMap<String, Node>, c: &str| {
        let below: Vec<String> = map
            .range(format!("{c}/")..format!("{c}0"))
            .map(|(k, _)| k.clone())
            .collect();
        for k in below {
            map.remove(&k);
        }
    };
    let remove_under = |map: &mut BTreeMap<String, Node>, c: &str| {
        map.remove(c);
        remove_below(map, c);
    };
    for (k, i) in items.iter().enumerate() {
        let Some(path) = normalize(&i.path)? else {
            continue;
        };
        let (parent, name) = path.rsplit_once('/').unwrap_or(("", &path));
        if name == ".wh..wh..opq" {
            remove_below(map, parent);
            continue;
        }
        if let Some(target) = name.strip_prefix(".wh.") {
            remove_under(map, &format!("{parent}/{target}"));
            continue;
        }
        let perm = i.mode & 0o7777;
        let no = match i.kind {
            tar::DIR => Node {
                path: path.clone(),
                mode: S_IFDIR | perm,
                uid: i.uid,
                gid: i.gid,
                data: Cow::default(),
            },
            tar::LINK => Node {
                path: path.clone(),
                mode: S_IFLNK | 0o777,
                uid: i.uid,
                gid: i.gid,
                data: i.target.clone().into_bytes().into(),
            },
            tar::HARDLINK => {
                let origin = normalize(&i.target)?.and_then(|a| map.get(&a).cloned());
                let Some(o) = origin else {
                    return Err(format!(
                        "hardlink {path}: target {} does not exist",
                        i.target
                    ));
                };
                Node {
                    path: path.clone(),
                    ..o
                }
            }
            tar::FILE => Node {
                path: path.clone(),
                mode: S_IFREG | perm,
                uid: i.uid,
                gid: i.gid,
                data: content(k),
            },
            // Devices and FIFOs: they do not exist in an unprivileged image.
            _ => continue,
        };
        // A directory that replaces something else (or the reverse) takes away what was underneath.
        if map.get(&path).is_some_and(|o| o.mode & S_IFMT != S_IFDIR) || no.mode & S_IFMT != S_IFDIR
        {
            remove_under(map, &path);
        }
        map.insert(path, no);
    }
    Ok(())
}

fn is_linux_amd64(m: &J) -> bool {
    m.get("platform").is_some_and(|p| {
        p.get("os").and_then(J::text) == Some("linux")
            && p.get("architecture").and_then(J::text) == Some("amd64")
    })
}

/// The digest of the manifest that serves linux/amd64 in an index (or the only one, without `platform`).
fn choose_manifest(index: &J) -> Result<String, String> {
    let ms = index.get("manifests").map(J::list).unwrap_or_default();
    ms.iter()
        .find(|m| is_linux_amd64(m))
        .or_else(|| ms.iter().find(|m| m.get("platform").is_none()))
        .and_then(|m| m.get("digest").and_then(J::text))
        .map(str::to_string)
        .ok_or_else(|| "no linux/amd64 manifest in the image".to_string())
}

/// Layer data without compression, from an OCI tar or `docker save`.
/// A gzip or zstd layer becomes a tar; a plain tar passes through as is (the format comes from the first bytes).
pub fn decompress(data: &[u8]) -> Result<Cow<'_, [u8]>, String> {
    use std::io::Read;
    let mut output = Vec::new();
    if data.starts_with(&[0x1f, 0x8b]) {
        flate2::read::MultiGzDecoder::new(data)
            .read_to_end(&mut output)
            .map_err(|e| format!("gzip: {e}"))?;
    } else if data.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        ruzstd::decoding::StreamingDecoder::new(data)
            .map_err(|e| format!("zstd: {e}"))?
            .read_to_end(&mut output)
            .map_err(|e| format!("zstd: {e}"))?;
    } else {
        return Ok(Cow::Borrowed(data));
    }
    Ok(Cow::Owned(output))
}

/// The configuration and the layers, uncompressed.
type Parts<'a> = (Vec<u8>, Vec<Cow<'a, [u8]>>);

fn parts<'a>(files: &'a BTreeMap<String, Cow<'a, [u8]>>) -> Result<Parts<'a>, String> {
    if let Some(idx) = files.get("index.json") {
        let mut dig = choose_manifest(&read_json(idx, "index.json")?)?;
        // An index can point to another (multi-architecture): descend until the manifest is found.
        let m = loop {
            let j = read_json(blob(files, &dig)?, "manifest")?;
            if j.get("config").is_some() {
                break j;
            }
            dig = choose_manifest(&j)?;
        };
        let cfg = blob(
            files,
            m.get("config")
                .and_then(|c| c.get("digest"))
                .and_then(J::text)
                .ok_or("manifest without config")?,
        )?
        .to_vec();
        let mut layers = Vec::new();
        for l in m.get("layers").map(J::list).unwrap_or_default() {
            let d = l
                .get("digest")
                .and_then(J::text)
                .ok_or("layer without digest")?;
            let data = blob(files, d)?;
            let kind = l.get("mediaType").and_then(J::text).unwrap_or("");
            let _ = kind;
            layers.push(decompress(data).map_err(|e| format!("layer {d}: {e}"))?);
        }
        Ok((cfg, layers))
    } else if let Some(m) = files.get("manifest.json") {
        let m = read_json(m, "manifest.json")?;
        let first = m.list().first().ok_or("empty manifest.json")?;
        let get = |c: &str| -> Result<&[u8], String> {
            let n = normalize(c)?.ok_or("empty path in manifest.json")?;
            files
                .get(&n[1..])
                .map(|v| &v[..])
                .ok_or_else(|| format!("missing {c} in the image"))
        };
        let cfg = get(first
            .get("Config")
            .and_then(J::text)
            .ok_or("manifest.json without Config")?)?
        .to_vec();
        let mut layers = Vec::new();
        for l in first.get("Layers").map(J::list).unwrap_or_default() {
            let c = l.text().ok_or("invalid Layers")?;
            let data = get(c)?;
            layers.push(decompress(data).map_err(|e| format!("layer {c}: {e}"))?);
        }
        Ok((cfg, layers))
    } else {
        Err("not an OCI or docker save image (missing index.json or manifest.json)".to_string())
    }
}

/// Reads an image: OCI (`index.json`) or `docker save` (`manifest.json`).
pub fn read(path: &Path) -> Result<Image, String> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    read_bytes(&bytes)
}

/// The files of the outer tar (the OCI layout or `docker save`), without copying them.
fn files_of(bytes: &[u8]) -> Result<BTreeMap<String, Cow<'_, [u8]>>, String> {
    let mut files = BTreeMap::new();
    for (i, data) in tar::entries(bytes).map_err(|e| format!("not an image ({e})"))? {
        if i.kind == tar::FILE
            && let Some(c) = normalize(&i.path)?
        {
            let data = match data {
                tar::Data::At(r) => Cow::Borrowed(&bytes[r]),
                tar::Data::Own(v) => Cow::Owned(v),
            };
            files.insert(c[1..].to_string(), data);
        }
    }
    Ok(files)
}

/// An image of an archive that holds several: its names, and an archive of it alone.
pub type Named = (Vec<String>, Vec<u8>);

/// Splits a `docker save` archive of several images (`manifest.json` with several entries)
/// into one archive each; `None` when it holds one image.
pub fn split(bytes: &[u8]) -> Result<Option<Vec<Named>>, String> {
    let files = files_of(bytes)?;
    let Some(manifest) = files.get("manifest.json") else {
        return Ok(None);
    };
    let manifest: serde_json::Value =
        serde_json::from_slice(manifest).map_err(|e| format!("manifest.json: {e}"))?;
    let Some(entries) = manifest.as_array().filter(|a| a.len() > 1) else {
        return Ok(None);
    };
    let mut images = Vec::new();
    for entry in entries {
        let texts = |key: &str| entry[key].as_array().into_iter().flatten();
        let tags = texts("RepoTags")
            .filter_map(|t| t.as_str().map(str::to_string))
            .collect();
        let mut paths: Vec<&str> = entry["Config"].as_str().into_iter().collect();
        paths.extend(texts("Layers").filter_map(serde_json::Value::as_str));
        paths.sort_unstable();
        paths.dedup();
        let mut w = tar::Writer::default();
        let mut put = |path: &str, data: &[u8]| {
            w.write(&Item {
                path: path.to_string(),
                kind: tar::FILE,
                mode: 0o644,
                data: data.to_vec(),
                ..Item::default()
            });
        };
        for path in paths {
            let name = normalize(path)?.ok_or("empty path in manifest.json")?;
            let data = files
                .get(&name[1..])
                .ok_or_else(|| format!("missing {path} in the image"))?;
            put(path, data);
        }
        let own = serde_json::Value::Array(vec![entry.clone()]);
        put("manifest.json", own.to_string().as_bytes());
        images.push((tags, w.close()));
    }
    Ok(Some(images))
}

/// The configuration blob and the uncompressed layers of an image tar, as stored.
pub fn blobs(bytes: &[u8]) -> Result<(Vec<u8>, Vec<Vec<u8>>), String> {
    let files = files_of(bytes)?;
    let (config, layers) = parts(&files)?;
    Ok((config, layers.into_iter().map(Cow::into_owned).collect()))
}

/// The ID of the image in the file's bytes: the digest of its configuration.
pub fn id_of(bytes: &[u8]) -> Result<String, String> {
    Ok(digest(&parts(&files_of(bytes)?)?.0))
}

/// The image from the file's bytes.
pub fn read_bytes(bytes: &[u8]) -> Result<Image, String> {
    assemble(bytes, &|b| Cow::Owned(b.to_vec()))
}

/// The same for bytes that stay for the whole process: the files' content is not copied.
pub fn read_static(bytes: &'static [u8]) -> Result<Image, String> {
    let whole = bytes.as_ptr_range();
    assemble(bytes, &move |b| {
        if !b.is_empty() && whole.contains(&b.as_ptr()) {
            let at = b.as_ptr() as usize - whole.start as usize;
            Cow::Borrowed(&bytes[at..at + b.len()])
        } else {
            Cow::Owned(b.to_vec())
        }
    })
}

fn assemble(bytes: &[u8], keep: &dyn Fn(&[u8]) -> Cow<'static, [u8]>) -> Result<Image, String> {
    let files = files_of(bytes)?;
    let (config_data, layers) = parts(&files)?;
    let config = config_of(&read_json(&config_data, "configuration")?);
    let mut map = BTreeMap::new();
    for layer in &layers {
        let entries = tar::entries(layer).map_err(|e| format!("layer: {e}"))?;
        let (items, data): (Vec<_>, Vec<_>) = entries.into_iter().unzip();
        let content = |k: usize| match &data[k] {
            tar::Data::At(r) => keep(&layer[r.clone()]),
            tar::Data::Own(v) => Cow::Owned(v.clone()),
        };
        apply_layer_with(&items, &content, &mut map)?;
    }
    Ok(Image {
        id: digest(&config_data),
        size: layers.iter().map(|l| l.len() as u64).sum(),
        config,
        inputs: map.into_values().collect(),
    })
}

/// Files of this size or more start on a page boundary in the unpacked image, so that a private
/// mapping of one is a view of it.
pub const PAGED: u64 = 64 << 10;

/// `layer` with each large file's content on a page boundary, when the layer begins at `base` of
/// the unpacked image: a global header before the file's own headers fills the gap.
fn paged(layer: &[u8], base: u64) -> Result<Cow<'_, [u8]>, String> {
    let fail = |e: std::io::Error| format!("layer: {e}");
    let mut archive = ::tar::Archive::new(std::io::Cursor::new(layer));
    let mut out = Vec::new();
    // Copied so far, and where the previous entry ends (the next one's headers start there).
    let (mut copied, mut end) = (0, 0);
    for entry in archive.entries_with_seek().map_err(fail)? {
        let entry = entry.map_err(fail)?;
        let kind = entry.header().entry_type();
        // A sparse file's headers do not add up like the others: leave such a layer as it is.
        if kind.is_gnu_sparse() {
            return Ok(Cow::Borrowed(layer));
        }
        let data = entry.raw_file_position() as usize;
        let size = entry.size();
        if kind.is_file() && size >= PAGED {
            let at = base + (out.len() + data - copied) as u64;
            let gap = (at.next_multiple_of(PAGE) - at) as usize;
            if gap != 0 {
                out.extend_from_slice(&layer[copied..end]);
                out.extend_from_slice(&padding(gap));
                copied = end;
            }
        }
        end = data + (size as usize).next_multiple_of(512);
    }
    if out.is_empty() {
        return Ok(Cow::Borrowed(layer));
    }
    out.extend_from_slice(&layer[copied..]);
    Ok(Cow::Owned(out))
}

/// A global header taking `gap` bytes (a multiple of 512) in a tar.
fn padding(gap: usize) -> Vec<u8> {
    let body = gap - 512;
    let mut h = ::tar::Header::new_ustar();
    h.set_entry_type(::tar::EntryType::XGlobalHeader);
    h.set_path("pax_global_header").expect("short name");
    h.set_mode(0o644);
    h.set_size(body as u64);
    h.set_cksum();
    let mut v = h.as_bytes().to_vec();
    if body != 0 {
        // One pax record of exactly `body` bytes: "<length> comment=<filler>\n".
        let head = format!("{body} comment=");
        v.extend_from_slice(head.as_bytes());
        v.resize(gap - 1, b'0');
        v.push(b'\n');
    }
    v
}

/// The image with every layer uncompressed, next to the stored one (made once, shared by every
/// container that runs it, as Docker's unpacked layers), large files aligned for mapping.
pub fn flat(path: &Path) -> Result<std::path::PathBuf, String> {
    let flat = path.with_extension("flat");
    let time = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok();
    if time(&flat).is_some_and(|f| time(path).is_some_and(|p| f >= p)) {
        return Ok(flat);
    }
    let fail = |e: std::io::Error| format!("{}: {e}", flat.display());
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let files = files_of(&bytes)?;
    let (config, layers) = parts(&files)?;
    let part = path.with_extension(format!("flat{}", std::process::id()));
    {
        let mut out = ::tar::Builder::new(fs::File::create(&part).map_err(fail)?);
        let mut put = |name: &str, data: &[u8]| {
            let mut h = ::tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            out.append_data(&mut h, name, data)
        };
        let names: Vec<String> = (0..layers.len()).map(|i| format!("layer{i}.tar")).collect();
        let manifest = serde_json::json!([{"Config": "config.json", "Layers": names}]);
        put("manifest.json", manifest.to_string().as_bytes()).map_err(fail)?;
        put("config.json", &config).map_err(fail)?;
        let mut start = [manifest.to_string().len(), config.len()]
            .iter()
            .map(|&n| 512 + (n as u64).next_multiple_of(512))
            .sum::<u64>();
        for (name, layer) in names.iter().zip(&layers) {
            let layer = paged(layer, start + 512)?;
            put(name, &layer).map_err(fail)?;
            start += 512 + (layer.len() as u64).next_multiple_of(512);
        }
        out.into_inner().map_err(fail)?;
    }
    // Another run may have finished first and have the file mapped: theirs is as good.
    if let Err(e) = fs::rename(&part, &flat) {
        let _ = fs::remove_file(&part);
        if !flat.is_file() {
            return Err(fail(e));
        }
    }
    Ok(flat)
}

/// Only the configuration of the image at `path`: the layers are skipped, not read.
pub fn config_at(path: &Path) -> Result<Config, String> {
    use std::io::Read;
    // Manifests and configurations are small; layers are not.
    const SMALL: u64 = 4 << 20;
    let fail = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut archive = ::tar::Archive::new(fs::File::open(path).map_err(fail)?);
    let mut files: BTreeMap<String, Cow<'static, [u8]>> = BTreeMap::new();
    for entry in archive.entries_with_seek().map_err(fail)? {
        let mut entry = entry.map_err(fail)?;
        if !entry.header().entry_type().is_file() || entry.size() > SMALL {
            continue;
        }
        let name = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        if let Some(c) = normalize(&name)? {
            let mut data = Vec::new();
            entry.read_to_end(&mut data).map_err(fail)?;
            files.insert(c[1..].to_string(), data.into());
        }
    }
    let blob_of = if let Some(idx) = files.get("index.json") {
        let mut dig = choose_manifest(&read_json(idx, "index.json")?)?;
        loop {
            let j = read_json(blob(&files, &dig)?, "manifest")?;
            if let Some(c) = j.get("config").and_then(|c| c.get("digest")) {
                break blob(&files, c.text().ok_or("manifest without config")?)?;
            }
            dig = choose_manifest(&j)?;
        }
    } else {
        let m = files.get("manifest.json").ok_or("not an image")?;
        let m = read_json(m, "manifest.json")?;
        let name = m
            .list()
            .first()
            .and_then(|f| f.get("Config"))
            .and_then(J::text);
        let name = normalize(name.ok_or("manifest.json without Config")?)?;
        let name = name.ok_or("empty path in manifest.json")?;
        files.get(&name[1..]).ok_or("missing configuration")?
    };
    Ok(config_of(&read_json(blob_of, "configuration")?))
}

/// Merges what the image says with what Compose asks for (Compose wins, as in Docker). Replacing
/// the `entrypoint` discards the image's `Cmd`.
pub fn effective(config: &Config, compose: Option<&Manifest>) -> Manifest {
    // Start from what Compose says (every field it has), then fill what only the image knows.
    let mut m = compose.cloned().unwrap_or_default();
    if m.entrypoint.is_empty() && m.cmd.is_empty() {
        m.entrypoint.clone_from(&config.entrypoint);
        m.cmd.clone_from(&config.cmd);
    } else if m.entrypoint.is_empty() {
        m.entrypoint.clone_from(&config.entrypoint);
    }
    // Environment: the image's first, then Compose's on top.
    let mut env = config.env.clone();
    for (k, v) in std::mem::take(&mut m.env) {
        env.retain(|(x, _)| *x != k);
        env.push((k, v));
    }
    m.env = env;
    if m.workdir.is_empty() {
        m.workdir.clone_from(&config.workdir);
    }
    if m.user.is_empty() {
        m.user.clone_from(&config.user);
    }
    // The service's check, or its timings alone, over the image's: what it does not set is the
    // image's, as in Docker.
    let own = m.health.take().or_else(|| m.health_tune.clone());
    m.health = match (own, &config.health) {
        (Some(mut h), Some(image)) => {
            h.inherit(image);
            Some(h)
        }
        (own, image) => own.or_else(|| image.clone()),
    }
    .filter(|h| !m.health_off && h.runs());
    // `STOPSIGNAL` of the image, unless Compose chose another.
    if m.stop_signal.is_none() && !config.stop_signal.is_empty() {
        m.stop_signal = crate::compose::signal_number(&config.stop_signal).ok();
    }
    // `VOLUME` of the image: an anonymous volume, unless something is already mounted there.
    for v in &config.volumes {
        if !m.volumes.iter().any(|x| x.guest == *v)
            && let Ok(p) = crate::store::anonymous(v)
        {
            m.volumes.push(crate::compose::VolumeDecl {
                guest: v.clone(),
                host: p.to_string_lossy().into_owned(),
                only_read: false,
                nocopy: false,
                cache: crate::compose::Cache::Direct,
            });
        }
    }
    if m.workdir.is_empty() {
        m.workdir = "/".to_string();
    }
    m
}

/// Reads a Compose file and interpolates `${VAR}` (process environment, then the `.env` next
/// to the file). Returns the text and the folder the file is in.
pub fn read_compose(path: &str) -> Result<(String, PathBuf), String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let dir = Path::new(path)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    // `.env` next to the Compose file, then the process environment, feed `${VAR}`.
    let dotenv = fs::read_to_string(dir.join(".env"))
        .map(|t| crate::compose::parse_env_file(&t))
        .unwrap_or_default();
    let text = crate::compose::interpolate(&text, &|k| {
        std::env::var(k)
            .ok()
            .or_else(|| dotenv.iter().find(|(x, _)| x == k).map(|(_, v)| v.clone()))
    })
    .map_err(|e| format!("{path}: {e}"))?;
    Ok((text, dir))
}

/// The service the run is about: the named one of a project, or the only one of the file.
fn parse_selected(text: &str, service: Option<&str>, project: &str) -> Result<Manifest, String> {
    match service {
        Some(s) => crate::compose::parse_service(text, project, s),
        None => crate::compose::parse(text),
    }
}

/// What the `run` command line asked for, with the Compose text already read from disk.
#[derive(Debug, Clone, PartialEq)]
pub struct Input {
    /// Image path given on the command line, if any.
    pub image: Option<String>,
    /// Compose text and its folder (the base for relative paths).
    pub compose: Option<(String, PathBuf)>,
    /// Variables from the service's `env_file`s, read by the parent (the child may not reach the disk).
    pub file_env: Vec<(String, String)>,
    /// The service of a multi-service file (`ELFO_SERVICE`) and its project (`ELFO_PROJECT`).
    pub service: Option<String>,
    pub project: String,
    pub rest: Vec<String>,
}

impl Input {
    /// Interpreta `run <image> [-f compose] [args...]` / `run -f compose [args...]`.
    pub fn parse(a: &[String]) -> Result<Input, String> {
        let mut rest = a;
        let mut image = None;
        if let Some(p) = rest.first().filter(|p| p.as_str() != "-f") {
            image = Some(p.clone());
            rest = &rest[1..];
        }
        let service = std::env::var("ELFO_SERVICE").ok().filter(|s| !s.is_empty());
        let project = std::env::var("ELFO_PROJECT").unwrap_or_default();
        let mut compose = None;
        let mut file_env: Vec<(String, String)> = Vec::new();
        if rest.first().is_some_and(|p| p == "-f") {
            let c = rest.get(1).ok_or("-f needs the path of the compose file")?;
            let (text, dir) = read_compose(c)?;
            let parsed = parse_selected(&text, service.as_deref(), &project)?;
            for (path, required) in &parsed.env_files {
                match fs::read_to_string(dir.join(path)) {
                    Ok(t) => file_env.extend(crate::compose::parse_env_file(&t)),
                    Err(e) if *required => return Err(format!("env_file {path}: {e}")),
                    Err(_) => {}
                }
            }
            compose = Some((text, dir));
            rest = &rest[2..];
        }
        Ok(Input {
            image,
            compose,
            file_env,
            service,
            project,
            rest: rest.to_vec(),
        })
    }

    /// The parsed Compose file, with host paths relative to its folder already resolved.
    pub fn compose(&self) -> Result<Option<Manifest>, String> {
        let Some((text, dir)) = &self.compose else {
            return Ok(None);
        };
        let mut m = parse_selected(text, self.service.as_deref(), &self.project)?;
        // `env_file` values first; `environment` wins.
        let mut env = self.file_env.clone();
        for (k, v) in std::mem::take(&mut m.env) {
            env.retain(|(x, _)| *x != k);
            env.push((k, v));
        }
        m.env = env;
        for v in &mut m.volumes {
            v.host = dir.join(&v.host).to_string_lossy().into_owned();
            if let crate::compose::Cache::Bytes { path: Some(p), .. } = &mut v.cache {
                *p = dir.join(&*p).to_string_lossy().into_owned();
            }
        }
        Ok(Some(m))
    }

    /// Image file: the one from the command line or the Compose `image:`.
    pub fn path_image(&self, compose: Option<&Manifest>) -> Result<PathBuf, String> {
        // An existing file is used as is; otherwise the name is looked up in the store (`load`, `pull`, `build -t`).
        let resolve = |name: &str, base: Option<&Path>| {
            let direct = base.map_or_else(|| PathBuf::from(name), |d| d.join(name));
            if direct.is_file() {
                return direct;
            }
            // By name, or by ID as Docker takes it.
            let stored = crate::store::find_image(name)
                .or_else(|| crate::store::find_image(&crate::images::resolve(name).ok()?));
            match stored {
                Some(p) => flat(&p).unwrap_or(p),
                None => direct,
            }
        };
        if let Some(i) = &self.image {
            return Ok(resolve(i, None));
        }
        match (compose, &self.compose) {
            (Some(m), Some((_, dir))) if !m.image.is_empty() => Ok(resolve(&m.image, Some(dir))),
            (Some(_), _) => {
                Err("the compose file has no image: and no image was given".to_string())
            }
            _ => Err(
                "usage: elfo run <image> [-f compose.yml] [args...] | run -f compose.yml [args...]"
                    .to_string(),
            ),
        }
    }

    /// For the AppContainer child, which receives this through memory and does not read the disk.
    pub fn to_json(&self) -> String {
        let (text, dir) = match &self.compose {
            Some((t, d)) => (Some(t.as_str()), Some(d.to_string_lossy().into_owned())),
            None => (None, None),
        };
        serde_json::json!({
            "image": self.image,
            "compose": text,
            "dir": dir,
            "file_env": self.file_env,
            "service": self.service,
            "project": self.project,
            "rest": self.rest,
        })
        .to_string()
    }

    pub fn from_json(s: &str) -> Result<Input, String> {
        let v: serde_json::Value = serde_json::from_str(s).map_err(|e| e.to_string())?;
        let text = |k: &str| v[k].as_str().map(str::to_string);
        Ok(Input {
            image: text("image"),
            compose: text("compose").map(|t| (t, PathBuf::from(text("dir").unwrap_or_default()))),
            service: text("service"),
            project: text("project").unwrap_or_default(),
            file_env: v["file_env"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|p| {
                            Some((p[0].as_str()?.to_string(), p[1].as_str()?.to_string()))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            rest: v["rest"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
        })
    }
}

/// The image and the effective manifest. `bytes` is the image already in memory (the AppContainer
/// child receives it from the parent); without it the file is read from disk.
pub fn prepare_of(
    e: &Input,
    bytes: Option<&'static [u8]>,
) -> Result<(Image, Manifest, Vec<String>), String> {
    let compose = e.compose()?;
    let img = match bytes {
        Some(b) => read_static(b)?,
        None => read_static(crate::sandbox::map_file(&e.path_image(compose.as_ref())?)?)?,
    };
    let mut m = effective(&img.config, compose.as_ref());
    crate::volume_driver::apply(&mut m)?;
    if let Ok(v) = std::env::var(crate::ports::VAR_PORTS) {
        m.ports = crate::ports::from_field(&v);
    }
    if m.entrypoint.is_empty() && m.cmd.is_empty() && e.rest.is_empty() {
        return Err(
            "the image defines neither Entrypoint nor Cmd: pass the program in the arguments"
                .to_string(),
        );
    }
    Ok((img, m, e.rest.clone()))
}

impl Image {
    /// Mounts the layer into the in-RAM file table, then the volumes and the `tmpfs` mounts.
    pub fn mount(&self, m: &Manifest) -> Result<(), String> {
        let volumes = m
            .volumes
            .iter()
            .map(|v: &VolumeDecl| {
                let host =
                    std::path::absolute(&v.host).map_err(|e| format!("volume {}: {e}", v.guest))?;
                let cache = match &v.cache {
                    crate::compose::Cache::Direct => None,
                    crate::compose::Cache::Bytes { bytes, ram, path } => {
                        let cfg = crate::files::cache::Config {
                            bytes: *bytes,
                            ram: *ram,
                            path: path.as_ref().map(std::path::PathBuf::from),
                        };
                        Some(
                            crate::files::cache::Cache::new(&host, &cfg)
                                .map_err(|e| format!("volume {}: {e}", v.guest))?,
                        )
                    }
                };
                Ok(Volume {
                    guest: v.guest.clone(),
                    host,
                    only_read: v.only_read,
                    cache,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        self.seed_layer()?;
        for t in &m.tmpfs {
            let own = m
                .limits
                .get(&format!("tmpfsown:{}", t.trim_end_matches('/')));
            let mut own = own.unwrap_or("").split(' ').map(|v| v.parse::<u32>().ok());
            let mut next = |or| own.next().flatten().unwrap_or(or);
            let (mode, uid, gid) = (next(0o1777), next(0), next(0));
            // The folders above the mount point exist, as Docker makes them.
            for (slash, _) in t.match_indices('/').skip(1) {
                if !files::present(&t[..slash]) {
                    files::seed(&t[..slash], S_IFDIR | 0o755, 0, 0, &[], None)?;
                }
            }
            files::seed(t, S_IFDIR | mode, uid, gid, &[], None)?;
        }
        // Docker mounts a tmpfs of `shm_size` on /dev/shm in every container, unless the IPC
        // mode is `none`.
        if m.limits.get("ipc") != Some("none")
            && !m
                .tmpfs
                .iter()
                .any(|t| t.trim_end_matches('/') == "/dev/shm")
        {
            files::seed("/dev/shm", S_IFDIR | 0o1777, 0, 0, &[], None)?;
        }
        // What else the container runtime puts in /dev, whatever the image has.
        files::seed("/dev/mqueue", S_IFDIR | 0o1777, 0, 0, &[], None)?;
        files::seed("/dev/pts", S_IFDIR | 0o755, 0, 0, &[], None)?;
        // Where the runtime's files go (see `files::etc`).
        if !files::present("/etc") {
            files::seed("/etc", S_IFDIR | 0o755, 0, 0, &[], None)?;
        }
        // `<(...)` of bash opens /dev/fd/N.
        for (name, target) in [
            ("/dev/core", "/proc/kcore"),
            ("/dev/ptmx", "pts/ptmx"),
            ("/dev/fd", "/proc/self/fd"),
            ("/dev/stdin", "/proc/self/fd/0"),
            ("/dev/stdout", "/proc/self/fd/1"),
            ("/dev/stderr", "/proc/self/fd/2"),
        ] {
            files::seed(name, S_IFLNK | 0o777, 0, 0, &[], Some(target))?;
        }
        for (v, _) in volumes.iter().zip(&m.volumes).filter(|(_, d)| !d.nocopy) {
            self.copy_up(v);
        }
        files::mount_volumes(volumes)
    }

    /// Puts the image's files in the RAM file table.
    pub fn seed_layer(&self) -> Result<(), String> {
        let mut done: BTreeSet<String> = BTreeSet::new();
        for e in &self.inputs {
            // Parents the layer did not declare (a tar may list only the files).
            let mut acc = String::new();
            let comps: Vec<&str> = e.path.split('/').filter(|p| !p.is_empty()).collect();
            for p in &comps[..comps.len().saturating_sub(1)] {
                acc.push('/');
                acc.push_str(p);
                if done.insert(acc.clone()) {
                    files::seed(&acc, S_IFDIR | 0o755, 0, 0, &[], None)?;
                }
            }
            match e.mode & S_IFMT {
                S_IFDIR => {
                    // An implicit parent created earlier is replaced by the declared one, with the right mode.
                    done.insert(e.path.clone());
                    files::seed(&e.path, e.mode, e.uid, e.gid, &[], None)?;
                }
                S_IFLNK => {
                    let target = String::from_utf8_lossy(&e.data);
                    files::seed(&e.path, e.mode, e.uid, e.gid, &[], Some(&target))?;
                }
                _ => match e.data {
                    Cow::Borrowed(b) => files::seed_mapped(&e.path, e.mode, e.uid, e.gid, b)?,
                    Cow::Owned(ref v) => files::seed(&e.path, e.mode, e.uid, e.gid, v, None)?,
                },
            }
        }
        Ok(())
    }

    /// An empty named or anonymous volume gets the image's content of its mount point (as Docker
    /// does); bind mounts and read-only volumes are left alone.
    fn copy_up(&self, v: &Volume) {
        use std::io::Write;
        let managed = v.host.starts_with(crate::store::home().join("volumes"))
            || v.host.components().any(|c| c.as_os_str() == "anon")
            || crate::volume_driver::moved(&v.host);
        if !managed || v.only_read || v.cache.is_some() {
            return;
        }
        if crate::hostfs::create_dir_all(&v.host).is_err()
            || crate::hostfs::read_dir(&v.host).is_ok_and(|d| !d.is_empty())
        {
            return;
        }
        crate::store::case_sensitive(&v.host);
        // The owner and the mode go to the volume's record of permissions.
        crate::files::permissions::register_root(&v.host);
        let mount = v.guest.trim_end_matches('/');
        let prefix = format!("{mount}/");
        let give = |e: &Node, target: &Path| {
            let _ = crate::files::disk::change_mode(target, e.mode);
            let _ = crate::files::disk::change_owner(target, e.uid, e.gid);
        };
        // Folders and links first; the files then go by folder, several folders at once.
        let mut files: BTreeMap<PathBuf, Vec<(&Node, PathBuf)>> = BTreeMap::new();
        for e in &self.inputs {
            let target = match e.path.strip_prefix(&prefix) {
                Some(rel) => match crate::files::host_join(&v.host, rel) {
                    Ok(p) => p,
                    Err(_) => continue,
                },
                None if e.path == mount && e.mode & S_IFMT == S_IFDIR => v.host.clone(),
                None => continue,
            };
            match e.mode & S_IFMT {
                S_IFDIR => {
                    let _ = crate::hostfs::create_dir_all(&target);
                }
                S_IFREG => {
                    if let Some(d) = target.parent() {
                        let _ = crate::hostfs::create_dir_all(d);
                        files.entry(d.into()).or_default().push((e, target));
                    }
                    continue;
                }
                S_IFLNK => {
                    let to = String::from_utf8_lossy(&e.data);
                    let _ = crate::files::disk::create_link(&target, &to, &v.host);
                    continue;
                }
                _ => continue,
            }
            give(e, &target);
        }
        let jobs: Vec<_> = files.into_values().collect();
        crate::bulk::each(&jobs, |(e, target)| {
            if let Ok(mut f) = crate::hostfs::Open::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(target)
            {
                let _ = f.write_all(&e.data);
            }
            give(e, target);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(path: &str, kind: u8, data: &[u8], target: &str) -> Item {
        Item {
            path: path.into(),
            kind,
            mode: 0o644,
            data: data.to_vec(),
            target: target.into(),
            ..Item::default()
        }
    }

    fn names(m: &BTreeMap<String, Node>) -> Vec<&str> {
        m.keys().map(String::as_str).collect()
    }

    #[test]
    fn layers_with_removal_and_opaque_dir() {
        let mut m = BTreeMap::new();
        apply_layer(
            &[
                f("etc/", tar::DIR, b"", ""),
                f("etc/a", tar::FILE, b"1", ""),
                f("etc/b", tar::FILE, b"2", ""),
                f("usr/lib/x", tar::FILE, b"x", ""),
                f("usr/lib/y", tar::FILE, b"y", ""),
                f("var/log/z", tar::FILE, b"z", ""),
                f("bin/sh", tar::LINK, b"", "busybox"),
            ],
            &mut m,
        )
        .unwrap();
        // The link is born with the target as data; the hardlink copies the target's contents.
        m.insert(
            "/bin/busybox".into(),
            Node {
                path: "/bin/busybox".into(),
                mode: S_IFREG | 0o755,
                uid: 0,
                gid: 0,
                data: b"bb".to_vec().into(),
            },
        );
        apply_layer(
            &[
                f("etc/.wh.a", tar::FILE, b"", ""),
                f("etc/b", tar::FILE, b"new", ""),
                f("usr/lib/.wh..wh..opq", tar::FILE, b"", ""),
                f("usr/lib/w", tar::FILE, b"w", ""),
                f("var/.wh.log", tar::FILE, b"", ""),
                f("bin/bb2", tar::HARDLINK, b"", "bin/busybox"),
                f("./", tar::DIR, b"", ""),
            ],
            &mut m,
        )
        .unwrap();
        assert_eq!(
            names(&m),
            [
                "/bin/bb2",
                "/bin/busybox",
                "/bin/sh",
                "/etc",
                "/etc/b",
                "/usr/lib/w"
            ]
        );
        assert_eq!(m["/etc/b"].data.as_ref(), b"new");
        assert_eq!(m["/bin/bb2"].data.as_ref(), b"bb");
        assert_eq!(m["/bin/sh"].mode & S_IFMT, S_IFLNK);
        // Escaping the root or a hardlink without a target is an error.
        assert!(apply_layer(&[f("../outside", tar::FILE, b"", "")], &mut m).is_err());
        assert!(apply_layer(&[f("l", tar::HARDLINK, b"", "no/such")], &mut m).is_err());
    }

    #[test]
    fn gzip_layer_is_read() {
        use std::io::Write;
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(b"contents of a layer").unwrap();
        let gz = e.finish().unwrap();
        assert_eq!(decompress(&gz).unwrap().as_ref(), b"contents of a layer");
        assert_eq!(decompress(b"plain").unwrap().as_ref(), b"plain");
    }

    #[test]
    fn effective_merges_image_and_compose() {
        let img = Config {
            entrypoint: vec!["/bin/app".into()],
            cmd: vec!["default".into()],
            env: vec![("A".into(), "1".into()), ("B".into(), "2".into())],
            workdir: "/srv".into(),
            user: "nonroot".into(),
            health: None,
            ..Config::default()
        };
        let without = effective(&img, None);
        assert_eq!(without.argv(&[]), ["/bin/app", "default"]);
        assert_eq!(without.workdir, "/srv");
        assert_eq!(without.user, "nonroot");
        let c = crate::compose::parse(
            "services:\n  a:\n    entrypoint: /bin/other\n    environment:\n      B: 3\n    user: root\n    mem_limit: 1g\n",
        )
        .unwrap();
        let m = effective(&img, Some(&c));
        // Replacing the entrypoint discards the image's Cmd; Compose env wins per key.
        assert_eq!(m.argv(&[]), ["/bin/other"]);
        assert_eq!(m.env, [("A".into(), "1".into()), ("B".into(), "3".into())]);
        assert_eq!(m.workdir, "/srv");
        assert_eq!(m.memory, Some(1 << 30));
        assert!(m.warnings.is_empty(), "{:?}", m.warnings);
    }
}
