//! Docker's `volume`, `network`, `system`, `version`, `info` and `events` commands.
//!
//! * A volume is a folder `ELFO_HOME/volumes/<name>`; what Docker keeps about it (driver, labels,
//!   options, creation time) is in `ELFO_HOME/meta/volumes/<name>.json`.
//! * A network is `ELFO_HOME/meta/networks/<name>.json`. Which containers are on it lives in each
//!   container's spec (`networks`), so there is a single source of truth. Containers on user
//!   networks resolve each other by name (`/etc/hosts` of the guest is refreshed while they run).
//! * Every change is also written to `ELFO_HOME/events.jsonl`, which `events` reads.

use crate::engine::{daemon, fail, has, iso8601, split_flags, unknown, val};
use crate::images::human;
use crate::{containers as c, sha256, status, store, template};
use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

fn nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
}

/// 64 hexadecimal digits that will not repeat.
pub fn random_id(seed: &str) -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    sha256::hex(format!("{seed}/{}/{}/{n}", nanos(), std::process::id()).as_bytes())
}

fn meta_dir(kind: &str) -> PathBuf {
    store::home().join("meta").join(kind)
}

fn read_json(p: &std::path::Path) -> Option<Value> {
    serde_json::from_str(&fs::read_to_string(p).ok()?).ok()
}

fn write_json(p: &std::path::Path, v: &Value) -> Result<(), String> {
    if let Some(d) = p.parent() {
        fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    fs::write(p, v.to_string()).map_err(|e| format!("{}: {e}", p.display()))
}

fn is_label(s: &str) -> Result<(String, String), String> {
    let (k, v) = s.split_once('=').unwrap_or((s, ""));
    if k.is_empty() {
        return Err(format!("invalid label: {s}"));
    }
    Ok((k.to_string(), v.to_string()))
}

fn labels_of(
    flags: &[(String, Option<String>)],
    names: &[&str],
) -> Result<Map<String, Value>, String> {
    let mut m = Map::new();
    for (k, v) in flags {
        if names.contains(&k.as_str()) {
            let (a, b) = is_label(v.as_deref().unwrap_or(""))?;
            m.insert(a, Value::String(b));
        }
    }
    Ok(m)
}

fn size_of(p: &std::path::Path) -> u64 {
    let Ok(md) = fs::symlink_metadata(p) else {
        return 0;
    };
    if md.is_dir() {
        fs::read_dir(p)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| size_of(&e.path()))
            .sum()
    } else {
        md.len()
    }
}

// ---- events --------------------------------------------------------------------------------

fn events_file() -> PathBuf {
    store::home().join("events.jsonl")
}

/// Appends an event (`type`: container, image, volume, network; `action`: create, start, die, ...).
pub fn emit(kind: &str, action: &str, id: &str, attrs: &[(&str, &str)]) {
    let a: Map<String, Value> = attrs
        .iter()
        .map(|(k, v)| ((*k).to_string(), Value::String((*v).to_string())))
        .collect();
    let t = nanos();
    let mut ev = json!({
        "status": action,
        "id": id,
        "Type": kind,
        "Action": action,
        "Actor": {"ID": id, "Attributes": a},
        "scope": "local",
        "time": (t / 1_000_000_000) as u64,
        "timeNano": t as u64,
    });
    if kind == "container" {
        ev["from"] = attrs
            .iter()
            .find(|(k, _)| *k == "image")
            .map_or(Value::Null, |(_, v)| json!(v));
    }
    use std::io::Write;
    if let Some(d) = events_file().parent() {
        let _ = fs::create_dir_all(d);
    }
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(events_file())
    {
        // In one write: processes append at once, and pieces of their lines would mix.
        let _ = f.write_all(format!("{ev}\n").as_bytes());
    }
}

/// An event of a container, with its image and name as attributes.
pub fn container_event(name: &str, action: &str) {
    container_event_with(name, action, &[]);
}

/// The attributes of a container event are its image, name and labels, as in Docker.
pub fn container_event_with(name: &str, action: &str, extra: &[(&str, &str)]) {
    let st = c::read(name);
    let id = st.get("id").cloned().unwrap_or_default();
    let labels = crate::engine::pairs(&crate::engine::service_doc(name)["labels"]);
    let mut attrs: Vec<(&str, &str)> = vec![
        ("image", st.get("image").map_or("", String::as_str)),
        ("name", name),
    ];
    attrs.extend(labels.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    attrs.extend_from_slice(extra);
    emit("container", action, &id, &attrs);
}

/// Seconds (optionally fractional) since 1970 from `--since`/`--until`: a timestamp, an RFC 3339
/// time or a duration (`10m`, `1h30m`) counted back from now.
pub fn when(s: &str) -> Option<f64> {
    if let Ok(v) = s.parse::<f64>() {
        return Some(v);
    }
    if let Some(t) = crate::images::parse_time(s) {
        return Some(t as f64);
    }
    let mut secs = 0.0;
    let mut num = String::new();
    let mut any = false;
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch.is_ascii_digit() || ch == '.' {
            num.push(ch);
            continue;
        }
        let n: f64 = num.parse().ok()?;
        num.clear();
        let unit = match ch {
            'h' => 3600.0,
            'm' if chars.peek() == Some(&'s') => {
                chars.next();
                0.001
            }
            'm' => 60.0,
            's' => 1.0,
            'd' => 86400.0,
            _ => return None,
        };
        secs += n * unit;
        any = true;
    }
    (any && num.is_empty()).then(|| nanos() as f64 / 1e9 - secs)
}

fn event_matches(ev: &Value, filters: &[(String, String)]) -> bool {
    let attrs = &ev["Actor"]["Attributes"];
    let mut by_key: Vec<(&str, Vec<&str>)> = Vec::new();
    for (k, v) in filters {
        match by_key.iter_mut().find(|(x, _)| x == k) {
            Some((_, l)) => l.push(v),
            None => by_key.push((k, vec![v])),
        }
    }
    by_key.iter().all(|(k, wanted)| {
        wanted.iter().any(|w| match *k {
            "type" => ev["Type"] == *w,
            "event" => ev["Action"] == *w,
            "image" => attrs["image"] == *w,
            "container" => {
                attrs["name"] == *w || ev["id"].as_str().is_some_and(|i| i.starts_with(w))
            }
            "volume" | "network" => ev["Type"] == *k && (attrs["name"] == *w || ev["id"] == *w),
            "label" => match w.split_once('=') {
                Some((a, b)) => attrs[a] == b,
                None => attrs.get(*w).is_some(),
            },
            "scope" => ev["scope"] == *w,
            _ => true,
        })
    })
}

fn event_text(ev: &Value) -> String {
    let t = ev["timeNano"].as_u64().unwrap_or(0);
    let stamp = format!(
        "{}.{:09}Z",
        iso8601(t / 1_000_000_000).trim_end_matches('Z'),
        t % 1_000_000_000
    );
    let attrs: Vec<String> = ev["Actor"]["Attributes"]
        .as_object()
        .map(|m| {
            let mut v: Vec<(&String, &Value)> = m.iter().collect();
            v.sort_by_key(|(k, _)| (*k).clone());
            v.iter()
                .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or("")))
                .collect()
        })
        .unwrap_or_default();
    format!(
        "{stamp} {} {} {}{}",
        ev["Type"].as_str().unwrap_or(""),
        ev["Action"].as_str().unwrap_or(""),
        ev["id"].as_str().unwrap_or(""),
        if attrs.is_empty() {
            String::new()
        } else {
            format!(" ({})", attrs.join(", "))
        }
    )
}

