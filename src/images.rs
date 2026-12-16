//! Docker's image commands over the local store: images, tag, rmi, save, import, history, inspect,
//! prune and commit. An image is the tar kept under each of its names; what is expensive to know
//! about it (ID, size) is cached next to the tar, in `<name>.meta`.

use crate::engine::{fail, has, split_flags, unknown, val};
use crate::{containers as c, image, sha256, store, tar, template};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;

pub struct Meta {
    pub id: String,
    pub created: String,
    pub size: u64,
}

fn meta_path(name: &str) -> std::path::PathBuf {
    store::image_path(name).with_extension("meta")
}

/// ID, creation time and size of the image stored under `name` (full name).
pub fn meta(name: &str) -> Result<Meta, String> {
    let tarfile = store::find_image(name).ok_or_else(|| format!("no such image: {name}"))?;
    let mp = meta_path(name);
    let fresh = |a: &std::path::Path, b: &std::path::Path| {
        matches!((fs::metadata(a).and_then(|m| m.modified()), fs::metadata(b).and_then(|m| m.modified())),
            (Ok(x), Ok(y)) if x >= y)
    };
    if fresh(&mp, &tarfile)
        && let Ok(t) = fs::read_to_string(&mp)
        && let Ok(j) = serde_json::from_str::<Value>(&t)
    {
        return Ok(Meta {
            id: j["id"].as_str().unwrap_or("").to_string(),
            created: j["created"].as_str().unwrap_or("").to_string(),
            size: j["size"].as_u64().unwrap_or(0),
        });
    }
    let img = image::read(&tarfile)?;
    let m = Meta {
        id: img.id,
        created: img.config.created.clone(),
        size: img.size,
    };
    let _ = fs::write(
        &mp,
        json!({"id": m.id, "created": m.created, "size": m.size}).to_string(),
    );
    Ok(m)
}

/// The digest the registry gave the image when it was pulled (none for built or loaded images).
pub fn repo_digest(name: &str) -> Option<String> {
    let d = fs::read_to_string(store::image_path(name).with_extension("digest")).ok()?;
    Some(d.trim().to_string())
}

/// Full name for what the user typed: a name (with or without tag) or the prefix of an ID.
pub fn resolve(arg: &str) -> Result<String, String> {
    let full = store::name_full(arg);
    if store::find_image(&full).is_some() {
        return Ok(full);
    }
    let want = arg.trim_start_matches("sha256:");
    if !want.is_empty() && want.chars().all(|c| c.is_ascii_hexdigit()) {
        let hits: Vec<String> = store::list()
            .unwrap_or_default()
            .into_iter()
            .filter(|n| meta(n).is_ok_and(|m| m.id.starts_with(want)))
            .collect();
        if let Some(first) = hits.first() {
            return Ok(first.clone());
        }
    }
    Err(format!("No such image: {arg}"))
}

/// `repo` and `tag` of a full name (`host:5000/a/b:1` → `host:5000/a/b`, `1`).
pub fn split_name(full: &str) -> (String, String) {
    if let Some((r, d)) = full.split_once('@') {
        return (r.to_string(), d.to_string());
    }
    let last = full.rsplit('/').next().unwrap_or(full);
    match last.rsplit_once(':') {
        Some((_, t)) => (full[..full.len() - t.len() - 1].to_string(), t.to_string()),
        None => (full.to_string(), "latest".to_string()),
    }
}

/// Decimal units with three significant digits (`%.3g`), as Docker prints sizes.
pub fn human(n: u64) -> String {
    let units = ["B", "kB", "MB", "GB", "TB", "PB"];
    let mut f = n as f64;
    let mut u = 0;
    while f >= 1000.0 && u + 1 < units.len() {
        f /= 1000.0;
        u += 1;
    }
    let digits = if f >= 100.0 {
        0
    } else if f >= 10.0 {
        1
    } else {
        2
    };
    let mut s = format!("{f:.digits$}");
    if s.contains('.') {
        s = s.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    format!("{s}{}", units[u])
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Seconds since 1970 of an RFC 3339 time (`2024-05-01T10:00:00Z`; fractions and offsets ignored).
pub fn parse_time(s: &str) -> Option<u64> {
    let (d, t) = s.split_once('T')?;
    let mut dp = d.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, day) = (dp.next()??, dp.next()??, dp.next()??);
    let t = t.trim_end_matches('Z');
    let t = t.split(['.', '+']).next()?;
    let mut tp = t.split(':').map(|x| x.parse::<i64>().ok());
    let (h, mi, se) = (tp.next()??, tp.next()??, tp.next()??);
    u64::try_from(days_from_civil(y, m, day) * 86400 + h * 3600 + mi * 60 + se).ok()
}

/// `2 hours ago`, as in `docker images`.
pub fn ago(created: &str) -> String {
    let Some(t) = parse_time(created) else {
        return "N/A".into();
    };
    let s = crate::containers::now().saturating_sub(t);
    let (n, unit) = match s {
        0 => return "Less than a second ago".into(),
        1..60 => (s, "second"),
        60..3600 => (s / 60, "minute"),
        3600..86400 => (s / 3600, "hour"),
        86400..604_800 => (s / 86400, "day"),
        604_800..2_592_000 => (s / 604_800, "week"),
        2_592_000..31_536_000 => (s / 2_592_000, "month"),
        _ => (s / 31_536_000, "year"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

fn short(id: &str) -> String {
    id.chars().take(12).collect()
}

/// One row per name in the store.
pub fn rows() -> Vec<Value> {
    store::list()
        .unwrap_or_default()
        .iter()
        .filter_map(|n| {
            let m = meta(n).ok()?;
            let (repo, tag) = split_name(n);
            Some(json!({
                "Repository": repo,
                "Tag": tag,
                "ID": short(&m.id),
                "FullID": format!("sha256:{}", m.id),
                "Digest": repo_digest(n).unwrap_or_else(|| "<none>".to_string()),
                "CreatedSince": ago(&m.created),
                "CreatedAt": m.created,
                "Size": human(m.size),
                "VirtualSize": human(m.size),
                "Name": n,
            }))
        })
        .collect()
}

fn filter_matches(f: &str, row: &Value) -> Result<bool, String> {
    let (k, v) = f
        .split_once('=')
        .ok_or_else(|| format!("bad filter: {f}"))?;
    let name = row["Name"].as_str().unwrap_or("");
    let created = parse_time(row["CreatedAt"].as_str().unwrap_or("")).unwrap_or(0);
    let when = |r: &str| {
        resolve(r)
            .ok()
            .and_then(|n| meta(&n).ok())
            .and_then(|m| parse_time(&m.created))
            .unwrap_or(0)
    };
    Ok(match k {
        "reference" => glob(v, name) || glob(v, row["Repository"].as_str().unwrap_or("")),
        "dangling" => v != "true",
        "before" => created < when(v),
        "since" => created > when(v),
        "label" => {
            let cfg = store::find_image(name)
                .and_then(|p| image::read(&p).ok())
                .map(|i| i.config.labels)
                .unwrap_or_default();
            match v.split_once('=') {
                Some((lk, lv)) => cfg.iter().any(|(a, b)| a == lk && b == lv),
                None => cfg.iter().any(|(a, _)| a == v),
            }
        }
        _ => return Err(format!("invalid filter '{k}'")),
    })
}

/// `*` and `?` over the whole text.
fn glob(p: &str, s: &str) -> bool {
    fn go(p: &[u8], s: &[u8]) -> bool {
        match p.split_first() {
            None => s.is_empty(),
            Some((b'*', r)) => (0..=s.len()).any(|i| go(r, &s[i..])),
            Some((b'?', r)) => !s.is_empty() && go(r, &s[1..]),
            Some((c, r)) => s.first() == Some(c) && go(r, &s[1..]),
        }
    }
    go(p.as_bytes(), s.as_bytes())
}

const IMAGES_FLAGS: [&str; 10] = [
    "-a",
    "--all",
    "-q",
    "--quiet",
    "--no-trunc",
    "--digests",
    "-f",
    "--filter",
    "--format",
    "--tree",
];

pub fn images(args: &[String]) -> i32 {
    let (flags, ops) = split_flags(args, &["-f", "--filter", "--format"]);
    if let Err(e) = unknown(&flags, &IMAGES_FLAGS) {
        return fail(e);
    }
    let mut all = rows();
    for (k, v) in &flags {
        if matches!(k.as_str(), "-f" | "--filter") {
            let f = v.clone().unwrap_or_default();
            let mut keep = Vec::new();
            for r in all {
                match filter_matches(&f, &r) {
                    Ok(true) => keep.push(r),
                    Ok(false) => {}
                    Err(e) => return fail(e),
                }
            }
            all = keep;
        }
    }
    if let Some(p) = ops.first() {
        let want = store::name_full(p);
        all.retain(|r| {
            let n = r["Name"].as_str().unwrap_or("");
            n == want || r["Repository"] == p.as_str() || glob(p, n)
        });
    }
    let no_trunc = has(&flags, &["--no-trunc"]);
    if no_trunc {
        for r in &mut all {
            r["ID"] = r["FullID"].clone();
        }
    }
    if has(&flags, &["-q", "--quiet"]) {
        for r in &all {
            println!("{}", r["ID"].as_str().unwrap_or(""));
        }
        return 0;
    }
    let digests = has(&flags, &["--digests"]);
    let fmt = val(&flags, &["--format"]).map(str::to_string).unwrap_or_else(|| {
        if digests {
            "table {{.Repository}}\t{{.Tag}}\t{{.Digest}}\t{{.ID}}\t{{.CreatedSince}}\t{{.Size}}".into()
        } else {
            "table {{.Repository}}\t{{.Tag}}\t{{.ID}}\t{{.CreatedSince}}\t{{.Size}}".into()
        }
    });
    let heads = [
        ("Repository", "REPOSITORY"),
        ("Tag", "TAG"),
        ("ID", "IMAGE ID"),
        ("Digest", "DIGEST"),
        ("CreatedSince", "CREATED"),
        ("CreatedAt", "CREATED AT"),
        ("Size", "SIZE"),
    ];
    match fmt.as_str() {
        "json" => all.iter().for_each(|r| println!("{r}")),
        f => match template::rows(f, &all, &heads) {
            Ok(t) => print!("{t}"),
            Err(e) => return fail(e),
        },
    }
    0
}

// ---- tag, rmi ------------------------------------------------------------------------------

pub fn tag(args: &[String]) -> i32 {
    let [src, dst] = args else {
        return fail("usage: tag SOURCE_IMAGE[:TAG] TARGET_IMAGE[:TAG]");
    };
    let r = resolve(src).and_then(|from| {
        let bytes = fs::read(store::image_path(&from)).map_err(|e| e.to_string())?;
        store::keep(dst, &bytes).map(|_| ())
    });
    r.map_or_else(fail, |()| 0)
}

fn used_by(name: &str, id: &str) -> Option<String> {
    c::names().into_iter().find(|n| {
        let img = c::read(n).get("image").cloned().unwrap_or_default();
        img == name
            || img == store::name_full(name)
            || (!img.is_empty() && id.starts_with(img.trim_start_matches("sha256:")))
    })
}

pub fn rmi(args: &[String]) -> i32 {
    let (flags, ops) = split_flags(args, &[]);
    if let Err(e) = unknown(&flags, &["-f", "--force", "--no-prune"]) {
        return fail(e);
    }
    let force = has(&flags, &["-f", "--force"]);
    if ops.is_empty() {
        return fail("rmi needs an image");
    }
    let mut code = 0;
    for arg in &ops {
        let full = match resolve(arg) {
            Ok(f) => f,
            Err(e) => {
                code = fail(e);
                continue;
            }
        };
        let m = match meta(&full) {
            Ok(m) => m,
            Err(e) => {
                code = fail(e);
                continue;
            }
        };
        let by_name = store::name_full(arg) == full;
        let siblings: Vec<String> = store::list()
            .unwrap_or_default()
            .into_iter()
            .filter(|n| meta(n).is_ok_and(|x| x.id == m.id))
            .collect();
        let targets: Vec<String> = if by_name {
            vec![full.clone()]
        } else {
            if siblings.len() > 1 && !force {
                code = fail(format!(
                    "conflict: unable to delete {} (must be forced) - image is referenced in multiple repositories",
                    short(&m.id)
                ));
                continue;
            }
            siblings.clone()
        };
        if let Some(cn) = targets.iter().find_map(|t| used_by(t, &m.id))
            && !force
        {
            code = fail(format!(
                "conflict: unable to remove repository reference \"{arg}\" (must force) - container {cn} is using its referenced image {}",
                short(&m.id)
            ));
            continue;
        }
        for t in &targets {
            let p = store::image_path(t);
            let _ = fs::remove_file(meta_path(t));
            let _ = fs::remove_file(p.with_extension("name"));
            let _ = fs::remove_file(p.with_extension("flat"));
            let _ = fs::remove_file(p.with_extension("scans"));
            if let Err(e) = fs::remove_file(&p) {
                code = fail(format!("{}: {e}", p.display()));
                continue;
            }
            println!("Untagged: {t}");
        }
        if targets.len() == siblings.len() {
            println!("Deleted: sha256:{}", m.id);
        }
    }
    code
}

// ---- save, import ----------------------------------------------------------------------------

/// A `docker save` archive of the images as Docker 25 writes it: an OCI image layout
/// (`index.json`, `blobs/sha256`) with the `manifest.json` and `repositories` of older Docker.
pub fn save_tar(names: &[String]) -> Result<Vec<u8>, String> {
    let mut w = tar::Writer::default();
    let mut seen: Vec<String> = Vec::new();
    let mut put = |w: &mut tar::Writer, path: String, data: &[u8]| {
        if !seen.contains(&path) {
            seen.push(path.clone());
            w.write(&tar::Item {
                path,
                kind: tar::FILE,
                mode: 0o644,
                data: data.to_vec(),
                ..tar::Item::default()
            });
        }
    };
    put(
        &mut w,
        "oci-layout".into(),
        br#"{"imageLayoutVersion":"1.0.0"}"#,
    );
    // Each image once, with every name it was asked by.
    let mut saved: Vec<Saved> = Vec::new();
    for n in names {
        let full = resolve(n)?;
        let bytes = fs::read(store::image_path(&full)).map_err(|e| e.to_string())?;
        let (config, layers) = image::blobs(&bytes)?;
        // Asked by name: that name only. Asked by ID: every name the image has.
        let tags: Vec<String> = if store::name_full(n) == full {
            vec![full.clone()]
        } else {
            let id = meta(&full)?.id;
            store::list()
                .unwrap_or_default()
                .into_iter()
                .filter(|t| meta(t).is_ok_and(|m| m.id == id))
                .collect()
        };
        let mut blob = |w: &mut tar::Writer, data: &[u8]| {
            let hex = sha256::hex(data);
            put(w, format!("blobs/sha256/{hex}"), data);
            (hex, data.len())
        };
        let config = blob(&mut w, &config);
        let layers = layers.iter().map(|l| blob(&mut w, l)).collect::<Vec<_>>();
        let manifest = json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "config": descriptor("application/vnd.oci.image.config.v1+json", &config),
            "layers": layers
                .iter()
                .map(|l| descriptor("application/vnd.oci.image.layer.v1.tar", l))
                .collect::<Vec<_>>(),
        });
        let manifest = blob(&mut w, manifest.to_string().as_bytes());
        match saved.iter_mut().find(|s| s.manifest == manifest) {
            Some(s) => {
                for t in tags {
                    if !s.tags.contains(&t) {
                        s.tags.push(t);
                    }
                }
            }
            None => saved.push(Saved {
                manifest,
                config,
                layers,
                tags,
            }),
        }
    }
    let mut index = Vec::new();
    let mut repositories = serde_json::Map::new();
    for image in &saved {
        let mut entry = descriptor(
            "application/vnd.oci.image.manifest.v1+json",
            &image.manifest,
        );
        if image.tags.is_empty() {
            index.push(entry.clone());
        }
        for tag in &image.tags {
            let (name, version) = tag_of(tag);
            entry["annotations"] = json!({
                "io.containerd.image.name": canonical(tag),
                "org.opencontainers.image.ref.name": version,
            });
            index.push(entry.clone());
            let last = image.layers.last().map_or("", |l| l.0.as_str());
            let versions = repositories.entry(name).or_insert_with(|| json!({}));
            versions[version] = json!(last);
        }
    }
    let index = json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.index.v1+json",
        "manifests": index,
    });
    put(&mut w, "index.json".into(), index.to_string().as_bytes());
    let blob = |hex: &str| format!("blobs/sha256/{hex}");
    let manifest: Vec<Value> = saved
        .iter()
        .map(|i| {
            json!({
                "Config": blob(&i.config.0),
                "RepoTags": i.tags,
                "Layers": i.layers.iter().map(|l| blob(&l.0)).collect::<Vec<_>>(),
            })
        })
        .collect();
    put(
        &mut w,
        "manifest.json".into(),
        Value::Array(manifest).to_string().as_bytes(),
    );
    put(
        &mut w,
        "repositories".into(),
        Value::Object(repositories).to_string().as_bytes(),
    );
    Ok(w.close())
}