/// `events [--since T] [--until T] [-f filter] [--format F]`: the past ones, then the new ones until
/// `--until` (or forever).
pub fn events(args: &[String]) -> i32 {
    let (flags, _) = split_flags(args, &["--since", "--until", "-f", "--filter", "--format"]);
    if let Err(e) = unknown(
        &flags,
        &["--since", "--until", "-f", "--filter", "--format"],
    ) {
        return fail(e);
    }
    let mut filters = Vec::new();
    for (k, v) in &flags {
        if matches!(k.as_str(), "-f" | "--filter") {
            let f = v.clone().unwrap_or_default();
            let Some((a, b)) = f.split_once('=') else {
                return fail(format!("bad format of filter (expected name=value): {f}"));
            };
            filters.push((a.to_string(), b.to_string()));
        }
    }
    let parse = |names: &[&str]| -> Result<Option<f64>, String> {
        match val(&flags, names) {
            None => Ok(None),
            Some(s) => when(s)
                .map(Some)
                .ok_or_else(|| format!("failed to parse {s} as time")),
        }
    };
    let (since, until) = match (parse(&["--since"]), parse(&["--until"])) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => return fail(e),
    };
    let format = val(&flags, &["--format"]).map(str::to_string);
    let mut offset = 0usize;
    let start = c::now() as f64;
    let mut first = true;
    loop {
        let text = fs::read_to_string(events_file()).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        // Without --since only what happens from now on is shown.
        if first && since.is_none() {
            offset = lines.len();
        }
        first = false;
        for l in lines.iter().skip(offset) {
            let Ok(ev) = serde_json::from_str::<Value>(l) else {
                continue;
            };
            let t = ev["timeNano"].as_f64().unwrap_or(0.0) / 1e9;
            if since.is_some_and(|s| t < s) || until.is_some_and(|u| t > u) {
                continue;
            }
            if !event_matches(&ev, &filters) {
                continue;
            }
            match format.as_deref() {
                None => println!("{}", event_text(&ev)),
                Some("json") | Some("{{json .}}") => println!("{ev}"),
                Some(f) => match template::render(f, &ev) {
                    Ok(t) => println!("{t}"),
                    Err(e) => return fail(e),
                },
            }
        }
        offset = lines.len();
        if until.is_some_and(|u| nanos() as f64 / 1e9 >= u) {
            return 0;
        }
        let _ = start;
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

// ---- volumes -------------------------------------------------------------------------------

fn volume_meta(name: &str) -> Value {
    read_json(&meta_dir("volumes").join(format!("{name}.json"))).unwrap_or_else(|| {
        let created = fs::metadata(store::home().join("volumes").join(name))
            .and_then(|m| m.created())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        json!({"driver": "local", "labels": {}, "options": {}, "created": iso8601(created)})
    })
}

fn volume_names() -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(store::home().join("volumes"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    v.sort();
    v
}

fn volume_row(name: &str) -> Value {
    let m = volume_meta(name);
    let path = store::home().join("volumes").join(name);
    json!({
        "CreatedAt": m["created"],
        "Driver": m["driver"],
        "Labels": m["labels"],
        "Mountpoint": path.to_string_lossy(),
        "Name": name,
        "Options": if m["options"].as_object().is_some_and(|o| o.is_empty()) { Value::Null } else { m["options"].clone() },
        "Scope": "local",
    })
}

/// Moves an anonymous volume to a fresh name (its content stays).
pub fn detach_volume(name: &str) {
    let from = store::home().join("volumes").join(name);
    if !from.exists() {
        return;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let fresh = crate::sha256::hex(format!("{name} {now}").as_bytes());
    if fs::rename(&from, store::home().join("volumes").join(&fresh)).is_ok() {
        let meta = meta_dir("volumes");
        let _ = fs::rename(
            meta.join(format!("{name}.json")),
            meta.join(format!("{fresh}.json")),
        );
    }
}

/// Deletes a volume's folder and its record.
pub fn remove_volume_files(name: &str) {
    let _ = crate::bulk::remove_tree(&store::home().join("volumes").join(name));
    let _ = fs::remove_file(meta_dir("volumes").join(format!("{name}.json")));
}

/// The containers (any state) that mount the volume.
pub fn volume_users(name: &str) -> Vec<String> {
    let path = store::home().join("volumes").join(name);
    let mounts = |file: PathBuf| {
        let services = fs::read_to_string(file).ok().and_then(|text| {
            let doc = crate::yaml::parse(&text).ok()?;
            doc.map()?.iter().find(|(k, _)| k == "services").cloned()
        });
        let services = services.as_ref().and_then(|(_, v)| v.map());
        (services.unwrap_or_default().iter())
            .filter_map(|(_, s)| s.map()?.iter().find(|(k, _)| k == "volumes")?.1.list())
            .flatten()
            .any(|v| is_of(v, name, &path))
    };
    c::names()
        .into_iter()
        .filter(|n| {
            c::anonymous_volumes(n).iter().any(|v| v == name)
                || mounts(c::dir(n).join("compose.json"))
                || c::spec(n).get("file").is_some_and(|f| mounts(f.into()))
        })
        .collect()
}

/// Whether an entry of the `volumes` of a service mounts the volume `name`, whose folder is
/// `path`: by its name, or as that folder or one in it.
fn is_of(entry: &crate::yaml::Value, name: &str, path: &Path) -> bool {
    use crate::yaml::Value;
    let source = match entry {
        Value::Scalar(s) => match s.strip_prefix(name) {
            Some(rest) if rest.starts_with(':') => return true,
            // The first `:` may be that of the drive.
            _ => s.get(2..).and_then(|r| Some(&s[..2 + r.find(':')?])),
        },
        Value::Map(m) => (m.iter().find(|(k, _)| k == "source")).and_then(|(_, v)| v.text()),
        Value::List(_) => None,
    };
    source.is_some_and(|s| s == name || Path::new(s).starts_with(path))
}

fn anonymous(name: &str) -> bool {
    name.len() == 64 && name.chars().all(|c| c.is_ascii_hexdigit())
}

pub fn volume(args: &[String]) -> i32 {
    let Some((sub, rest)) = args.split_first() else {
        return fail("usage: volume create|ls|inspect|rm|prune");
    };
    match sub.as_str() {
        "create" => volume_create(rest),
        "ls" | "list" => volume_ls(rest),
        "inspect" => volume_inspect(rest),
        "rm" | "remove" => volume_rm(rest),
        "prune" => volume_prune(rest),
        "update" => {
            fail("volume update: only for cluster volumes (Swarm), which Elfo does not have")
        }
        other => fail(format!("unknown command: volume {other}")),
    }
}

fn volume_create(args: &[String]) -> i32 {
    let known = [
        "-d",
        "--driver",
        "--label",
        "-o",
        "--opt",
        "--scope",
        "--group",
        "--type",
        "--availability",
        "--sharing",
        "--limit-bytes",
        "--required-bytes",
        "--secret",
        "--topology-preferred",
        "--topology-required",
    ];
    let (flags, ops) = split_flags(args, &known);
    if let Err(e) = unknown(&flags, &known) {
        return fail(e);
    }
    if ops.len() > 1 {
        return fail("volume create: accepts at most 1 argument");
    }
    let driver = val(&flags, &["-d", "--driver"]).unwrap_or("local");
    if driver != "local" {
        let name = ops.first().map_or("", String::as_str);
        return fail(daemon(format!(
            "create {name}: error looking up volume plugin {driver}: plugin \"{driver}\" not found"
        )));
    }
    let labels = match labels_of(&flags, &["--label"]) {
        Ok(l) => l,
        Err(e) => return fail(e),
    };
    let mut options = Map::new();
    for (k, v) in &flags {
        if matches!(k.as_str(), "-o" | "--opt") {
            let (a, b) = match is_label(v.as_deref().unwrap_or("")) {
                Ok(x) => x,
                Err(e) => return fail(e),
            };
            options.insert(a, Value::String(b));
        }
    }
    if let Err(e) = crate::volume_driver::check(&options) {
        return fail(daemon(e));
    }
    let name = ops.first().cloned().unwrap_or_else(|| random_id("volume"));
    if volume_names().contains(&name) {
        // Same name: Docker returns the existing one (if the driver is the same).
        println!("{name}");
        return 0;
    }
    if let Err(e) = store::volume(&name) {
        return fail(daemon(e));
    }
    let meta = json!({"driver": "local", "labels": labels, "options": options, "created": iso8601(c::now())});
    if let Err(e) = write_json(&meta_dir("volumes").join(format!("{name}.json")), &meta) {
        return fail(e);
    }
    emit("volume", "create", &name, &[("driver", "local")]);
    println!("{name}");
    0
}

/// `key=value` filters of a list command over rows (`name`, `label`, `driver`, ...).
fn filters_of(
    flags: &[(String, Option<String>)],
    names: &[&str],
) -> Result<Vec<(String, String)>, String> {
    let mut v = Vec::new();
    for (k, x) in flags {
        if names.contains(&k.as_str()) {
            let f = x.clone().unwrap_or_default();
            let (a, b) = f
                .split_once('=')
                .ok_or_else(|| format!("bad format of filter (expected name=value): {f}"))?;
            v.push((a.to_string(), b.to_string()));
        }
    }
    Ok(v)
}

fn label_ok(labels: &Value, want: &str) -> bool {
    match want.split_once('=') {
        Some((k, v)) => labels[k].as_str() == Some(v),
        None => labels.get(want).is_some(),
    }
}

fn text_match(have: &str, want: &str) -> bool {
    have.contains(want)
}

fn volume_ls(args: &[String]) -> i32 {
    let known = ["-q", "--quiet", "-f", "--filter", "--format", "--cluster"];
    let (flags, ops) = split_flags(args, &["-f", "--filter", "--format"]);
    if let Err(e) = unknown(&flags, &known) {
        return fail(e);
    }
    if !ops.is_empty() {
        return fail("volume ls: accepts no arguments");
    }
    let filters = match filters_of(&flags, &["-f", "--filter"]) {
        Ok(f) => f,
        Err(e) => return fail(e),
    };
    let mut rows = Vec::new();
    for n in volume_names() {
        let r = volume_row(&n);
        let used = !volume_users(&n).is_empty();
        let mut keep = true;
        for (k, w) in &filters {
            keep &= match k.as_str() {
                "name" => text_match(&n, w),
                "driver" => r["Driver"] == w.as_str(),
                "label" => label_ok(&r["Labels"], w),
                "dangling" => (!used) == matches!(w.as_str(), "true" | "1"),
                "scope" => w == "local",
                "mountpoint" => text_match(r["Mountpoint"].as_str().unwrap_or(""), w),
                other => return fail(format!("invalid filter '{other}'")),
            };
        }
        if keep {
            rows.push(r);
        }
    }
    list_out(
        &flags,
        &rows,
        "table {{.Driver}}\t{{.Name}}",
        &[("Driver", "DRIVER"), ("Name", "VOLUME NAME")],
        "Name",
    )
}

/// Prints rows as Docker lists do: `-q`, `--format` (`json`, `table ...`, a template).
fn list_out(
    flags: &[(String, Option<String>)],
    rows: &[Value],
    default: &str,
    heads: &[(&str, &str)],
    id_field: &str,
) -> i32 {
    if has(flags, &["-q", "--quiet"]) {
        for r in rows {
            println!("{}", r[id_field].as_str().unwrap_or(""));
        }
        return 0;
    }
    let fmt = val(flags, &["--format"]).unwrap_or(default);
    if fmt == "json" {
        rows.iter().for_each(|r| println!("{r}"));
        return 0;
    }
    match template::rows(fmt, rows, heads) {
        Ok(t) => {
            print!("{t}");
            0
        }
        Err(e) => fail(e),
    }
}

/// Inspect output: `[ {...}, ... ]` or a template per item; the exit status is 1 if something is missing.
fn inspect_out(
    flags: &[(String, Option<String>)],
    found: &[Value],
    missing: &[String],
    what: &str,
) -> i32 {
    match val(flags, &["-f", "--format"]) {
        Some(f) => {
            for v in found {
                match template::render(f, v) {
                    Ok(t) => println!("{t}"),
                    Err(e) => return fail(e),
                }
            }
        }
        None => println!(
            "{}",
            serde_json::to_string_pretty(&found).unwrap_or_default()
        ),
    }
    for m in missing {
        eprintln!("Error response from daemon: {what} {m}");
    }
    i32::from(!missing.is_empty())
}

fn volume_inspect(args: &[String]) -> i32 {
    let known = ["-f", "--format"];
    let (flags, ops) = split_flags(args, &known);
    if let Err(e) = unknown(&flags, &known) {
        return fail(e);
    }
    if ops.is_empty() {
        return fail("volume inspect: requires at least 1 argument");
    }
    let names = volume_names();
    let (mut found, mut missing) = (Vec::new(), Vec::new());
    for o in &ops {
        if names.contains(o) {
            found.push(volume_row(o));
        } else {
            missing.push(format!("get {o}: no such volume"));
        }
    }
    inspect_out(&flags, &found, &missing, "")
}

fn volume_rm(args: &[String]) -> i32 {
    let known = ["-f", "--force"];
    let (flags, ops) = split_flags(args, &[]);
    if let Err(e) = unknown(&flags, &known) {
        return fail(e);
    }
    if ops.is_empty() {
        return fail("volume rm: requires at least 1 argument");
    }
    let force = has(&flags, &["-f", "--force"]);
    let mut code = 0;
    for n in &ops {
        if !volume_names().contains(n) {
            if !force {
                code = fail(format!(
                    "Error response from daemon: get {n}: no such volume"
                ));
            }
            continue;
        }
        let users = volume_users(n);
        if !users.is_empty() {
            let ids: Vec<String> = users
                .iter()
                .map(|u| c::read(u).get("id").cloned().unwrap_or_default())
                .collect();
            code = fail(format!(
                "Error response from daemon: remove {n}: volume is in use - [{}]",
                ids.join(", ")
            ));
            continue;
        }
        remove_volume_files(n);
        emit("volume", "destroy", n, &[("driver", "local")]);
        println!("{n}");
    }
    code
}

/// Asks "Are you sure ...?" unless `-f`; false if not confirmed.
pub fn confirm(flags: &[(String, Option<String>)], warning: &str) -> bool {
    if has(flags, &["-f", "--force"]) {
        return true;
    }
    use std::io::Write;
    print!("WARNING! {warning}\nAre you sure you want to continue? [y/N] ");
    let _ = std::io::stdout().flush();
    let mut s = String::new();
    let _ = std::io::stdin().read_line(&mut s);
    matches!(s.trim(), "y" | "Y" | "yes" | "Yes" | "YES")
}

fn volume_prune(args: &[String]) -> i32 {
    let known = ["-a", "--all", "-f", "--force", "--filter"];
    let (flags, ops) = split_flags(args, &["--filter"]);
    if let Err(e) = unknown(&flags, &known) {
        return fail(e);
    }
    if !ops.is_empty() {
        return fail("volume prune: accepts no arguments");
    }
    let all = has(&flags, &["-a", "--all"]);
    let filters = match filters_of(&flags, &["--filter"]) {
        Ok(f) => f,
        Err(e) => return fail(e),
    };
    let what = if all {
        "all volumes"
    } else {
        "anonymous volumes"
    };
    if !confirm(
        &flags,
        &format!("This will remove {what} not used by at least one container."),
    ) {
        return 0;
    }
    let (deleted, reclaimed) = match prune_volumes(all, &filters) {
        Ok(x) => x,
        Err(e) => return fail(e),
    };
    println!("Deleted Volumes:");
    for d in &deleted {
        println!("{d}");
    }
    println!("\nTotal reclaimed space: {}", human(reclaimed));
    0
}

fn prune_volumes(all: bool, filters: &[(String, String)]) -> Result<(Vec<String>, u64), String> {
    let (mut deleted, mut bytes) = (Vec::new(), 0);
    for n in volume_names() {
        if !all && !anonymous(&n) {
            continue;
        }
        let r = volume_row(&n);
        let ok = filters.iter().all(|(k, w)| match k.as_str() {
            "label" => label_ok(&r["Labels"], w),
            "label!" => !label_ok(&r["Labels"], w),
            _ => true,
        });
        if !ok || !volume_users(&n).is_empty() {
            continue;
        }
        let dir = store::home().join("volumes").join(&n);
        bytes += size_of(&dir);
        crate::bulk::remove_tree(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let _ = fs::remove_file(meta_dir("volumes").join(format!("{n}.json")));
        emit("volume", "destroy", &n, &[("driver", "local")]);
        deleted.push(n);
    }
    Ok((deleted, bytes))
}

// ---- networks ------------------------------------------------------------------------------

const BUILTIN: [&str; 3] = ["bridge", "host", "none"];

pub(crate) fn network_names() -> Vec<String> {
    let mut v: Vec<String> = BUILTIN.iter().map(|s| (*s).to_string()).collect();
    let mut user: Vec<String> = fs::read_dir(meta_dir("networks"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter_map(|n| n.strip_suffix(".json").map(str::to_string))
        .collect();
    user.sort();
    v.extend(user);
    v
}

pub fn network_exists(name: &str) -> bool {
    BUILTIN.contains(&name)
        || name == "default"
        || meta_dir("networks").join(format!("{name}.json")).is_file()
}

pub(crate) fn save_network(name: &str, meta: &Value) -> Result<(), String> {
    write_json(&meta_dir("networks").join(format!("{name}.json")), meta)
}

pub(crate) fn network_meta(name: &str) -> Value {
    if let Some(m) = read_json(&meta_dir("networks").join(format!("{name}.json"))) {
        return m;
    }
    let (driver, created) = match name {
        "host" => ("host", 0),
        "none" => ("null", 0),
        _ => ("bridge", 0),
    };
    json!({
        "id": sha256::hex(format!("elfo-builtin-network/{name}").as_bytes()),
        "driver": driver, "internal": false, "attachable": false, "ipv6": false,
        "labels": {}, "options": {}, "created": iso8601(created),
        "subnet": if name == "bridge" { crate::ipam::BRIDGE } else { "" },
        "gateway": if name == "bridge" { "172.17.0.1" } else { "" },
        "auto": true,
    })
}

/// `(network, aliases)` pairs the container is on, from its spec.
pub fn container_networks(name: &str) -> Vec<(String, Vec<String>)> {
    let Some(t) = c::spec(name).get("networks").cloned() else {
        return Vec::new();
    };
    serde_json::from_str::<Value>(&t)
        .ok()
        .and_then(|v| {
            v.as_array().map(|a| {
                a.iter()
                    .filter_map(|e| {
                        Some((
                            e["name"].as_str()?.to_string(),
                            e["aliases"]
                                .as_array()
                                .map(|l| {
                                    l.iter()
                                        .filter_map(|x| x.as_str().map(str::to_string))
                                        .collect()
                                })
                                .unwrap_or_default(),
                        ))
                    })
                    .collect()
            })
        })
        .unwrap_or_default()
}

fn save_container_networks(name: &str, list: &[(String, Vec<String>)]) {
    let v: Vec<Value> = list
        .iter()
        .map(|(n, a)| json!({"name": n, "aliases": a}))
        .collect();
    c::set_spec(name, "networks", &Value::Array(v).to_string());
}

/// The number of the container on the networks, which its ports are published under; given on
/// first use.
pub fn container_index(name: &str) -> Result<u32, String> {
    if let Some(n) = c::spec(name)
        .get("index")
        .and_then(|i| i.parse::<u32>().ok())
    {
        return Ok(n);
    }
    let used: Vec<u32> = c::names()
        .iter()
        .filter_map(|n| c::spec(n).get("index").and_then(|i| i.parse().ok()))
        .collect();
    let free = (1..=16000)
        .find(|i| !used.contains(i))
        .ok_or("at most 16000 containers on networks")?;
    c::set_spec(name, "index", &free.to_string());
    Ok(free)
}

/// Members of a network: the containers (any state) that list it.
fn members(net: &str) -> Vec<String> {
    c::names()
        .into_iter()
        .filter(|n| container_networks(n).iter().any(|(x, _)| x == net))
        .collect()
}

fn network_row(name: &str) -> Value {
    let m = network_meta(name);
    let mut containers = Map::new();
    let list: Vec<String> = members(name)
        .into_iter()
        .filter(|n| c::running(n).is_some())
        .collect();
    let (four, six) = crate::endpoints::pools(name);
    let with_prefix = |a: Option<std::net::IpAddr>, p: Option<crate::endpoints::Pool>| {
        a.zip(p)
            .map_or_else(String::new, |(a, p)| format!("{a}/{}", p.subnet.prefix))
    };
    for n in list {
        let id = c::read(&n).get("id").cloned().unwrap_or_default();
        let v4 = crate::endpoints::address(&n, name, false);
        let v6 = crate::endpoints::address(&n, name, true);
        let mac = crate::endpoints::nics(&n)
            .into_iter()
            .zip(container_networks(&n))
            .find(|(_, (net, _))| net == name)
            .map_or_else(String::new, |(nic, _)| {
                nic.mac.map(|b| format!("{b:02x}")).join(":")
            });
        containers.insert(
            id.clone(),
            json!({
                "Name": n, "EndpointID": sha256::hex(format!("{name}/{id}").as_bytes()),
                "MacAddress": mac, "IPv4Address": with_prefix(v4, four),
                "IPv6Address": with_prefix(v6, six),
            }),
        );
    }
    let mut config = Vec::new();
    for suffix in ["", "6"] {
        let field = |k: &str| m[format!("{k}{suffix}")].as_str().unwrap_or("");
        if field("subnet").is_empty() || suffix == "6" && m["ipv6"] != true {
            continue;
        }
        let mut c = json!({"Subnet": field("subnet"), "Gateway": field("gateway")});
        if !field("ip_range").is_empty() {
            c["IPRange"] = json!(field("ip_range"));
        }
        let aux: Map<String, Value> = m["aux"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, a)| {
                a.as_str()
                    .is_some_and(|a| a.contains(':') == (suffix == "6"))
            })
            .map(|(k, a)| (k.clone(), a.clone()))
            .collect();
        if !aux.is_empty() {
            c["AuxiliaryAddresses"] = Value::Object(aux);
        }
        config.push(c);
    }
    json!({
        "Name": name,
        "Id": m["id"],
        "Created": m["created"],
        "Scope": "local",
        "Driver": m["driver"],
        "EnableIPv6": m["ipv6"],
        "IPAM": {"Driver": "default", "Options": null, "Config": config},
        "Internal": m["internal"],
        "Attachable": m["attachable"],
        "Ingress": false,
        "ConfigFrom": {"Network": ""},
        "ConfigOnly": false,
        "Containers": containers,
        "Options": m["options"],
        "Labels": m["labels"],
        "ID": m["id"].as_str().unwrap_or("").chars().take(12).collect::<String>(),
        "FullID": m["id"],
    })
}

pub fn network(args: &[String]) -> i32 {
    let Some((sub, rest)) = args.split_first() else {
        return fail("usage: network create|ls|inspect|rm|prune|connect|disconnect");
    };
    match sub.as_str() {
        "create" => network_create(rest),
        "ls" | "list" => network_ls(rest),
        "inspect" => network_inspect(rest),
        "rm" | "remove" => network_rm(rest),
        "prune" => network_prune(rest),
        "connect" => network_connect(rest),
        "disconnect" => network_disconnect(rest),
        other => fail(format!("unknown command: network {other}")),
    }
}

fn network_create(args: &[String]) -> i32 {
    let known = [
        "-d",
        "--driver",
        "--internal",
        "--label",
        "-o",
        "--opt",
        "--subnet",
        "--gateway",
        "--ip-range",
        "--ipv6",
        "--ipv4",
        "--attachable",
        "--scope",
        "--ingress",
        "--aux-address",
        "--ipam-driver",
        "--ipam-opt",
        "--config-from",
        "--config-only",
    ];
    let with_value = [
        "-d",
        "--driver",
        "--label",
        "-o",
        "--opt",
        "--subnet",
        "--gateway",
        "--ip-range",
        "--scope",
        "--aux-address",
        "--ipam-driver",
        "--ipam-opt",
        "--config-from",
    ];
    let (flags, ops) = split_flags(args, &with_value);
    if let Err(e) = unknown(&flags, &known) {
        return fail(e);
    }
    let [name] = ops.as_slice() else {
        return fail("network create: requires exactly 1 argument");
    };
    match make_network(name, &flags, &Map::new()) {
        Ok(id) => {
            println!("{id}");
            0
        }
        Err(e) => fail(format!("Error response from daemon: {e}")),
    }
}

/// The options of a macvlan or ipvlan network that must hold one of a few words.
fn check_driver_options(driver: &str, options: &Map<String, Value>) -> Result<(), String> {
    let get = |k: &str| options.get(k).and_then(Value::as_str);
    let one_of = |key: &str, words: &[&str], what: &str, default: &str| match get(key) {
        Some(v) if !words.contains(&v) => Err(format!(
            "requested {driver} {what} '{v}' is not valid, '{default}' mode is the {driver} driver default"
        )),
        _ => Ok(()),
    };
    match driver {
        "macvlan" => one_of(
            "macvlan_mode",
            &["bridge", "private", "vepa", "passthru"],
            "mode",
            "bridge",
        )?,
        "ipvlan" => {
            one_of("ipvlan_mode", &["l2", "l3", "l3s"], "mode", "l2")?;
            one_of(
                "ipvlan_flag",
                &["bridge", "private", "vepa"],
                "flag",
                "bridge",
            )?;
        }
        _ => return Ok(()),
    }
    let Some(parent) = get("parent").filter(|p| !p.is_empty()) else {
        return Ok(());
    };
    let (base, vlan) = parent
        .split_once('.')
        .map_or((parent, None), |(b, v)| (b, Some(v)));
    let known = crate::files::netlink::interfaces()
        .iter()
        .any(|i| i.name == base && i.name != "lo");
    if !known || vlan.is_some_and(|v| !v.parse::<u16>().is_ok_and(|v| (1..=4094).contains(&v))) {
        return Err(format!(
            "invalid subinterface vlan name {parent}, example formatting is eth0.10"
        ));
    }
    Ok(())
}

/// The address fields of a network from `--subnet`, `--gateway`, `--ip-range` and
/// `--aux-address`, checked as Docker's default IPAM driver does.
fn address_fields(
    flags: &[(String, Option<String>)],
    ipv6: bool,
    ipv4: bool,
) -> Result<Map<String, Value>, String> {
    use crate::ipam::Cidr;
    let all = |name: &str| -> Vec<&str> {
        flags
            .iter()
            .filter(|f| f.0 == name)
            .filter_map(|f| f.1.as_deref())
            .filter(|v| !v.is_empty())
            .collect()
    };
    let parse = |s: &str| Cidr::parse(s).ok_or_else(|| format!("invalid CIDR address: {s}"));
    let mut used = crate::endpoints::subnets(&network_names());
    // The default bridge's own subnet is as taken as any other.
    let mut fields = Map::new();
    let mut mine: Vec<Cidr> = Vec::new();
    for s in all("--subnet") {
        let subnet = parse(s)?;
        let suffix = if subnet.addr.is_ipv4() { "" } else { "6" };
        if used.iter().any(|u| u.overlaps(subnet)) {
            return Err(
                "invalid pool request: Pool overlaps with other one on this address space"
                    .to_string(),
            );
        }
        if fields
            .insert(format!("subnet{suffix}"), json!(subnet.to_string()))
            .is_some()
        {
            return Err("bridge driver doesn't support multiple subnets".to_string());
        }
        fields.insert(
            format!("gateway{suffix}"),
            json!(subnet.first().to_string()),
        );
        used.push(subnet);
        mine.push(subnet);
    }
    let suffix_of = |a: std::net::IpAddr| if a.is_ipv4() { "" } else { "6" };
    for g in all("--gateway") {
        let a: std::net::IpAddr = g.parse().map_err(|_| format!("invalid gateway: {g}"))?;
        if !mine.iter().any(|s| s.contains(a)) {
            return Err(format!("no matching subnet for gateway {g}"));
        }
        fields.insert(format!("gateway{}", suffix_of(a)), json!(a.to_string()));
    }
    for r in all("--ip-range") {
        let range = parse(r)?;
        if !mine
            .iter()
            .any(|s| s.contains(range.addr) && s.prefix <= range.prefix)
        {
            return Err(format!("no matching subnet for range {r}"));
        }
        fields.insert(
            format!("ip_range{}", suffix_of(range.addr)),
            json!(range.to_string()),
        );
    }
    let mut aux = Map::new();
    for x in all("--aux-address") {
        let (k, v) = x.split_once('=').unwrap_or((x, ""));
        let a: std::net::IpAddr = v.parse().map_err(|_| format!("invalid aux-address: {x}"))?;
        if !mine.iter().any(|s| s.contains(a)) {
            return Err(format!("no matching subnet for aux-address {v}"));
        }
        aux.insert(k.to_string(), json!(v));
    }
    fields.insert("aux".into(), Value::Object(aux));
    fields.insert("auto".into(), json!(!mine.iter().any(|s| s.addr.is_ipv4())));
    if ipv4 && !mine.iter().any(|s| s.addr.is_ipv4()) {
        let p = crate::ipam::pool(&used).ok_or(
            "could not find an available, non-overlapping IPv4 address pool among the defaults \
             to assign to the network",
        )?;
        fields.insert("subnet".into(), json!(p.to_string()));
        fields.insert("gateway".into(), json!(p.first().to_string()));
    }
    if !ipv4 {
        fields.insert("no_ipv4".into(), json!(true));
        fields.remove("subnet");
        fields.remove("gateway");
    }
    if ipv6 && !fields.contains_key("subnet6") {
        let mut seed = [0u8; 8];
        crate::sys::random(&mut seed);
        let p = crate::ipam::ula(u64::from_le_bytes(seed));
        fields.insert("subnet6".into(), json!(p.to_string()));
        fields.insert("gateway6".into(), json!(p.first().to_string()));
    }
    Ok(fields)
}

/// Creates a network from the flags of `network create`; returns its id.
fn make_network(
    name: &str,
    flags: &[(String, Option<String>)],
    labels: &Map<String, Value>,
) -> Result<String, String> {
    let driver = val(flags, &["-d", "--driver"]).unwrap_or("bridge");
    if BUILTIN.contains(&name) {
        return Err(format!(
            "operation is not permitted on predefined {name} network "
        ));
    }
    match driver {
        "bridge" | "macvlan" | "ipvlan" => {}
        "host" | "null" => {
            return Err(format!(
                "only one instance of \"{driver}\" network is allowed"
            ));
        }
        "overlay" => {
            return Err(
                "This node is not a swarm manager. Use \"docker swarm init\" or \
                        \"docker swarm join\" to connect this node to swarm and try again."
                    .to_string(),
            );
        }
        other => return Err(format!("plugin \"{other}\" not found")),
    }
    if network_exists(name) {
        return Err(format!("network with name {name} already exists"));
    }
    if name.is_empty() || name.contains(['/', '\\', ':']) {
        return Err(format!("invalid network name: {name}"));
    }
    let mut all_labels = labels.clone();
    for (k, v) in labels_of(flags, &["--label"])? {
        all_labels.insert(k, v);
    }
    let mut options = Map::new();
    for (k, v) in flags {
        if matches!(k.as_str(), "-o" | "--opt") {
            let (a, b) = is_label(v.as_deref().unwrap_or(""))?;
            options.insert(a, Value::String(b));
        }
    }
    check_driver_options(driver, &options)?;
    let flag = |n: &str| val(flags, &[n]).is_none_or(|v| v != "false") && has(flags, &[n]);
    let ipv6 = flag("--ipv6");
    let ipv4 = val(flags, &["--ipv4"]) != Some("false");
    let id = random_id(&format!("network/{name}"));
    crate::endpoints::locked(|| {
        let mut meta = json!({
            "id": id, "driver": driver, "internal": flag("--internal"),
            "attachable": flag("--attachable"), "ipv6": ipv6,
            "labels": all_labels, "options": options, "created": iso8601(c::now()),
        });
        for (k, v) in address_fields(flags, ipv6, ipv4)? {
            meta[k] = v;
        }
        save_network(name, &meta)
    })?;
    emit(
        "network",
        "create",
        &id,
        &[("name", name), ("type", driver)],
    );
    Ok(id)
}

/// A network by name, full id or prefix of the id.
fn network_resolve(s: &str) -> Option<String> {
    let names = network_names();
    if names.iter().any(|n| n == s) || s == "default" {
        return Some(if s == "default" {
            "bridge".into()
        } else {
            s.to_string()
        });
    }
    let hits: Vec<&String> = names
        .iter()
        .filter(|n| {
            network_meta(n)["id"]
                .as_str()
                .is_some_and(|i| !s.is_empty() && i.starts_with(s))
        })
        .collect();
    (hits.len() == 1).then(|| hits[0].clone())
}

fn network_ls(args: &[String]) -> i32 {
    let known = ["-q", "--quiet", "--no-trunc", "-f", "--filter", "--format"];
    let (flags, ops) = split_flags(args, &["-f", "--filter", "--format"]);
    if let Err(e) = unknown(&flags, &known) {
        return fail(e);
    }
    if !ops.is_empty() {
        return fail("network ls: accepts no arguments");
    }
    let filters = match filters_of(&flags, &["-f", "--filter"]) {
        Ok(f) => f,
        Err(e) => return fail(e),
    };
    let mut rows = Vec::new();
    for n in network_names() {
        let r = network_row(&n);
        let builtin = BUILTIN.contains(&n.as_str());
        let mut keep = true;
        for (k, w) in &filters {
            keep &= match k.as_str() {
                "name" => text_match(&n, w),
                "id" => r["FullID"]
                    .as_str()
                    .is_some_and(|i| i.starts_with(w.as_str())),
                "driver" => r["Driver"] == w.as_str(),
                "label" => label_ok(&r["Labels"], w),
                "scope" => w == "local",
                "type" => match w.as_str() {
                    "builtin" => builtin,
                    "custom" => !builtin,
                    _ => return fail(format!("invalid filter 'type={w}'")),
                },
                "dangling" => {
                    (r["Containers"].as_object().is_none_or(Map::is_empty)
                        && members(&n).is_empty()
                        && !builtin)
                        == matches!(w.as_str(), "true" | "1")
                }
                other => return fail(format!("invalid filter '{other}'")),
            };
        }
        if keep {
            rows.push(r);
        }
    }
    let mut rows = rows;
    if has(&flags, &["--no-trunc"]) {
        for r in &mut rows {
            r["ID"] = r["FullID"].clone();
        }
    }
    let flags2: Vec<(String, Option<String>)> = flags.clone();
    list_out(
        &flags2,
        &rows,
        "table {{.ID}}\t{{.Name}}\t{{.Driver}}\t{{.Scope}}",
        &[
            ("ID", "NETWORK ID"),
            ("Name", "NAME"),
            ("Driver", "DRIVER"),
            ("Scope", "SCOPE"),
        ],
        "ID",
    )
}

fn network_inspect(args: &[String]) -> i32 {
    let known = ["-f", "--format", "-v", "--verbose"];
    let (flags, ops) = split_flags(args, &["-f", "--format"]);
    if let Err(e) = unknown(&flags, &known) {
        return fail(e);
    }
    if ops.is_empty() {
        return fail("network inspect: requires at least 1 argument");
    }
    let (mut found, mut missing) = (Vec::new(), Vec::new());
    for o in &ops {
        match network_resolve(o) {
            Some(n) => {
                let mut r = network_row(&n);
                if let Some(m) = r.as_object_mut() {
                    m.remove("ID");
                    m.remove("FullID");
                }
                found.push(r);
            }
            None => missing.push(format!("network {o} not found")),
        }
    }
    inspect_out(&flags, &found, &missing, "")
}

fn network_rm(args: &[String]) -> i32 {
    let known = ["-f", "--force"];
    let (flags, ops) = split_flags(args, &[]);
    if let Err(e) = unknown(&flags, &known) {
        return fail(e);
    }
    if ops.is_empty() {
        return fail("network rm: requires at least 1 argument");
    }
    let force = has(&flags, &["-f", "--force"]);
    let mut code = 0;
    for o in &ops {
        let Some(n) = network_resolve(o) else {
            if !force {
                code = fail(format!("Error response from daemon: network {o} not found"));
            }
            continue;
        };
        if BUILTIN.contains(&n.as_str()) {
            code = fail(format!(
                "Error response from daemon: {n} is a pre-defined network and cannot be removed"
            ));
            continue;
        }
        if members(&n).iter().any(|m| c::running(m).is_some()) {
            code = fail(format!(
                "Error response from daemon: error while removing network: network {n} has active endpoints"
            ));
            continue;
        }
        let id = network_meta(&n)["id"].as_str().unwrap_or("").to_string();
        // Stopped containers forget it (Docker would refuse to start them on a missing network).
        for m in members(&n) {
            let rest: Vec<_> = container_networks(&m)
                .into_iter()
                .filter(|(x, _)| *x != n)
                .collect();
            save_container_networks(&m, &rest);
        }
        let _ = fs::remove_file(meta_dir("networks").join(format!("{n}.json")));
        emit(
            "network",
            "destroy",
            &id,
            &[("name", n.as_str()), ("type", "bridge")],
        );
        println!("{o}");
    }
    code
}

fn prune_networks(filters: &[(String, String)]) -> Vec<String> {
    let mut gone = Vec::new();
    for n in network_names() {
        if BUILTIN.contains(&n.as_str()) || !members(&n).is_empty() {
            continue;
        }
        let m = network_meta(&n);
        let ok = filters.iter().all(|(k, w)| match k.as_str() {
            "label" => label_ok(&m["labels"], w),
            "label!" => !label_ok(&m["labels"], w),
            "until" => when(w).is_none_or(|t| {
                crate::images::parse_time(m["created"].as_str().unwrap_or(""))
                    .is_some_and(|c| (c as f64) < t)
            }),
            _ => true,
        });
        if ok {
            let id = m["id"].as_str().unwrap_or("").to_string();
            let _ = fs::remove_file(meta_dir("networks").join(format!("{n}.json")));
            emit(
                "network",
                "destroy",
                &id,
                &[("name", n.as_str()), ("type", "bridge")],
            );
            gone.push(n);
        }
    }
    gone
}

fn network_prune(args: &[String]) -> i32 {
    let known = ["-f", "--force", "--filter"];
    let (flags, ops) = split_flags(args, &["--filter"]);
    if let Err(e) = unknown(&flags, &known) {
        return fail(e);
    }
    if !ops.is_empty() {
        return fail("network prune: accepts no arguments");
    }
    let filters = match filters_of(&flags, &["--filter"]) {
        Ok(f) => f,
        Err(e) => return fail(e),
    };
    if !confirm(
        &flags,
        "This will remove all custom networks not used by at least one container.",
    ) {
        return 0;
    }
    println!("Deleted Networks:");
    for n in prune_networks(&filters) {
        println!("{n}");
    }
    0
}

fn network_connect(args: &[String]) -> i32 {
    let known = [
        "--alias",
        "--ip",
        "--ip6",
        "--link",
        "--link-local-ip",
        "--driver-opt",
        "--gw-priority",
    ];
    let (flags, ops) = split_flags(args, &known);
    if let Err(e) = unknown(&flags, &known) {
        return fail(e);
    }
    let [net, ctr] = ops.as_slice() else {
        return fail("network connect: requires exactly 2 arguments");
    };
    if c::resolve(ctr)
        .is_some_and(|c| crate::netns::target_of(&crate::netns::mode_of(&c)).is_some())
    {
        return fail(
            "Error response from daemon: container sharing network namespace with another \
             container or host cannot be connected to any other network",
        );
    }
    let Some(n) = network_resolve(net) else {
        return fail(format!(
            "Error response from daemon: network {net} not found"
        ));
    };
    let Some(cn) = c::resolve(ctr) else {
        return fail(format!(
            "Error response from daemon: No such container: {ctr}"
        ));
    };
    if n == "host" || n == "none" {
        return fail(format!(
            "Error response from daemon: container cannot be connected to the {n} network after it was created (use --network when running it)"
        ));
    }
    let mut list = container_networks(&cn);
    if list.iter().any(|(x, _)| *x == n) {
        return fail(format!(
            "Error response from daemon: endpoint with name {cn} already exists in network {n}"
        ));
    }
    let aliases: Vec<String> = flags
        .iter()
        .filter(|(k, _)| k == "--alias")
        .filter_map(|(_, v)| v.clone())
        .collect();
    let ip = val(&flags, &["--ip"]).unwrap_or("");
    let ip6 = val(&flags, &["--ip6"]).unwrap_or("");
    if let Err(e) = check_address(&n, ip, ip6) {
        return fail(format!("Error response from daemon: {e}"));
    }
    list.push((n.clone(), aliases));
    if let Err(e) = container_index(&cn) {
        return fail(e);
    }
    save_container_networks(&cn, &list);
    let many = |k: &str| {
        let values: Vec<&str> = flags
            .iter()
            .filter(|f| f.0 == k)
            .filter_map(|f| f.1.as_deref())
            .collect();
        values.join(",")
    };
    for (key, value) in [
        ("ip", ip.to_string()),
        ("ip6", ip6.to_string()),
        ("linklocal", many("--link-local-ip")),
        ("links", many("--link")),
        (
            "ifname",
            flags
                .iter()
                .filter(|f| f.0 == "--driver-opt")
                .filter_map(|f| f.1.as_deref()?.split_once('='))
                .find(|(k, _)| *k == "com.docker.network.endpoint.ifname")
                .map_or_else(String::new, |(_, v)| v.to_string()),
        ),
    ] {
        c::set_spec(&cn, &format!("{key}:{n}"), &value);
    }
    let id = network_meta(&n)["id"].as_str().unwrap_or("").to_string();
    emit(
        "network",
        "connect",
        &id,
        &[
            (
                "container",
                c::read(&cn).get("id").map_or("", String::as_str),
            ),
            ("name", n.as_str()),
            ("type", "bridge"),
        ],
    );
    publish_hosts();
    0
}

/// As Docker: a fixed address needs a subnet of the user's, and must be inside it.
fn check_address(net: &str, ip: &str, ip6: &str) -> Result<(), String> {
    if ip.is_empty() && ip6.is_empty() {
        return Ok(());
    }
    if network_meta(net)["auto"] == true {
        return Err(
            "user specified IP address is supported only when connecting to networks with user \
             configured subnets"
                .to_string(),
        );
    }
    let (four, six) = crate::endpoints::pools(net);
    for (text, pool, family) in [(ip, four, "IPv4"), (ip6, six, "IPv6")] {
        if text.is_empty() {
            continue;
        }
        let address: std::net::IpAddr = text
            .parse()
            .ok()
            .filter(|a: &std::net::IpAddr| a.is_ipv4() == (family == "IPv4"))
            .ok_or_else(|| format!("invalid {family} address: {text}"))?;
        if !pool.is_some_and(|p| p.subnet.contains(address)) {
            return Err(format!("no configured subnet contains IP address {text}"));
        }
    }
    Ok(())
}

fn network_disconnect(args: &[String]) -> i32 {
    let (flags, ops) = split_flags(args, &[]);
    if let Err(e) = unknown(&flags, &["-f", "--force"]) {
        return fail(e);
    }
    let [net, ctr] = ops.as_slice() else {
        return fail("network disconnect: requires exactly 2 arguments");
    };
    let Some(n) = network_resolve(net) else {
        return fail(format!(
            "Error response from daemon: network {net} not found"
        ));
    };
    let Some(cn) = c::resolve(ctr) else {
        return fail(format!(
            "Error response from daemon: No such container: {ctr}"
        ));
    };
    let list = container_networks(&cn);
    if !list.iter().any(|(x, _)| *x == n) {
        return fail(format!(
            "Error response from daemon: container {cn} is not connected to network {n}"
        ));
    }
    let rest: Vec<_> = list.into_iter().filter(|(x, _)| *x != n).collect();
    save_container_networks(&cn, &rest);
    for key in ["ip", "ip6", "addr", "addr6"] {
        c::set_spec(&cn, &format!("{key}:{n}"), "");
    }
    let id = network_meta(&n)["id"].as_str().unwrap_or("").to_string();
    emit(
        "network",
        "disconnect",
        &id,
        &[
            (
                "container",
                c::read(&cn).get("id").map_or("", String::as_str),
            ),
            ("name", n.as_str()),
            ("type", "bridge"),
        ],
    );
    publish_hosts();
    0
}

/// Fails if a network of the container does not exist (a `start` after `network rm`).
pub fn check_networks(name: &str) -> Result<(), String> {
    for (n, _) in container_networks(name) {
        if !network_exists(&n) {
            return Err(format!("network {n} not found"));
        }
        for six in [false, true] {
            let Some(want) = crate::endpoints::fixed(name, &n, six) else {
                continue;
            };
            let taken = members(&n).iter().any(|other| {
                other != name
                    && c::running(other).is_some()
                    && c::spec(other).get("index") != c::spec(name).get("index")
                    && crate::endpoints::address(other, &n, six) == Some(want)
            });
            if taken {
                return Err("Address already in use".to_string());
            }
        }
    }
    Ok(())
}

fn manifest_of(spec: &crate::status::Fields) -> Option<crate::compose::Manifest> {
    crate::compose::parse(&fs::read_to_string(spec.get("file")?).ok()?).ok()
}

/// The other addresses that reach the container (`--link-local-ip`).
fn link_local_addresses(name: &str) -> Vec<String> {
    let spec = c::spec(name);
    let mut all = manifest_of(&spec).map(|m| m.link_local).unwrap_or_default();
    for (net, _) in container_networks(name) {
        if let Some(list) = spec.get(&format!("linklocal:{net}")) {
            all.extend(
                list.split(',')
                    .filter(|a| !a.is_empty())
                    .map(str::to_string),
            );
        }
    }
    all
}

/// What the options of the container's networks ask of it.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Rules {
    /// Nothing outside is reached: every network is `--internal` or without masquerading.
    pub closed: bool,
    /// `com.docker.network.bridge.host_binding_ipv4`: where ports without an address listen.
    pub host_ip: Option<String>,
    /// Every network is internal, or macvlan or ipvlan (the container then has its own address
    /// on the wire): no port is published.
    pub no_publish: bool,
}

impl Rules {
    /// The form the parent process hands the loader, which in the sandbox cannot read the
    /// records of containers and networks.
    pub fn field(&self) -> String {
        format!(
            "{}|{}|{}",
            u8::from(self.closed),
            u8::from(self.no_publish),
            self.host_ip.as_deref().unwrap_or_default()
        )
    }

    pub fn from_field(t: &str) -> Self {
        let mut f = t.split('|');
        Rules {
            closed: f.next() == Some("1"),
            no_publish: f.next() == Some("1"),
            host_ip: f.next().filter(|ip| !ip.is_empty()).map(str::to_string),
        }
    }
}

fn option(net: &str, key: &str) -> Option<String> {
    let meta = network_meta(net);
    meta["options"][key].as_str().map(str::to_string)
}

pub fn network_rules(name: &str) -> Rules {
    let nets = container_networks(name);
    let closed = !nets.is_empty()
        && nets.iter().all(|(n, _)| {
            network_meta(n)["internal"] == true
                || option(n, "com.docker.network.bridge.enable_ip_masquerade").as_deref()
                    == Some("false")
        });
    let host_ip = nets
        .iter()
        .find_map(|(n, _)| option(n, "com.docker.network.bridge.host_binding_ipv4"));
    let no_publish = !nets.is_empty()
        && nets.iter().all(|(n, _)| {
            let meta = network_meta(n);
            meta["internal"] == true
                || matches!(meta["driver"].as_str(), Some("macvlan" | "ipvlan"))
        });
    Rules {
        closed,
        host_ip,
        no_publish,
    }
}

/// Whether containers of this network talk to each other: not without `enable_icc`, nor in
/// the isolated modes of macvlan and ipvlan.
fn talks(net: &str) -> bool {
    let isolated = |key: &str| matches!(option(net, key).as_deref(), Some("private" | "vepa"));
    option(net, "com.docker.network.bridge.enable_icc").as_deref() != Some("false")
        && !isolated("macvlan_mode")
        && !isolated("ipvlan_flag")
}

/// A container as the others see it. Read once for all of them: each one asking again who runs and
/// where read the files of N containers N times for each of N.
struct Peer {
    name: String,
    running: bool,
    index: Option<u32>,
    /// The start of its id, another of its names.
    id: String,
    project: Option<String>,
    service: Option<String>,
    nets: Vec<Place>,
    link_local: Vec<String>,
}

/// What a container has on one of its networks.
struct Place {
    net: String,
    aliases: Vec<String>,
    talks: bool,
    addresses: Vec<String>,
}

/// The containers of `running` and what the networks give them. Call after `endpoints::allocate`.
fn peers(running: &[(u32, status::Fields)]) -> Vec<Peer> {
    let mut talking: std::collections::BTreeMap<String, bool> = std::collections::BTreeMap::new();
    let mut out = Vec::new();
    for name in c::names() {
        let named = |e: &&(u32, status::Fields)| e.1.get("name") == Some(&name);
        let mut entries = running.iter().filter(named).peekable();
        if entries.peek().is_none() {
            continue;
        }
        let record = c::read(&name);
        let live = entries.any(|(_, f)| record.is_empty() || status::same_container(f, &record));
        let spec = c::spec(&name);
        let nets = container_networks(&name)
            .into_iter()
            .map(|(net, aliases)| Place {
                talks: *talking.entry(net.clone()).or_insert_with(|| talks(&net)),
                addresses: [false, true]
                    .into_iter()
                    .filter_map(|six| crate::endpoints::address(&name, &net, six))
                    .map(|a| a.to_string())
                    .collect(),
                net,
                aliases,
            });
        out.push(Peer {
            running: live,
            index: spec.get("index").and_then(|i| i.parse().ok()),
            id: record
                .get("id")
                .map_or_else(String::new, |i| i.chars().take(12).collect()),
            project: spec.get("label.com.docker.compose.project").cloned(),
            service: spec.get("label.com.docker.compose.service").cloned(),
            nets: nets.collect(),
            link_local: link_local_addresses(&name),
            name,
        });
    }
    out
}

/// What the container knows of the others: for each running peer on a shared network its
/// addresses (`#<number>` entries, which the loader routes to it) and, on user-defined
/// networks, its name, id prefix and aliases; then its own interfaces (`@if` entries).
fn hosts_of(name: &str, peers: &[Peer]) -> Vec<(String, String)> {
    let mine = container_networks(name);
    let mut out: Vec<(String, String)> = Vec::new();
    for peer in peers.iter().filter(|p| p.running || p.name == name) {
        let Some(idx) = peer.index else {
            continue;
        };
        for place in &peer.nets {
            let shared = mine.iter().any(|(x, _)| *x == place.net);
            if !shared || (peer.name != name && !place.talks) || place.addresses.is_empty() {
                continue;
            }
            for a in place.addresses.iter().chain(&peer.link_local) {
                out.push((format!("#{idx}"), a.clone()));
            }
            // The default bridge has no names.
            if place.net == "bridge" {
                continue;
            }
            for n in place.aliases.iter().chain([&peer.name, &peer.id]) {
                for a in &place.addresses {
                    let entry = (n.clone(), a.clone());
                    if !n.is_empty() && !out.contains(&entry) {
                        out.push(entry);
                    }
                }
            }
        }
    }
    let spec = c::spec(name);
    out.extend(links_of(&spec, &mine, peers));
    // `network connect --link other:alias`: another name for a peer.
    let links: Vec<(String, String)> = mine
        .iter()
        .filter_map(|(net, _)| spec.get(&format!("links:{net}")))
        .flat_map(|l| l.split(','))
        .filter(|l| !l.is_empty())
        .map(|l| {
            let (other, alias) = l.split_once(':').unwrap_or((l, l));
            (other.to_string(), alias.to_string())
        })
        .collect();
    for (other, alias) in links {
        if let Some((_, address)) = out.iter().find(|(h, _)| *h == other).cloned() {
            out.push((alias, address));
        }
    }
    let nics = crate::endpoints::nics(name);
    // An entry even without interfaces, so that a container disconnected from all learns it.
    if nics.is_empty() {
        out.push(("@if".into(), "-".into()));
    }
    out.extend(nics.iter().map(|n| ("@if".into(), n.field())));
    out
}

/// The `links` of a container: an alias in the DNS of a user-defined network, a line of
/// `/etc/hosts` (a `!` entry) on the default bridge. A target is a container or a service of the
/// same project.
fn links_of(
    spec: &std::collections::BTreeMap<String, String>,
    mine: &[(String, Vec<String>)],
    peers: &[Peer],
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Some(links) = spec.get("links") else {
        return out;
    };
    let project = spec.get("label.com.docker.compose.project");
    for link in links.split(',').filter(|l| !l.is_empty()) {
        let (other, alias) = link.split_once(':').unwrap_or((link, link));
        for peer in peers.iter().filter(|p| p.running) {
            let service = project.is_some()
                && peer.project.as_ref() == project
                && peer.service.as_deref() == Some(other);
            if peer.name != other && !service {
                continue;
            }
            for place in &peer.nets {
                if !place.talks || !mine.iter().any(|(x, _)| *x == place.net) {
                    continue;
                }
                for a in &place.addresses {
                    if place.net == "bridge" {
                        out.push((format!("!{alias} {} {}", peer.id, peer.name), a.clone()));
                    } else {
                        out.push((alias.to_string(), a.clone()));
                    }
                }
            }
        }
    }
    out
}

/// Where the container `id` reads its peers: in its own control folder (its `ctl_dir` field
/// for whoever writes, `ELFO_CTL` for the container itself).
fn hosts_file_of(id: u32, ctl: Option<&str>) -> PathBuf {
    match ctl {
        Some(d) => PathBuf::from(d),
        None => status::ctl_dir(),
    }
    .join(format!("elfo-hosts-{id}.txt"))
}

/// Writes, for each running container on user networks, the file its control thread reads to keep
/// `/etc/hosts` current. Called when containers start, stop, connect or disconnect. One process at
/// a time: with the list taken before another container ended, the news of that end would be
/// written over, and nobody would tell it again. Of those that wait meanwhile, one tells the news of
/// all.
pub fn publish_hosts() {
    crate::endpoints::locked_for_all(publish_running);
}

fn publish_running() {
    let running = status::list();
    crate::pidns::publish(&running);
    let names: Vec<String> = running
        .iter()
        .filter_map(|(_, f)| f.get("name").cloned())
        .collect();
    crate::endpoints::allocate(&names);
    let peers = peers(&running);
    for (pid, f) in running {
        let Some(name) = f.get("name") else {
            continue;
        };
        // A container that joined another has that other's network.
        let owner = crate::netns::owner(name);
        // The network it joined went with the run of the container that had it.
        let detached = f
            .get(crate::netns::RUN_FIELD)
            .is_some_and(|run| crate::netns::run_of(&owner).as_ref() != Some(run));
        let text: String = if detached {
            format!("!\t{}\n", crate::files::etc::DETACHED)
        } else if c::spec(&owner).contains_key("networks") {
            hosts_of(&owner, &peers)
                .iter()
                .map(|(h, ip)| format!("{ip}\t{h}\n"))
                .collect()
        } else {
            continue;
        };
        let Some(ctl) = f.get("ctl_dir") else {
            continue;
        };
        let p = hosts_file_of(pid, Some(ctl));
        if fs::read_to_string(&p).ok().as_deref() != Some(text.as_str()) {
            status::replace(&p, &text);
        }
    }
}

/// What a container's control thread reads: the lines `address<TAB>name` written by `publish_hosts`.
pub fn read_hosts(pid: u32) -> Option<Vec<(String, String)>> {
    let t = fs::read_to_string(hosts_file_of(pid, None)).ok()?;
    Some(
        t.lines()
            .filter_map(|l| l.split_once('\t'))
            .map(|(ip, h)| (h.to_string(), ip.to_string()))
            .collect(),
    )
}

// ---- system, version, info -----------------------------------------------------------------

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn version_json() -> Value {
    json!({
        "Client": {
            "Version": VERSION, "Os": "linux", "Arch": "amd64", "Platform": {"Name": "Elfo"},
            "Context": "default",
        },
        "Server": {
            "Platform": {"Name": "Elfo"},
            "Version": VERSION,
            "Os": "linux", "Arch": "amd64",
            "Components": [{"Name": "Engine", "Version": VERSION}],
        },
    })
}

pub fn version(args: &[String]) -> i32 {
    let (flags, _) = split_flags(args, &["-f", "--format"]);
    if let Err(e) = unknown(&flags, &["-f", "--format"]) {
        return fail(e);
    }
    let v = version_json();
    match val(&flags, &["-f", "--format"]) {
        Some("json") | Some("{{json .}}") => println!("{v}"),
        Some(f) => match template::render(f, &v) {
            Ok(t) => println!("{t}"),
            Err(e) => return fail(e),
        },
        None => {
            println!(
                "Client:\n Version:           {VERSION}\n OS/Arch:           linux/amd64\n Context:           default\n"
            );
            println!(
                "Server: Elfo\n Engine:\n  Version:          {VERSION}\n  OS/Arch:          linux/amd64"
            );
        }
    }
    0
}

fn counts() -> (usize, usize, usize, usize) {
    let all = c::names();
    let running = all.iter().filter(|n| c::running(n).is_some()).count();
    (all.len(), running, 0, all.len() - running)
}

pub fn info_json() -> Value {
    let (total, running, paused, stopped) = counts();
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
    json!({
        "ID": sha256::hex(store::home().to_string_lossy().as_bytes())[..32].to_string(),
        "Containers": total, "ContainersRunning": running, "ContainersPaused": paused, "ContainersStopped": stopped,
        "Images": crate::images::rows().len(),
        "Driver": "elfo-ram", "DockerRootDir": store::home().to_string_lossy(),
        "ServerVersion": VERSION, "OperatingSystem": "Elfo (Windows host)", "OSType": "linux",
        "Architecture": "x86_64", "NCPU": cpus, "Name": std::env::var("COMPUTERNAME").unwrap_or_default(),
        "Plugins": {"Volume": ["local"], "Network": ["bridge", "host", "null"], "Log": ["file"]},
        "LoggingDriver": "file", "CgroupDriver": "none", "SecurityOptions": ["name=appcontainer"],
        "Runtimes": {"elfo": {"path": std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()}},
        "DefaultRuntime": "elfo", "Isolation": "appcontainer", "Labels": [],
    })
}

pub fn info(args: &[String]) -> i32 {
    let (flags, _) = split_flags(args, &["-f", "--format"]);
    if let Err(e) = unknown(&flags, &["-f", "--format"]) {
        return fail(e);
    }
    let v = info_json();
    match val(&flags, &["-f", "--format"]) {
        Some("json") | Some("{{json .}}") => println!("{v}"),
        Some(f) => match template::render(f, &v) {
            Ok(t) => println!("{t}"),
            Err(e) => return fail(e),
        },
        None => {
            println!("Client:\n Context:    default\n\nServer:");
            println!(
                " Containers: {}\n  Running: {}\n  Paused: {}\n  Stopped: {}",
                v["Containers"],
                v["ContainersRunning"],
                v["ContainersPaused"],
                v["ContainersStopped"]
            );
            println!(" Images: {}", v["Images"]);
            println!(" Server Version: {VERSION}\n Storage Driver: elfo-ram");
            println!(" Plugins:\n  Volume: local\n  Network: bridge host null\n  Log: file");
            println!(
                " Isolation: appcontainer\n Operating System: Elfo (Windows host)\n OSType: linux\n Architecture: x86_64"
            );
            println!(
                " CPUs: {}\n Name: {}\n Docker Root Dir: {}",
                v["NCPU"],
                v["Name"].as_str().unwrap_or(""),
                v["DockerRootDir"].as_str().unwrap_or("")
            );
        }
    }
    0
}

pub fn system(args: &[String]) -> i32 {
    let Some((sub, rest)) = args.split_first() else {
        return fail("usage: system df|events|info|prune");
    };
    match sub.as_str() {
        "df" => system_df(rest),
        "events" => events(rest),
        "info" => info(rest),
        "prune" => system_prune(rest),
        "dial-stdio" => fail("system dial-stdio: there is no daemon socket"),
        other => fail(format!("unknown command: system {other}")),
    }
}

fn system_df(args: &[String]) -> i32 {
    let (flags, _) = split_flags(args, &["--format"]);
    if let Err(e) = unknown(&flags, &["-v", "--verbose", "--format"]) {
        return fail(e);
    }
    let images = crate::images::rows();
    let image_size: u64 = store::list()
        .unwrap_or_default()
        .iter()
        .filter_map(|n| crate::images::meta(n).ok().map(|m| m.size))
        .sum();
    let used_images: Vec<String> = c::names()
        .iter()
        .filter_map(|n| c::read(n).get("image").cloned())
        .collect();
    let active_images = images
        .iter()
        .filter(|r| {
            let n = r["Name"].as_str().unwrap_or("");
            used_images.iter().any(|u| store::name_full(u) == n)
        })
        .count();
    let (total, running, _, _) = counts();
    let vols = volume_names();
    let vol_size: u64 = vols
        .iter()
        .map(|v| size_of(&store::home().join("volumes").join(v)))
        .sum();
    let active_vols = vols.iter().filter(|v| !volume_users(v).is_empty()).count();
    let rows = vec![
        json!({"Type": "Images", "TotalCount": images.len(), "Active": active_images, "Size": human(image_size), "Reclaimable": human(0)}),
        json!({"Type": "Containers", "TotalCount": total, "Active": running, "Size": human(0), "Reclaimable": human(0)}),
        json!({"Type": "Local Volumes", "TotalCount": vols.len(), "Active": active_vols, "Size": human(vol_size), "Reclaimable": human(0)}),
        {
            let cache = crate::build_cache::entries();
            let size: u64 = cache.iter().map(|e| e.1).sum();
            json!({"Type": "Build Cache", "TotalCount": cache.len(), "Active": 0, "Size": human(size), "Reclaimable": human(size)})
        },
    ];
    if has(&flags, &["-v", "--verbose"]) && val(&flags, &["--format"]).is_none() {
        println!("Images space usage:\n");
        let img_rows: Vec<Value> = images.iter().map(|r| json!({"Repository": r["Repository"], "Tag": r["Tag"], "ID": r["ID"], "Created": r["CreatedSince"], "Size": r["Size"]})).collect();
        print!(
            "{}",
            template::rows(
                "table {{.Repository}}\t{{.Tag}}\t{{.ID}}\t{{.Created}}\t{{.Size}}",
                &img_rows,
                &[
                    ("Repository", "REPOSITORY"),
                    ("Tag", "TAG"),
                    ("ID", "IMAGE ID"),
                    ("Created", "CREATED"),
                    ("Size", "SIZE")
                ]
            )
            .unwrap_or_default()
        );
        println!("\nLocal Volumes space usage:\n");
        let vrows: Vec<Value> = vols.iter().map(|v| json!({"Name": v, "Links": volume_users(v).len(), "Size": human(size_of(&store::home().join("volumes").join(v)))})).collect();
        print!(
            "{}",
            template::rows(
                "table {{.Name}}\t{{.Links}}\t{{.Size}}",
                &vrows,
                &[
                    ("Name", "VOLUME NAME"),
                    ("Links", "LINKS"),
                    ("Size", "SIZE")
                ]
            )
            .unwrap_or_default()
        );
        return 0;
    }
    let fmt = val(&flags, &["--format"])
        .unwrap_or("table {{.Type}}\t{{.TotalCount}}\t{{.Active}}\t{{.Size}}\t{{.Reclaimable}}");
    if fmt == "json" {
        rows.iter().for_each(|r| println!("{r}"));
        return 0;
    }
    match template::rows(
        fmt,
        &rows,
        &[
            ("Type", "TYPE"),
            ("TotalCount", "TOTAL"),
            ("Active", "ACTIVE"),
            ("Size", "SIZE"),
            ("Reclaimable", "RECLAIMABLE"),
        ],
    ) {
        Ok(t) => {
            print!("{t}");
            0
        }
        Err(e) => fail(e),
    }
}

fn system_prune(args: &[String]) -> i32 {
    let known = ["-a", "--all", "-f", "--force", "--volumes", "--filter"];
    let (flags, _) = split_flags(args, &["--filter"]);
    if let Err(e) = unknown(&flags, &known) {
        return fail(e);
    }
    let all = has(&flags, &["-a", "--all"]);
    let volumes = has(&flags, &["--volumes"]);
    let mut warning = String::from(
        "This will remove:\n  - all stopped containers\n  - all networks not used by at least one container",
    );
    if volumes {
        warning.push_str("\n  - all anonymous volumes not used by at least one container");
    }
    warning.push_str(if all {
        "\n  - all images without at least one container associated to them"
    } else {
        "\n  - all dangling images"
    });
    warning.push_str("\n  - unused build cache\n");
    if !confirm(&flags, &warning) {
        return 0;
    }
    let mut reclaimed = 0u64;
    let stopped: Vec<String> = c::names()
        .into_iter()
        .filter(|n| c::running(n).is_none())
        .collect();
    println!("Deleted Containers:");
    for n in &stopped {
        println!(
            "{}",
            c::read(n).get("id").cloned().unwrap_or_else(|| n.clone())
        );
        reclaimed += size_of(&c::dir(n));
        container_event(n, "destroy");
        c::remove_keeping_volumes(n);
    }
    println!("\nDeleted Networks:");
    for n in prune_networks(&[]) {
        println!("{n}");
    }
    if volumes {
        match prune_volumes(false, &[]) {
            Ok((d, b)) => {
                println!("\nDeleted Volumes:");
                d.iter().for_each(|x| println!("{x}"));
                reclaimed += b;
            }
            Err(e) => return fail(e),
        }
    }
    println!("\nDeleted Images:");
    let used: Vec<String> = c::names()
        .iter()
        .filter_map(|n| c::read(n).get("image").cloned())
        .collect();
    for r in crate::images::rows() {
        let n = r["Name"].as_str().unwrap_or("").to_string();
        let dangling = r["Repository"] == "<none>";
        let in_use = used.iter().any(|u| store::name_full(u) == n);
        if (dangling || all) && !in_use {
            reclaimed += crate::images::meta(&n).map_or(0, |m| m.size);
            let _ = store::remove(&n);
            println!("deleted: {n}");
        }
    }
    // The filters are for what was made until a time: the cache goes by last use.
    reclaimed += crate::build_cache::prune(std::time::Duration::ZERO, 0).1;
    println!("\nTotal reclaimed space: {}", human(reclaimed));
    0
}

/// `builder prune` / `buildx prune`: `-a`, `-f`, `--filter until=`, `--keep-storage`.
pub fn builder_prune(args: &[String]) -> i32 {
    let mut idle = std::time::Duration::ZERO;
    let (mut keep, mut confirmed) = (0, false);
    let mut filters = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (key, inline) = match a.split_once('=') {
            Some((k, v)) => (k, Some(v.to_string())),
            None => (a.as_str(), None),
        };
        let mut value = || {
            inline
                .clone()
                .or_else(|| it.next().cloned())
                .unwrap_or_default()
        };
        match key {
            "-f" | "--force" => confirmed = true,
            // Everything here is the builder's own: `--all` adds nothing.
            "-a" | "--all" | "--verbose" => {}
            "--keep-storage" | "--reserved-space" | "--max-used-space" => {
                let v = value();
                match crate::compose::size(&v) {
                    Ok(n) => keep = n,
                    Err(e) => return fail(format!("{key}: {e}")),
                }
            }
            "--filter" => {
                let v = value();
                let Some(t) = v
                    .strip_prefix("until=")
                    .or_else(|| v.strip_prefix("unused-for="))
                else {
                    filters.push(v);
                    continue;
                };
                match crate::health::duration(t) {
                    Ok(d) => idle = d,
                    Err(e) => return fail(format!("--filter {v}: {e}")),
                }
            }
            other => return fail(format!("unknown flag: {other}")),
        }
    }
    let flags: Vec<(String, Option<String>)> = confirmed
        .then(|| ("-f".to_string(), None))
        .into_iter()
        .collect();
    if !confirm(&flags, "This will remove the build cache.") {
        return 0;
    }
    let (_, bytes) = crate::build_cache::prune_matching(idle, keep, &filters);
    println!("Total:\t{}", human(bytes));
    0
}

// ---- for Compose ---------------------------------------------------------------------------

/// Creates the network if it is missing (true when it did). Compose labels it with its project.
pub fn ensure_network(
    name: &str,
    labels: &[(String, String)],
    flags: &[(String, Option<String>)],
) -> Result<bool, String> {
    if network_exists(name) {
        return Ok(false);
    }
    let labels: Map<String, Value> = labels
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    make_network(name, flags, &labels)?;
    Ok(true)
}

/// Removes a network nobody is running on (false when it was not there).
pub fn drop_network(name: &str) -> Result<bool, String> {
    if !meta_dir("networks").join(format!("{name}.json")).is_file() {
        return Ok(false);
    }
    if members(name).iter().any(|m| c::running(m).is_some()) {
        return Err(format!("network {name} has active endpoints"));
    }
    let id = network_meta(name)["id"].as_str().unwrap_or("").to_string();
    for m in members(name) {
        let rest: Vec<_> = container_networks(&m)
            .into_iter()
            .filter(|(x, _)| x != name)
            .collect();
        save_container_networks(&m, &rest);
    }
    let _ = fs::remove_file(meta_dir("networks").join(format!("{name}.json")));
    emit(
        "network",
        "destroy",
        &id,
        &[("name", name), ("type", "bridge")],
    );
    Ok(true)
}

/// The `local` driver options of a volume.
pub fn volume_options(name: &str) -> Value {
    volume_meta(name)["options"].clone()
}

/// Creates the named volume if it is missing (true when it did).
pub fn ensure_volume(
    name: &str,
    labels: &[(String, String)],
    options: &[(String, String)],
) -> Result<bool, String> {
    if volume_names().contains(&name.to_string()) {
        return Ok(false);
    }
    let options: serde_json::Map<String, Value> = options
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    crate::volume_driver::check(&options)?;
    store::volume(name)?;
    let lab: serde_json::Map<String, Value> = labels
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    let meta =
        json!({"driver": "local", "labels": lab, "options": options, "created": iso8601(c::now())});
    write_json(&meta_dir("volumes").join(format!("{name}.json")), &meta)?;
    emit("volume", "create", name, &[("driver", "local")]);
    Ok(true)
}

/// Removes a volume no container uses (false when it was not there).
pub fn drop_volume(name: &str) -> Result<bool, String> {
    if !volume_names().contains(&name.to_string()) {
        return Ok(false);
    }
    if !volume_users(name).is_empty() {
        return Err(format!("volume {name} is in use"));
    }
    let _ = crate::bulk::remove_tree(&store::home().join("volumes").join(name));
    let _ = fs::remove_file(meta_dir("volumes").join(format!("{name}.json")));
    emit("volume", "destroy", name, &[("driver", "local")]);
    Ok(true)
}

/// The labels recorded for a network or volume (`kind` is `networks` or `volumes`).
pub fn meta_labels(kind: &str, name: &str) -> Vec<(String, String)> {
    let m = read_json(&meta_dir(kind).join(format!("{name}.json"))).unwrap_or(Value::Null);
    m["labels"]
        .as_object()
        .map(|o| {
            o.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// Names of the networks or volumes that carry the label `key=value`.
pub fn with_label(kind: &str, key: &str, value: &str) -> Vec<String> {
    let names = if kind == "networks" {
        network_names()
    } else {
        volume_names()
    };
    names
        .into_iter()
        .filter(|n| {
            meta_labels(kind, n)
                .iter()
                .any(|(k, v)| k == key && v == value)
        })
        .collect()
}