/// An image being saved; each blob as `(sha256, size)`.
struct Saved {
    manifest: (String, usize),
    config: (String, usize),
    layers: Vec<(String, usize)>,
    tags: Vec<String>,
}

fn descriptor(kind: &str, blob: &(String, usize)) -> Value {
    json!({"mediaType": kind, "digest": format!("sha256:{}", blob.0), "size": blob.1})
}

/// `name:tag` apart; the port of a registry is not a tag.
fn tag_of(full: &str) -> (&str, &str) {
    match full.rsplit_once(':') {
        Some((name, tag)) if !tag.contains('/') => (name, tag),
        _ => (full, "latest"),
    }
}

/// The name with its registry, as containerd writes it (`docker.io/library/name:tag`).
fn canonical(name: &str) -> String {
    match name.split_once('/') {
        Some((host, _)) if host.contains(['.', ':']) || host == "localhost" => name.to_string(),
        Some(_) => format!("docker.io/{name}"),
        None => format!("docker.io/library/{name}"),
    }
}

pub fn save(args: &[String]) -> i32 {
    let (flags, ops) = split_flags(args, &["-o", "--output"]);
    if let Err(e) = unknown(&flags, &["-o", "--output"]) {
        return fail(e);
    }
    if ops.is_empty() {
        return fail("save needs at least one image");
    }
    match save_tar(&ops) {
        Ok(b) => match val(&flags, &["-o", "--output"]) {
            Some(f) => fs::write(f, b).map_or_else(|e| fail(format!("{f}: {e}")), |()| 0),
            None => std::io::stdout().write_all(&b).map_or(1, |()| 0),
        },
        Err(e) => fail(e),
    }
}

/// Applies a Dockerfile instruction (`CMD ["x"]`, `ENV A=1`...) to a configuration, as `import -c` and
/// `commit -c` do.
pub fn apply_change(cfg: &mut image::Config, change: &str) -> Result<(), String> {
    let (inst, rest) = change
        .trim()
        .split_once(char::is_whitespace)
        .unwrap_or((change.trim(), ""));
    let rest = rest.trim();
    let list = |r: &str| -> Vec<String> {
        serde_json::from_str::<Vec<String>>(r)
            .unwrap_or_else(|_| vec!["/bin/sh".into(), "-c".into(), r.to_string()])
    };
    match inst.to_ascii_uppercase().as_str() {
        "CMD" => cfg.cmd = list(rest),
        "ENTRYPOINT" => {
            cfg.entrypoint = list(rest);
            cfg.cmd = Vec::new();
        }
        "ENV" => {
            let pairs: Vec<(String, String)> = if rest.contains('=') {
                rest.split_whitespace()
                    .filter_map(|x| {
                        x.split_once('=')
                            .map(|(k, v)| (k.to_string(), v.trim_matches('"').to_string()))
                    })
                    .collect()
            } else {
                let (k, v) = rest
                    .split_once(char::is_whitespace)
                    .ok_or("ENV without a value")?;
                vec![(k.to_string(), v.trim().to_string())]
            };
            for (k, v) in pairs {
                cfg.env.retain(|(c, _)| *c != k);
                cfg.env.push((k, v));
            }
        }
        "WORKDIR" => cfg.workdir = rest.to_string(),
        "USER" => cfg.user = rest.to_string(),
        "EXPOSE" => {
            for p in rest.split_whitespace() {
                let e = if p.contains('/') {
                    p.to_string()
                } else {
                    format!("{p}/tcp")
                };
                if !cfg.exposed.contains(&e) {
                    cfg.exposed.push(e);
                }
            }
        }
        "VOLUME" => {
            for v in serde_json::from_str::<Vec<String>>(rest)
                .unwrap_or_else(|_| rest.split_whitespace().map(str::to_string).collect())
            {
                if !cfg.volumes.contains(&v) {
                    cfg.volumes.push(v);
                }
            }
        }
        "LABEL" => {
            for x in rest.split_whitespace() {
                let (k, v) = x.split_once('=').unwrap_or((x, ""));
                cfg.labels.retain(|(c, _)| c != k);
                cfg.labels
                    .push((k.to_string(), v.trim_matches('"').to_string()));
            }
        }
        "STOPSIGNAL" => cfg.stop_signal = rest.to_string(),
        "ONBUILD" => cfg.onbuild.push(rest.to_string()),
        other => return Err(format!("--change: unsupported instruction {other}")),
    }
    Ok(())
}

pub fn import(args: &[String]) -> i32 {
    let (flags, ops) = split_flags(args, &["-c", "--change", "-m", "--message", "--platform"]);
    if let Err(e) = unknown(&flags, &["-c", "--change", "-m", "--message", "--platform"]) {
        return fail(e);
    }
    let Some(src) = ops.first() else {
        return fail("usage: import [OPTIONS] file|URL|- [REPOSITORY[:TAG]]");
    };
    let raw = if src == "-" {
        let mut b = Vec::new();
        std::io::Read::read_to_end(&mut std::io::stdin(), &mut b)
            .map(|_| b)
            .map_err(|e| e.to_string())
    } else if src.starts_with("http://") || src.starts_with("https://") {
        crate::registry::fetch(src)
    } else {
        fs::read(src).map_err(|e| format!("{src}: {e}"))
    };
    let result = raw
        .and_then(|b| image::decompress(&b).map(std::borrow::Cow::into_owned))
        .and_then(|layer| {
            tar::read(&layer).map_err(|e| format!("not a tar archive: {e}"))?;
            let mut cfg = image::Config::default();
            for (k, v) in &flags {
                if matches!(k.as_str(), "-c" | "--change") {
                    apply_change(&mut cfg, v.as_deref().unwrap_or(""))?;
                }
            }
            cfg.history = vec![image::History {
                created_by: "import".into(),
                comment: val(&flags, &["-m", "--message"])
                    .unwrap_or("Imported from -")
                    .to_string(),
                ..image::History::default()
            }];
            let name = ops
                .get(1)
                .cloned()
                .unwrap_or_else(|| "import:latest".into());
            let packed = image::pack(&layer, &cfg, Some(&store::name_full(&name)));
            store::keep(&name, &packed)?;
            Ok(image::read_bytes(&packed)?.id)
        });
    match result {
        Ok(id) => {
            println!("sha256:{id}");
            0
        }
        Err(e) => fail(e),
    }
}

// ---- history, inspect, prune --------------------------------------------------------------------

pub fn history(args: &[String]) -> i32 {
    // `--human=false`: sizes in bytes.
    let bytes = args.iter().any(|a| a == "--human=false" || a == "-H=false");
    let args: Vec<String> = args
        .iter()
        .filter(|a| !a.starts_with("--human=") && !a.starts_with("-H="))
        .cloned()
        .collect();
    let (flags, ops) = split_flags(&args, &["--format"]);
    if let Err(e) = unknown(
        &flags,
        &["-H", "--human", "--no-trunc", "-q", "--quiet", "--format"],
    ) {
        return fail(e);
    }
    let [arg] = ops.as_slice() else {
        return fail("history needs one image");
    };
    let r = resolve(arg).and_then(|full| {
        let path = store::image_path(&full);
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let sizes: Vec<u64> = image::blobs(&bytes)?
            .1
            .iter()
            .map(|l| l.len() as u64)
            .collect();
        Ok((sizes, image::read_bytes(&bytes)?))
    });
    let (sizes, img) = match r {
        Ok(x) => x,
        Err(e) => return fail(e),
    };
    let no_trunc = has(&flags, &["--no-trunc"]);
    let hist: Vec<image::History> = if img.config.history.is_empty() {
        vec![image::History {
            created: img.config.created.clone(),
            created_by: "<missing>".into(),
            ..image::History::default()
        }]
    } else {
        img.config.history.clone()
    };
    // Each entry that made a layer has that layer's size. A history that does not say which
    // entries those are gives the whole image to one of them.
    let n = hist.len();
    let mut of_entry = vec![0; n];
    let made: Vec<usize> = (0..n).filter(|&i| !hist[i].empty_layer).collect();
    if made.len() == sizes.len() {
        for (&i, size) in made.iter().zip(sizes) {
            of_entry[i] = size;
        }
    } else {
        of_entry[made.last().copied().unwrap_or(n - 1)] = img.size;
    }
    let mut out = Vec::new();
    for (i, h) in hist.iter().enumerate().rev() {
        let id = if i + 1 == n {
            short(&img.id)
        } else {
            "<missing>".to_string()
        };
        let created = if h.created.is_empty() {
            &img.config.created
        } else {
            &h.created
        };
        let by = if no_trunc || h.created_by.chars().count() <= 45 {
            h.created_by.clone()
        } else {
            format!("{}...", h.created_by.chars().take(42).collect::<String>())
        };
        out.push(json!({
            "ID": if no_trunc && i + 1 == n { format!("sha256:{}", img.id) } else { id },
            "CreatedSince": ago(created),
            "CreatedAt": created,
            "CreatedBy": by,
            "Size": if bytes { of_entry[i].to_string() } else { human(of_entry[i]) },
            "Comment": h.comment,
        }));
    }
    if has(&flags, &["-q", "--quiet"]) {
        out.iter()
            .for_each(|r| println!("{}", r["ID"].as_str().unwrap_or("")));
        return 0;
    }
    let fmt = val(&flags, &["--format"])
        .unwrap_or("table {{.ID}}\t{{.CreatedSince}}\t{{.CreatedBy}}\t{{.Size}}\t{{.Comment}}");
    let heads = [
        ("ID", "IMAGE"),
        ("CreatedSince", "CREATED"),
        ("CreatedAt", "CREATED AT"),
        ("CreatedBy", "CREATED BY"),
        ("Size", "SIZE"),
        ("Comment", "COMMENT"),
    ];
    match template::rows(fmt, &out, &heads) {
        Ok(t) => {
            print!("{t}");
            0
        }
        Err(e) => fail(e),
    }
}

/// Docker-shaped JSON of an image.
/// What the stored image says about how to run it.
pub fn config(arg: &str) -> Result<image::Config, String> {
    image::config_at(&store::image_path(&resolve(arg)?))
}

pub fn inspect_json(arg: &str) -> Result<Value, String> {
    let full = resolve(arg)?;
    let bytes = fs::read(store::image_path(&full)).map_err(|e| e.to_string())?;
    let img = image::read_bytes(&bytes)?;
    let (_, layers) = image::blobs(&bytes)?;
    let cfg = &img.config;
    let map = |l: &[(String, String)]| -> Value {
        Value::Object(
            l.iter()
                .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                .collect(),
        )
    };
    let set = |l: &[String]| -> Value {
        if l.is_empty() {
            Value::Null
        } else {
            // Go prints map keys sorted.
            let mut keys: Vec<&String> = l.iter().collect();
            keys.sort();
            Value::Object(keys.into_iter().map(|k| (k.clone(), json!({}))).collect())
        }
    };
    let tags: Vec<String> = store::list()
        .unwrap_or_default()
        .into_iter()
        .filter(|n| meta(n).is_ok_and(|m| m.id == img.id))
        .collect();
    let mut config = json!({
        "Cmd": cfg.cmd,
        "Entrypoint": cfg.entrypoint,
        "Env": cfg.env.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>(),
        "WorkingDir": cfg.workdir,
        "User": cfg.user,
        "Labels": if cfg.labels.is_empty() { Value::Null } else { map(&cfg.labels) },
        "ExposedPorts": set(&cfg.exposed),
        "Volumes": set(&cfg.volumes),
        "OnBuild": if cfg.onbuild.is_empty() { Value::Null } else { json!(cfg.onbuild) },
    });
    if !cfg.stop_signal.is_empty() {
        config["StopSignal"] = json!(cfg.stop_signal);
    }
    if let Some(h) = &cfg.health {
        let test: Vec<String> = std::iter::once("CMD".to_string())
            .chain(h.test.clone())
            .collect();
        config["Healthcheck"] = json!({
            "Test": test,
            "Interval": h.interval.as_nanos() as u64,
            "Timeout": h.time.as_nanos() as u64,
            "StartPeriod": h.start.as_nanos() as u64,
            "Retries": h.attempts,
        });
    }
    Ok(json!({
        "Id": format!("sha256:{}", img.id),
        "RepoTags": tags,
        "RepoDigests": repo_digest(&full).map_or_else(Vec::new, |d| vec![format!("{}@{d}", split_name(&full).0)]),
        "Parent": "",
        "Comment": "",
        "Created": cfg.created,
        "Author": cfg.author,
        "Architecture": "amd64",
        "Os": "linux",
        "Size": img.size,
        "VirtualSize": img.size,
        "Config": config,
        "RootFS": {"Type": "layers", "Layers": layers.iter().map(|l| format!("sha256:{}", sha256::hex(l))).collect::<Vec<_>>()},
        "Metadata": {"LastTagTime": cfg.created},
    }))
}

/// `image inspect`.
pub fn inspect(args: &[String]) -> i32 {
    let (flags, ops) = split_flags(args, &["-f", "--format"]);
    if let Err(e) = unknown(&flags, &["-f", "--format"]) {
        return fail(e);
    }
    let mut out = Vec::new();
    let mut code = 0;
    for a in &ops {
        match inspect_json(a) {
            Ok(j) => out.push(j),
            Err(e) => code = fail(e),
        }
    }
    match val(&flags, &["-f", "--format"]) {
        Some(f) => {
            for j in &out {
                match template::render(f, j) {
                    Ok(t) => println!("{t}"),
                    Err(e) => code = fail(e),
                }
            }
        }
        None => println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default()),
    }
    code
}

/// `image prune [-a] [-f]`: images no container uses (every name here is a tag, so without `-a`
/// only those with no name at all would go: none).
pub fn prune(args: &[String]) -> i32 {
    let (flags, _) = split_flags(args, &["--filter"]);
    if let Err(e) = unknown(&flags, &["-a", "--all", "-f", "--force", "--filter"]) {
        return fail(e);
    }
    let mut freed = 0u64;
    if has(&flags, &["-a", "--all"]) {
        for n in store::list().unwrap_or_default() {
            let Ok(m) = meta(&n) else { continue };
            if used_by(&n, &m.id).is_some() {
                continue;
            }
            let p = store::image_path(&n);
            let siblings = store::list()
                .unwrap_or_default()
                .iter()
                .filter(|x| meta(x).is_ok_and(|y| y.id == m.id))
                .count();
            let _ = fs::remove_file(meta_path(&n));
            let _ = fs::remove_file(p.with_extension("name"));
            let _ = fs::remove_file(p.with_extension("flat"));
            let _ = fs::remove_file(p.with_extension("scans"));
            if fs::remove_file(&p).is_ok() {
                println!("Untagged: {n}");
                if siblings == 1 {
                    println!("Deleted: sha256:{}", m.id);
                    freed += m.size;
                }
            }
        }
    }
    println!("\nTotal reclaimed space: {}", human(freed));
    0
}

/// `commit [-a author] [-m message] [-c change] [-p] CONTAINER [REPOSITORY[:TAG]]`: the container's
/// file system (read from the running container) becomes the only layer of a new image.
pub fn commit(args: &[String]) -> i32 {
    let known = [
        "-a",
        "--author",
        "-m",
        "--message",
        "-c",
        "--change",
        "-p",
        "--pause",
    ];
    let (flags, ops) = split_flags(
        args,
        &["-a", "--author", "-m", "--message", "-c", "--change"],
    );
    if let Err(e) = unknown(&flags, &known) {
        return fail(e);
    }
    let Some(target) = ops.first() else {
        return fail("usage: commit [OPTIONS] CONTAINER [REPOSITORY[:TAG]]");
    };
    let r = crate::engine::target(target).and_then(|name| {
        let layer = crate::engine::dump_of(&name)?;
        let state = c::read(&name);
        let base = state
            .get("image")
            .and_then(|i| resolve(i).ok())
            .and_then(|f| image::read(&store::image_path(&f)).ok())
            .map(|i| i.config)
            .unwrap_or_default();
        let mut cfg = base.clone();
        if let Ok(text) = fs::read_to_string(c::dir(&name).join("compose.json"))
            && let Ok(m) = crate::compose::parse(&text)
        {
            let e = image::effective(&base, Some(&m));
            cfg.entrypoint = e.entrypoint;
            cfg.cmd = e.cmd;
            cfg.env = e.env;
            cfg.health = e.health;
            if e.workdir != "/" {
                cfg.workdir = e.workdir;
            }
            cfg.user = e.user;
        }
        for (k, v) in &flags {
            if matches!(k.as_str(), "-c" | "--change") {
                apply_change(&mut cfg, v.as_deref().unwrap_or(""))?;
            }
        }
        if let Some(a) = val(&flags, &["-a", "--author"]) {
            cfg.author = a.to_string();
        }
        cfg.created = crate::engine::iso8601(c::now());
        // The previous history stays as metadata; the new layer is the whole file system.
        for h in &mut cfg.history {
            h.empty_layer = true;
        }
        cfg.history.push(image::History {
            created: cfg.created.clone(),
            created_by: "commit".into(),
            comment: val(&flags, &["-m", "--message"]).unwrap_or("").to_string(),
            empty_layer: false,
        });
        let name_out = ops.get(1).cloned();
        let packed = image::pack(
            &layer,
            &cfg,
            name_out.as_deref().map(store::name_full).as_deref(),
        );
        let img = image::read_bytes(&packed)?;
        if let Some(n) = &name_out {
            store::keep(n, &packed)?;
        } else {
            // Docker keeps an unnamed image; the store keeps names only, so the ID is the name.
            store::keep(&format!("sha256:{}", img.id), &packed)?;
        }
        Ok(img.id)
    });
    match r {
        Ok(id) => {
            println!("sha256:{id}");
            0
        }
        Err(e) => fail(e),
    }
}

// ---- registry: login, logout, push, search --------------------------------------------------------

fn read_line() -> String {
    let mut s = String::new();
    let _ = std::io::stdin().read_line(&mut s);
    s.trim_end_matches(['\r', '\n']).to_string()
}

pub fn login(args: &[String]) -> i32 {
    let (flags, ops) = split_flags(args, &["-u", "--username", "-p", "--password"]);
    if let Err(e) = unknown(
        &flags,
        &["-u", "--username", "-p", "--password", "--password-stdin"],
    ) {
        return fail(e);
    }
    let server = ops
        .first()
        .cloned()
        .unwrap_or_else(|| "docker.io".to_string());
    let user = match val(&flags, &["-u", "--username"]) {
        Some(u) => u.to_string(),
        None => {
            eprint!("Username: ");
            read_line()
        }
    };
    let pass = if has(&flags, &["--password-stdin"]) {
        read_line()
    } else if let Some(p) = val(&flags, &["-p", "--password"]) {
        eprintln!("WARNING! Using --password via the CLI is insecure. Use --password-stdin.");
        p.to_string()
    } else {
        eprint!("Password: ");
        read_line()
    };
    if user.is_empty() || pass.is_empty() {
        return fail("Error: Cannot perform an interactive login from a non TTY device");
    }
    match crate::registry::login(&server, &user, &pass) {
        Ok(()) => {
            println!("Login Succeeded");
            0
        }
        Err(e) => fail(e),
    }
}

pub fn logout(args: &[String]) -> i32 {
    let server = args
        .first()
        .cloned()
        .unwrap_or_else(|| "docker.io".to_string());
    match crate::registry::logout(&server) {
        Ok(true) => {
            println!("Removing login credentials for {server}");
            0
        }
        Ok(false) => {
            println!("Not logged in to {server}");
            0
        }
        Err(e) => fail(e),
    }
}

pub fn push(args: &[String]) -> i32 {
    let (flags, ops) = split_flags(args, &["--platform"]);
    if let Err(e) = unknown(
        &flags,
        &[
            "-a",
            "--all-tags",
            "-q",
            "--quiet",
            "--disable-content-trust",
            "--platform",
        ],
    ) {
        return fail(e);
    }
    let names: Vec<String> = if has(&flags, &["-a", "--all-tags"]) {
        let Some(repo) = ops.first() else {
            return fail("push --all-tags needs a repository");
        };
        store::list()
            .unwrap_or_default()
            .into_iter()
            .filter(|n| split_name(n).0 == *repo)
            .collect()
    } else if let [one] = ops.as_slice() {
        vec![store::name_full(one)]
    } else {
        return fail("usage: push [OPTIONS] NAME[:TAG]");
    };
    if names.is_empty() {
        return fail("An image does not exist locally with the tag");
    }
    let quiet = has(&flags, &["-q", "--quiet"]);
    for n in &names {
        let (repo, tag) = split_name(n);
        if !quiet {
            println!("The push refers to repository [{repo}]");
        }
        match crate::registry::push(n) {
            Ok((digest, size)) => println!("{tag}: digest: {digest} size: {size}"),
            Err(e) => return fail(e),
        }
    }
    0
}

pub fn search(args: &[String]) -> i32 {
    let (flags, ops) = split_flags(args, &["--limit", "-f", "--filter", "--format"]);
    if let Err(e) = unknown(
        &flags,
        &["--limit", "-f", "--filter", "--format", "--no-trunc"],
    ) {
        return fail(e);
    }
    let [term] = ops.as_slice() else {
        return fail("usage: search [OPTIONS] TERM");
    };
    let limit = val(&flags, &["--limit"])
        .and_then(|l| l.parse().ok())
        .unwrap_or(25);
    let found = match crate::registry::search(term, limit) {
        Ok(f) => f,
        Err(e) => return fail(e),
    };
    let mut rows: Vec<Value> = found
        .into_iter()
        .map(|(n, d, s, o)| {
            json!({"Name": n, "Description": d, "StarCount": s, "IsOfficial": if o { "[OK]" } else { "" }, "IsAutomated": ""})
        })
        .collect();
    for (k, v) in &flags {
        if matches!(k.as_str(), "-f" | "--filter") {
            let f = v.clone().unwrap_or_default();
            match f.split_once('=') {
                Some(("is-official", x)) => {
                    rows.retain(|r| (r["IsOfficial"] == "[OK]") == (x == "true"))
                }
                Some(("stars", x)) => {
                    let min = x.parse::<u64>().unwrap_or(0);
                    rows.retain(|r| r["StarCount"].as_u64().unwrap_or(0) >= min);
                }
                Some(("is-automated", x)) => rows.retain(|r| {
                    (x == "true") == r["IsAutomated"].as_str().is_some_and(|s| !s.is_empty())
                }),
                _ => return fail(format!("invalid filter '{f}'")),
            }
        }
    }
    if !has(&flags, &["--no-trunc"]) {
        for r in &mut rows {
            let d = r["Description"].as_str().unwrap_or("").to_string();
            if d.chars().count() > 45 {
                r["Description"] = json!(format!("{}...", d.chars().take(42).collect::<String>()));
            }
        }
    }
    let fmt = val(&flags, &["--format"]).unwrap_or(
        "table {{.Name}}	{{.Description}}	{{.StarCount}}	{{.IsOfficial}}	{{.IsAutomated}}",
    );
    let heads = [
        ("Name", "NAME"),
        ("Description", "DESCRIPTION"),
        ("StarCount", "STARS"),
        ("IsOfficial", "OFFICIAL"),
        ("IsAutomated", "AUTOMATED"),
    ];
    match template::rows(fmt, &rows, &heads) {
        Ok(t) => {
            print!("{t}");
            0
        }
        Err(e) => fail(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_sizes_and_times() {
        assert_eq!(split_name("alpine:3.20"), ("alpine".into(), "3.20".into()));
        assert_eq!(
            split_name("host:5000/a/b"),
            ("host:5000/a/b".into(), "latest".into())
        );
        assert_eq!(human(999), "999B");
        assert_eq!(human(5_600_000), "5.6MB");
        assert_eq!(human(13_340_000), "13.3MB");
        assert_eq!(human(1_234_000_000), "1.23GB");
        assert_eq!(parse_time("1970-01-02T00:00:00Z"), Some(86400));
        assert_eq!(parse_time("2024-02-29T12:30:15.123Z"), Some(1_709_209_815));
        assert!(glob("a*c", "abbbc") && !glob("a?c", "abbc"));
    }
}
