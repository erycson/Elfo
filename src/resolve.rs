//! Loads a Compose project the way `docker compose` does: the files (`-f`, `COMPOSE_FILE`, the
//! default names and the override file), `.env` and `--env-file`, interpolation, `include`,
//! `extends`, the merge of several files (`!reset` and `!override` too), profiles, `secrets`,
//! `configs`, `volumes_from`, `label_file`, and the names of the project's volumes and networks.
//!
//! The result is a model whose paths are absolute and whose references are final (a volume is
//! `<project>_data`, a network `<project>_default`), so everything after it needs neither the
//! files nor the environment that were here.

use crate::yaml::{self, Value};
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

pub type Map = Vec<(String, Value)>;

/// What the command line (and `COMPOSE_*`) said about where the project is.
#[derive(Debug, Default, Clone)]
pub struct Options {
    pub files: Vec<String>,
    pub project_name: Option<String>,
    pub project_dir: Option<String>,
    pub env_files: Vec<String>,
    pub profiles: Vec<String>,
    /// Services named on the command line: their profiles (and their dependencies') are enabled.
    pub targets: Vec<String>,
}

/// A network or a volume of the project.
#[derive(Debug, Default, Clone)]
pub struct Decl {
    /// The name in the file.
    pub key: String,
    /// The real name (`<project>_<key>`, or the `name:` of the file; external ones keep theirs).
    pub name: String,
    pub external: bool,
    pub internal: bool,
    pub labels: Vec<(String, String)>,
    pub driver_opts: Vec<(String, String)>,
    /// Of a network: the flags of the `network create` that makes it.
    pub create: Vec<(String, Option<String>)>,
    /// Used by some enabled service.
    pub used: bool,
}

#[derive(Debug, Default, Clone)]
pub struct Resolved {
    pub name: String,
    /// The folder of the project (relative paths are from here).
    pub dir: PathBuf,
    pub files: Vec<PathBuf>,
    /// The merged model: `name`, `services`, `networks`, `volumes`.
    pub doc: Value,
    /// The merged files as written (after interpolation), before they are normalized.
    pub raw: Value,
    /// Enabled services, in file order.
    pub services: Vec<String>,
    /// Services a profile left out.
    pub disabled: Vec<String>,
    pub volumes: Vec<Decl>,
    pub networks: Vec<Decl>,
    /// The variables in effect (the process, then the env files), for builds and hooks.
    pub env: Vec<(String, String)>,
    pub warnings: Vec<String>,
    /// (service, why) for a secret or config whose variable is not set: an error only where the
    /// container is created, so that `down` and the like still work.
    pub unset: Vec<(String, String)>,
}

impl Default for Value {
    fn default() -> Self {
        Value::Map(Vec::new())
    }
}

impl Resolved {
    pub fn service(&self, name: &str) -> Option<&[(String, Value)]> {
        let services = get(self.doc.map()?, "services")?.map()?;
        services
            .iter()
            .find(|(n, _)| n == name)
            .and_then(|(_, v)| v.map())
    }
}

// ───────────────────────────── helpers over `Value` ─────────────────────────────

pub fn get<'a>(m: &'a [(String, Value)], key: &str) -> Option<&'a Value> {
    m.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

pub fn set(m: &mut Map, key: &str, v: Value) {
    match m.iter_mut().find(|(k, _)| k == key) {
        Some((_, old)) => *old = v,
        None => m.push((key.to_string(), v)),
    }
}

pub fn text(s: &str) -> Value {
    Value::Scalar(s.to_string())
}

fn is_reset(v: &Value) -> bool {
    matches!(v, Value::Map(m) if m.len() == 1 && m[0].0 == yaml::RESET)
}

fn is_override(v: &Value) -> Option<&Value> {
    match v {
        Value::Map(m) if m.len() == 1 && m[0].0 == yaml::OVERRIDE => Some(&m[0].1),
        _ => None,
    }
}

/// Removes the `!reset` and `!override` markers that no merge consumed.
fn clean(v: Value) -> Value {
    match v {
        Value::Map(m) => {
            if let Some(inner) = is_override(&Value::Map(m.clone())) {
                return clean(inner.clone());
            }
            Value::Map(
                m.into_iter()
                    .filter(|(_, x)| !is_reset(x))
                    .map(|(k, x)| (k, clean(x)))
                    .collect(),
            )
        }
        Value::List(l) => Value::List(l.into_iter().map(clean).collect()),
        s => s,
    }
}

// ───────────────────────────── paths ─────────────────────────────

/// Lexical normalization: `.` and `..` resolved, without touching the disk (no `\\?\` prefix).
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

/// `p` against `base` (and `~` against the home folder).
pub fn absolute(base: &Path, p: &str) -> String {
    let expanded = match p.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => home_dir()
            .map(|h| h.join(rest.trim_start_matches(['/', '\\'])))
            .unwrap_or_else(|| PathBuf::from(p)),
        _ => PathBuf::from(p),
    };
    let joined = if expanded.is_absolute() || p.starts_with(['/', '\\']) {
        expanded
    } else {
        base.join(expanded)
    };
    normalize(&joined).to_string_lossy().into_owned()
}

fn is_url(s: &str) -> bool {
    s.contains("://") || s.starts_with("git@") || s.starts_with("github.com/")
}

// ───────────────────────────── environment ─────────────────────────────

/// Variables: the process first, then the env files (the last file wins among them).
struct Env {
    process: bool,
    files: Vec<(String, String)>,
}

impl Env {
    fn get(&self, k: &str) -> Option<String> {
        if self.process
            && let Ok(v) = std::env::var(k)
        {
            return Some(v);
        }
        self.files
            .iter()
            .rev()
            .find(|(x, _)| x == k)
            .map(|(_, v)| v.clone())
    }

    fn all(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        for (k, v) in &self.files {
            out.retain(|(x, _)| x != k);
            out.push((k.clone(), v.clone()));
        }
        for (k, v) in std::env::vars() {
            out.retain(|(x, _)| *x != k);
            out.push((k, v));
        }
        out
    }
}

/// Interpolates every scalar of the model (keys stay as they are).
fn interpolate(v: &Value, env: &Env) -> Result<Value, String> {
    Ok(match v {
        Value::Scalar(s) if s.contains('$') => {
            Value::Scalar(crate::compose::interpolate(s, &|k| env.get(k))?)
        }
        Value::Scalar(_) => v.clone(),
        Value::List(l) => Value::List(
            l.iter()
                .map(|x| interpolate(x, env))
                .collect::<Result<_, _>>()?,
        ),
        Value::Map(m) => Value::Map(
            m.iter()
                .map(|(k, x)| Ok((k.clone(), interpolate(x, env)?)))
                .collect::<Result<_, String>>()?,
        ),
    })
}

// ───────────────────────────── merge ─────────────────────────────

/// Keys whose list is replaced, never appended (a command is not a set of arguments to add to).
const REPLACED: &[&str] = &["command", "entrypoint", "test", "dockerfile_inline"];

/// Mapping keys that may be written as a list of `K=V`.
const PAIRS: &[&str] = &[
    "environment",
    "labels",
    "sysctls",
    "annotations",
    "args",
    "driver_opts",
    "extra_hosts",
    "additional_contexts",
];

fn pairs_to_map(v: Value) -> Value {
    match v {
        Value::List(l) if l.iter().all(|x| x.text().is_some()) => Value::Map(
            l.into_iter()
                .map(|x| {
                    let t = x.text().unwrap_or("").to_string();
                    let (k, val) = t
                        .split_once('=')
                        .or_else(|| t.split_once(':').filter(|_| false))
                        .unwrap_or((&t, ""));
                    (k.to_string(), text(val))
                })
                .collect(),
        ),
        other => other,
    }
}

/// The same attribute in one shape, so that two files can be merged (`depends_on` as a list or a
/// map, `build` as a path or a map...).
pub fn normalized(key: &str, v: Value) -> Value {
    match key {
        k if PAIRS.contains(&k) && k != "extra_hosts" => pairs_to_map(v),
        "depends_on" => match v {
            Value::List(l) => Value::Map(
                l.into_iter()
                    .filter_map(|x| x.text().map(str::to_string))
                    .map(|n| {
                        (
                            n,
                            Value::Map(vec![("condition".into(), text("service_started"))]),
                        )
                    })
                    .collect(),
            ),
            other => other,
        },
        "networks" | "models" => match v {
            Value::List(l) => Value::Map(
                l.into_iter()
                    .filter_map(|x| x.text().map(str::to_string))
                    .map(|n| (n, Value::Map(Vec::new())))
                    .collect(),
            ),
            Value::Map(m) => Value::Map(
                m.into_iter()
                    .map(|(k, x)| {
                        let x = if matches!(&x, Value::Scalar(s) if s.is_empty()) {
                            Value::Map(Vec::new())
                        } else {
                            x
                        };
                        (k, x)
                    })
                    .collect(),
            ),
            other => other,
        },
        "build" => match v {
            Value::Scalar(s) => Value::Map(vec![("context".into(), Value::Scalar(s))]),
            other => other,
        },
        "extends" => match v {
            Value::Scalar(s) => Value::Map(vec![("service".into(), Value::Scalar(s))]),
            other => other,
        },
        "env_file" | "dns" | "dns_search" | "tmpfs" | "expose" | "profiles" | "cap_add"
        | "cap_drop" | "security_opt" | "group_add" | "links" | "external_links"
        | "volumes_from" | "label_file" => match v {
            Value::Scalar(s) if !s.is_empty() => Value::List(vec![Value::Scalar(s)]),
            other => other,
        },
        _ => v,
    }
}

/// What identifies a list item that a later file replaces instead of repeating.
fn item_key(key: &str, v: &Value) -> Option<String> {
    match (key, v) {
        ("volumes", Value::Scalar(s)) => {
            let parts: Vec<&str> = s.split(':').collect();
            match parts.as_slice() {
                [d] => Some((*d).to_string()),
                // `D:\x:/y`: the drive letter belongs to the origin.
                [d, rest @ ..] if d.len() == 1 && rest.len() >= 2 => Some(rest[1].to_string()),
                [_, d, ..] => Some((*d).to_string()),
                [] => None,
            }
        }
        ("volumes" | "secrets" | "configs", Value::Map(m)) => get(m, "target")
            .or_else(|| get(m, "source"))
            .and_then(Value::text)
            .map(str::to_string),
        ("secrets" | "configs", Value::Scalar(s)) => Some(s.clone()),
        _ => None,
    }
}

fn merge_field(key: &str, base: Value, over: Value) -> Value {
    if is_reset(&over) {
        return Value::Map(vec![(yaml::RESET.into(), text(""))]);
    }
    if let Some(inner) = is_override(&over) {
        return inner.clone();
    }
    let base = normalized(key, base);
    let over = normalized(key, over);
    match (base, over) {
        (Value::Map(mut b), Value::Map(o)) => {
            for (k, v) in o {
                if is_reset(&v) {
                    b.retain(|(n, _)| *n != k);
                    continue;
                }
                match b.iter_mut().find(|(n, _)| *n == k) {
                    Some((_, old)) => {
                        let prev = std::mem::take(old);
                        *old = merge_field(&k, prev, v);
                    }
                    None => b.push((k.clone(), clean(v))),
                }
            }
            Value::Map(b)
        }
        (Value::List(_), Value::List(o)) if REPLACED.contains(&key) => Value::List(o),
        (Value::List(mut b), Value::List(o)) => {
            for item in o {
                let id = item_key(key, &item);
                let same = b.iter().position(|x| match &id {
                    Some(i) => item_key(key, x).as_ref() == Some(i),
                    None => *x == item,
                });
                match same {
                    Some(p) => b[p] = item,
                    None => b.push(item),
                }
            }
            Value::List(b)
        }
        (_, o) => o,
    }
}

fn merge_maps(base: Map, over: Map) -> Map {
    let mut out = base;
    for (k, v) in over {
        if is_reset(&v) {
            out.retain(|(n, _)| *n != k);
            continue;
        }
        match out.iter_mut().find(|(n, _)| *n == k) {
            Some((_, old)) => {
                let prev = std::mem::take(old);
                *old = merge_field(&k, prev, v);
            }
            None => out.push((k, v)),
        }
    }
    out
}

/// Merges the model of a later file over the one before it.
fn merge_models(base: Map, over: Map) -> Map {
    let mut out = base;
    for (k, v) in over {
        match (k.as_str(), out.iter().position(|(n, _)| *n == k)) {
            ("services", Some(i)) => {
                let (Value::Map(b), Value::Map(o)) = (std::mem::take(&mut out[i].1), v) else {
                    continue;
                };
                let mut services = b;
                for (name, svc) in o {
                    match services.iter().position(|(n, _)| *n == name) {
                        Some(j) => {
                            let prev = std::mem::take(&mut services[j].1);
                            services[j].1 = merge_field("", prev, svc);
                        }
                        None => services.push((name, svc)),
                    }
                }
                out[i].1 = Value::Map(services);
            }
            (_, Some(i)) => {
                let prev = std::mem::take(&mut out[i].1);
                out[i].1 = merge_field(&k, prev, v);
            }
            (_, None) => out.push((k, v)),
        }
    }
    out
}

// ───────────────────────────── loading a file ─────────────────────────────

struct Loader<'a> {
    env: &'a Env,
    warnings: Vec<String>,
}

fn read_model(path: &Path, env: &Env) -> Result<Map, String> {
    let text = if path.as_os_str() == "-" {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut s).map_err(|e| e.to_string())?;
        s
    } else {
        std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?
    };
    let doc = yaml::parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let doc = if mode(NO_INTERPOLATE) {
        doc
    } else {
        interpolate(&doc, env).map_err(|e| format!("{}: {e}", path.display()))?
    };
    match doc {
        Value::Map(m) => Ok(m),
        _ => Err(format!(
            "{}: expected a map at the top level",
            path.display()
        )),
    }
}

/// Makes the paths of a service absolute (against the folder of its file).
fn absolutize(svc: &mut Map, base: &Path) {
    for (k, v) in svc.iter_mut() {
        match k.as_str() {
            "env_file" | "label_file" => {
                let abs = |x: &Value| match x {
                    Value::Scalar(s) => text(&absolute(base, s)),
                    Value::Map(m) => Value::Map(
                        m.iter()
                            .map(|(a, b)| {
                                if a == "path" {
                                    (a.clone(), text(&absolute(base, b.text().unwrap_or(""))))
                                } else {
                                    (a.clone(), b.clone())
                                }
                            })
                            .collect(),
                    ),
                    other => other.clone(),
                };
                *v = match &*v {
                    Value::List(l) => Value::List(l.iter().map(abs).collect()),
                    one => abs(one),
                };
            }
            "build" => {
                let fix = |m: &mut Map| {
                    if let Some((_, c)) = m.iter_mut().find(|(n, _)| n == "context")
                        && let Value::Scalar(s) = c
                        && !is_url(s)
                    {
                        *s = absolute(base, s);
                    }
                    if let Some((_, Value::Map(ctx))) =
                        m.iter_mut().find(|(n, _)| n == "additional_contexts")
                    {
                        for (_, x) in ctx.iter_mut() {
                            if let Value::Scalar(s) = x
                                && !is_url(s)
                                && !s.contains("://")
                                && (s.starts_with('.') || s.contains(['/', '\\']))
                            {
                                *s = absolute(base, s);
                            }
                        }
                    }
                };
                match v {
                    Value::Scalar(s) => {
                        if !is_url(s) {
                            *s = absolute(base, s);
                        }
                    }
                    Value::Map(m) => fix(m),
                    Value::List(_) => {}
                }
            }
            "volumes" => {
                if let Value::List(l) = v {
                    for item in l.iter_mut() {
                        match item {
                            Value::Scalar(s) => *s = absolutize_short_volume(s, base),
                            Value::Map(m) => {
                                let bind = get(m, "type").and_then(Value::text) == Some("bind");
                                if let Some((_, Value::Scalar(src))) =
                                    m.iter_mut().find(|(n, _)| n == "source")
                                    && (bind || crate::compose::is_host_path(src))
                                {
                                    *src = absolute(base, src);
                                }
                            }
                            Value::List(_) => {}
                        }
                    }
                }
            }
            "develop" => {
                if let Value::Map(d) = v
                    && let Some((_, Value::List(rules))) = d.iter_mut().find(|(n, _)| n == "watch")
                {
                    for r in rules {
                        if let Value::Map(rm) = r
                            && let Some((_, Value::Scalar(p))) =
                                rm.iter_mut().find(|(n, _)| n == "path")
                        {
                            *p = absolute(base, p);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// `./data:/x:ro`, `D:\data:/x`, `~/c:/c`: the origin against `base`; named volumes stay.
fn absolutize_short_volume(s: &str, base: &Path) -> String {
    let (origin, rest) = split_origin(s);
    match rest {
        Some(rest) if crate::compose::is_host_path(origin) => {
            format!("{}:{rest}", absolute(base, origin))
        }
        _ => s.to_string(),
    }
}

/// The origin of a short volume and what follows it (`destination[:mode]`).
fn split_origin(s: &str) -> (&str, Option<&str>) {
    let b = s.as_bytes();
    let drive =
        b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    let from = if drive { 2 } else { 0 };
    match s[from..].find(':') {
        Some(i) => (&s[..from + i], Some(&s[from + i + 1..])),
        None => (s, None),
    }
}

impl Loader<'_> {
    /// One file, with its `include`s and its `extends` already applied.
    fn load(&mut self, path: &Path, depth: u32) -> Result<Map, String> {
        if depth > 16 {
            return Err(format!("{}: include or extends too deep", path.display()));
        }
        let base = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let mut model = read_model(path, self.env)?;
        // `include`: other projects merged in; a service defined twice is an error.
        if let Some(i) = model.iter().position(|(k, _)| k == "include") {
            let (_, inc) = model.remove(i);
            let items: Vec<Value> = match inc {
                Value::List(l) => l,
                one => vec![one],
            };
            let mut included: Map = Vec::new();
            for item in items {
                let loaded = self.include(&item, &base, depth)?;
                for (section, v) in loaded {
                    let Value::Map(new) = v else { continue };
                    if !matches!(
                        section.as_str(),
                        "services" | "networks" | "volumes" | "secrets" | "configs" | "models"
                    ) {
                        continue;
                    }
                    match included.iter_mut().find(|(k, _)| *k == section) {
                        Some((_, Value::Map(have))) => {
                            for (n, x) in new {
                                if have.iter().any(|(h, _)| *h == n) {
                                    return Err(format!(
                                        "imported compose file defines conflicting {section}: {n}"
                                    ));
                                }
                                have.push((n, x));
                            }
                        }
                        _ => included.push((section, Value::Map(new))),
                    }
                }
            }
            // The file itself must not redefine what it includes.
            for (section, v) in &included {
                if let (Value::Map(inc), Some(Value::Map(own))) = (v, get(&model, section)) {
                    for (n, _) in inc {
                        if own.iter().any(|(o, _)| o == n) {
                            return Err(format!(
                                "{}: {section} {n} conflicts with an included file",
                                path.display()
                            ));
                        }
                    }
                }
            }
            model = merge_models(included, model);
        }
        // Paths of this file's services against this file's folder.
        if !mode(NO_PATHS) {
            if let Some((_, Value::Map(services))) = model.iter_mut().find(|(k, _)| k == "services")
            {
                for (_, s) in services.iter_mut() {
                    if let Value::Map(m) = s {
                        absolutize(m, &base);
                    }
                }
            }
            absolutize_top(&mut model, &base);
        }
        self.extends(&mut model, path, depth)?;
        Ok(model)
    }

    fn include(&mut self, item: &Value, base: &Path, depth: u32) -> Result<Map, String> {
        let (paths, dir, env_files) = match item {
            Value::Scalar(p) => (vec![p.clone()], None, Vec::new()),
            Value::Map(m) => {
                let paths = match get(m, "path") {
                    Some(Value::List(l)) => l
                        .iter()
                        .filter_map(|x| x.text().map(str::to_string))
                        .collect(),
                    Some(Value::Scalar(s)) => vec![s.clone()],
                    _ => return Err("include: missing path".to_string()),
                };
                let dir = get(m, "project_directory")
                    .and_then(Value::text)
                    .map(|d| PathBuf::from(absolute(base, d)));
                let env_files = match get(m, "env_file") {
                    Some(Value::List(l)) => l
                        .iter()
                        .filter_map(|x| x.text().map(|s| absolute(base, s)))
                        .collect(),
                    Some(Value::Scalar(s)) => vec![absolute(base, s)],
                    _ => Vec::new(),
                };
                for (k, _) in m {
                    if !matches!(k.as_str(), "path" | "project_directory" | "env_file") {
                        return Err(format!("include: unsupported key: {k}"));
                    }
                }
                (paths, dir, env_files)
            }
            Value::List(_) => return Err("include: invalid item".to_string()),
        };
        let files: Vec<PathBuf> = paths
            .iter()
            .map(|p| PathBuf::from(absolute(base, p)))
            .collect();
        let project_dir = dir.unwrap_or_else(|| {
            files
                .first()
                .and_then(|f| f.parent())
                .map(Path::to_path_buf)
                .unwrap_or_default()
        });
        // The included project reads its own `.env` (or the given env files).
        let mut env_list = Vec::new();
        let mut candidates = env_files;
        if candidates.is_empty() {
            candidates.push(project_dir.join(".env").to_string_lossy().into_owned());
        }
        for f in &candidates {
            if let Ok(t) = std::fs::read_to_string(f) {
                env_list.extend(crate::compose::parse_env_file(&t));
            }
        }
        let env = Env {
            process: true,
            files: env_list,
        };
        let mut inner = Loader {
            env: &env,
            warnings: Vec::new(),
        };
        let mut merged: Map = Vec::new();
        for f in &files {
            let m = inner.load(f, depth + 1)?;
            merged = merge_models(merged, m);
        }
        self.warnings.append(&mut inner.warnings);
        Ok(merged)
    }

    /// `extends`: the service is the one it extends, then its own attributes on top.
    fn extends(&mut self, model: &mut Map, path: &Path, depth: u32) -> Result<(), String> {
        let names: Vec<String> = match get(model, "services") {
            Some(Value::Map(s)) => s.iter().map(|(n, _)| n.clone()).collect(),
            _ => return Ok(()),
        };
        let mut done: BTreeSet<String> = BTreeSet::new();
        for n in names {
            let mut stack = Vec::new();
            self.extend_one(model, &n, path, depth, &mut done, &mut stack)?;
        }
        Ok(())
    }

    fn extend_one(
        &mut self,
        model: &mut Map,
        name: &str,
        path: &Path,
        depth: u32,
        done: &mut BTreeSet<String>,
        stack: &mut Vec<String>,
    ) -> Result<(), String> {
        if done.contains(name) {
            return Ok(());
        }
        if stack.iter().any(|s| s == name) {
            return Err(format!("circular reference with extends: {name}"));
        }
        stack.push(name.to_string());
        let svc = match get(model, "services") {
            Some(Value::Map(s)) => s.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone()),
            _ => None,
        };
        let Some(Value::Map(mut svc)) = svc else {
            stack.pop();
            return Ok(());
        };
        let Some(ext) = get(&svc, "extends").cloned() else {
            done.insert(name.to_string());
            stack.pop();
            return Ok(());
        };
        let ext = match normalized("extends", ext) {
            Value::Map(m) => m,
            _ => return Err(format!("service {name}: extends: expected text or a map")),
        };
        let base_name = get(&ext, "service")
            .and_then(Value::text)
            .ok_or_else(|| format!("service {name}: extends: missing service"))?
            .to_string();
        let base_svc: Map = match get(&ext, "file").and_then(Value::text) {
            Some(f) => {
                let dir = path.parent().unwrap_or(Path::new("."));
                let file = PathBuf::from(absolute(dir, f));
                let mut other = self.load(&file, depth + 1)?;
                let svcs = match get(&other, "services") {
                    Some(Value::Map(s)) => s.clone(),
                    _ => Vec::new(),
                };
                other.clear();
                svcs.into_iter()
                    .find(|(n, _)| *n == base_name)
                    .and_then(|(_, v)| match v {
                        Value::Map(m) => Some(m),
                        _ => None,
                    })
                    .ok_or_else(|| {
                        format!(
                            "cannot extend service {base_name} in {}: service not found",
                            file.display()
                        )
                    })?
            }
            None => {
                if base_name == name {
                    return Err(format!("circular reference with extends: {name}"));
                }
                self.extend_one(model, &base_name, path, depth, done, stack)?;
                match get(model, "services") {
                    Some(Value::Map(s)) => s
                        .iter()
                        .find(|(n, _)| *n == base_name)
                        .and_then(|(_, v)| v.map().map(<[_]>::to_vec))
                        .ok_or_else(|| {
                            format!("cannot extend service {base_name}: service not found")
                        })?,
                    _ => return Err("extends: no services".to_string()),
                }
            }
        };
        // Never inherited: they tie a service to its own siblings.
        let mut base_svc: Map = base_svc
            .into_iter()
            .filter(|(k, _)| !matches!(k.as_str(), "depends_on" | "volumes_from" | "links"))
            .collect();
        base_svc.retain(|(k, _)| k != "extends");
        svc.retain(|(k, _)| k != "extends");
        let merged = merge_maps(base_svc, svc);
        if let Some((_, Value::Map(services))) = model.iter_mut().find(|(k, _)| k == "services")
            && let Some((_, slot)) = services.iter_mut().find(|(n, _)| n == name)
        {
            *slot = Value::Map(merged);
        }
        done.insert(name.to_string());
        stack.pop();
        Ok(())
    }
}

/// Top-level `secrets` and `configs` with a `file`, and `volumes` with a bind `device`.
fn absolutize_top(model: &mut Map, base: &Path) {
    for section in ["secrets", "configs"] {
        if let Some((_, Value::Map(items))) = model.iter_mut().find(|(k, _)| k == section) {
            for (_, d) in items.iter_mut() {
                if let Value::Map(m) = d
                    && let Some((_, Value::Scalar(f))) = m.iter_mut().find(|(n, _)| n == "file")
                {
                    *f = absolute(base, f);
                }
            }
        }
    }
    if let Some((_, Value::Map(items))) = model.iter_mut().find(|(k, _)| k == "volumes") {
        for (_, d) in items.iter_mut() {
            if let Value::Map(m) = d
                && let Some((_, Value::Map(o))) = m.iter_mut().find(|(n, _)| n == "driver_opts")
                && let Some((_, Value::Scalar(dev))) = o.iter_mut().find(|(n, _)| n == "device")
                && (dev.starts_with('.') || dev.starts_with('~'))
            {
                *dev = absolute(base, dev);
            }
        }
    }
}

// ───────────────────────────── the project ─────────────────────────────

const DEFAULT_FILES: [&str; 4] = [
    "compose.yaml",
    "compose.yml",
    "docker-compose.yaml",
    "docker-compose.yml",
];

/// `name` as Compose wants a project name: lowercase letters, digits, `-` and `_`.
pub fn valid_project_name(n: &str) -> bool {
    n.chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && n.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
}

/// The name from a folder: as Compose derives it (invalid characters dropped).
pub fn name_from(folder: &str) -> String {
    let n: String = folder
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
        .collect();
    let n = n.trim_start_matches(['-', '_']).to_string();
    if n.is_empty() { "elfo".to_string() } else { n }
}

/// Files to load: `-f`, then `COMPOSE_FILE`, then the default names (and their override file),
/// looking in the current folder and above it.
fn find_files(o: &Options) -> Result<Vec<PathBuf>, String> {
    if !o.files.is_empty() {
        return Ok(o.files.iter().map(PathBuf::from).collect());
    }
    if let Ok(v) = std::env::var("COMPOSE_FILE")
        && !v.is_empty()
    {
        let sep = std::env::var("COMPOSE_PATH_SEPARATOR").unwrap_or_else(|_| ";".to_string());
        return Ok(v
            .split(sep.as_str())
            .filter(|f| !f.is_empty())
            .map(PathBuf::from)
            .collect());
    }
    let start = match &o.project_dir {
        Some(d) => PathBuf::from(d),
        None => std::env::current_dir().map_err(|e| e.to_string())?,
    };
    let mut dir = Some(start.as_path());
    while let Some(d) = dir {
        for f in DEFAULT_FILES {
            let p = d.join(f);
            if p.is_file() {
                let mut found = vec![p];
                let stem = if f.starts_with("compose") {
                    "compose"
                } else {
                    "docker-compose"
                };
                for ext in ["override.yaml", "override.yml"] {
                    let ov = d.join(format!("{stem}.{ext}"));
                    if ov.is_file() {
                        found.push(ov);
                        break;
                    }
                }
                return Ok(found);
            }
        }
        dir = d.parent();
    }
    Err(
        "no configuration file provided: not found (use -f, or run it in a folder with compose.yaml)"
            .to_string(),
    )
}

fn load_env_files(o: &Options, dir: &Path) -> Result<Vec<(String, String)>, String> {
    let explicit: Vec<String> = if !o.env_files.is_empty() {
        o.env_files.clone()
    } else if let Ok(v) = std::env::var("COMPOSE_ENV_FILES")
        && !v.is_empty()
    {
        v.split(',').map(str::to_string).collect()
    } else {
        Vec::new()
    };
    let mut out = Vec::new();
    if explicit.is_empty() {
        if std::env::var("COMPOSE_DISABLE_ENV_FILE").is_ok_and(|v| v == "1" || v == "true") {
            return Ok(out);
        }
        if let Ok(t) = std::fs::read_to_string(dir.join(".env")) {
            out.extend(crate::compose::parse_env_file(&t));
        }
        return Ok(out);
    }
    for f in explicit {
        let t = std::fs::read_to_string(&f)
            .map_err(|_| format!("couldn't find env file: {}", absolute(Path::new("."), &f)))?;
        out.extend(crate::compose::parse_env_file(&t));
    }
    Ok(out)
}

/// The services of a `Value` model.
fn services_of(model: &Map) -> Vec<(String, Map)> {
    match get(model, "services") {
        Some(Value::Map(s)) => s
            .iter()
            .filter_map(|(n, v)| v.map().map(|m| (n.clone(), m.to_vec())))
            .collect(),
        _ => Vec::new(),
    }
}

fn truthy(v: Option<&Value>) -> bool {
    v.and_then(Value::text)
        .is_some_and(|t| matches!(t.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1"))
}

fn declared(model: &Map, section: &str) -> Vec<(String, Map)> {
    match get(model, section) {
        Some(Value::Map(s)) => s
            .iter()
            .map(|(n, v)| (n.clone(), v.map().map(<[_]>::to_vec).unwrap_or_default()))
            .collect(),
        _ => Vec::new(),
    }
}

fn check_model(key: &str, m: &Map) -> Result<(), String> {
    for (k, _) in m {
        if !matches!(
            k.as_str(),
            "name" | "model" | "context_size" | "runtime_flags"
        ) && !k.starts_with("x-")
        {
            return Err(format!(
                "models.{key}: additional property {k} is not allowed"
            ));
        }
    }
    if get(m, "model")
        .and_then(Value::text)
        .is_none_or(str::is_empty)
    {
        return Err(format!("models.{key}: model is required"));
    }
    if let Some(n) = get(m, "context_size")
        && n.text().is_none_or(|t| t.parse::<u64>().is_err())
    {
        return Err(format!("models.{key}: context_size must be a number"));
    }
    Ok(())
}

fn labels_of(m: &Map) -> Vec<(String, String)> {
    match get(m, "labels").cloned().map(|v| normalized("labels", v)) {
        Some(Value::Map(l)) => l
            .into_iter()
            .map(|(k, v)| (k, v.text().unwrap_or("").to_string()))
            .collect(),
        _ => Vec::new(),
    }
}

/// Loads and resolves the project.
/// Depth-first walk of `depends_on` from the last name in `path`; returns the loop it finds.
fn find_cycle(services: &[(String, Map)], path: &mut Vec<String>) -> Option<Vec<String>> {
    let last = path.last()?.clone();
    let (_, s) = services.iter().find(|(n, _)| *n == last)?;
    let Some(Value::Map(d)) = get(s, "depends_on") else {
        return None;
    };
    for (dep, _) in d {
        if let Some(i) = path.iter().position(|p| p == dep) {
            let mut c = path[i..].to_vec();
            c.push(dep.clone());
            return Some(c);
        }
        path.push(dep.clone());
        if let Some(c) = find_cycle(services, path) {
            return Some(c);
        }
        path.pop();
    }
    None
}

/// `config --no-interpolate`.
pub const NO_INTERPOLATE: u8 = 1;
/// `config --no-path-resolution`.
pub const NO_PATHS: u8 = 2;
/// `config --no-consistency`.
pub const NO_CONSISTENCY: u8 = 4;

static MODE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub fn set_mode(bits: u8) {
    MODE.store(bits, std::sync::atomic::Ordering::SeqCst);
}

fn mode(bit: u8) -> bool {
    MODE.load(std::sync::atomic::Ordering::SeqCst) & bit != 0
}

pub fn load(o: &Options) -> Result<Resolved, String> {
    let files = find_files(o)?;
    let first = files.first().ok_or("no configuration file provided")?;
    let dir = match &o.project_dir {
        Some(d) => PathBuf::from(absolute(&std::env::current_dir().unwrap_or_default(), d)),
        None => {
            if first.as_os_str() == "-" {
                std::env::current_dir().unwrap_or_default()
            } else {
                let abs = PathBuf::from(absolute(
                    &std::env::current_dir().unwrap_or_default(),
                    &first.to_string_lossy(),
                ));
                abs.parent().map(Path::to_path_buf).unwrap_or_default()
            }
        }
    };
    let env = Env {
        process: true,
        files: load_env_files(o, &dir)?,
    };
    let mut loader = Loader {
        env: &env,
        warnings: Vec::new(),
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut abs_files = Vec::new();
    let mut model: Map = Vec::new();
    for f in &files {
        let abs = if f.as_os_str() == "-" {
            f.clone()
        } else {
            PathBuf::from(absolute(&cwd, &f.to_string_lossy()))
        };
        let m = loader.load(&abs, 0)?;
        model = merge_models(model, m);
        abs_files.push(abs);
    }
    let model: Map = match clean(Value::Map(model)) {
        Value::Map(m) => m,
        _ => Vec::new(),
    };

    // The project name.
    let explicit = o.project_name.clone().or_else(|| {
        std::env::var("COMPOSE_PROJECT_NAME")
            .ok()
            .filter(|n| !n.is_empty())
    });
    let name = match explicit {
        Some(n) => {
            let lower = n.to_lowercase();
            if !valid_project_name(&lower) {
                return Err(format!(
                    "invalid project name \"{n}\": it must contain only lowercase letters, digits, dashes and underscores, and start with a letter or number"
                ));
            }
            lower
        }
        None => match get(&model, "name")
            .and_then(Value::text)
            .filter(|n| !n.is_empty())
        {
            Some(n) => {
                if !valid_project_name(n) {
                    return Err(format!("invalid project name \"{n}\""));
                }
                n.to_string()
            }
            None => name_from(
                &dir.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
        },
    };

    let mut r = Resolved {
        name,
        dir,
        files: abs_files,
        env: env.all(),
        warnings: std::mem::take(&mut loader.warnings),
        ..Resolved::default()
    };
    r.raw = Value::Map(model.clone());
    build(&mut r, model, o)?;
    Ok(r)
}

fn build(r: &mut Resolved, model: Map, o: &Options) -> Result<(), String> {
    for (k, _) in &model {
        match k.as_str() {
            "name" | "services" | "networks" | "volumes" | "secrets" | "configs" | "models" => {}
            "version" => r
                .warnings
                .push("the attribute `version` is obsolete, it will be ignored".to_string()),
            x if x.starts_with("x-") => {}
            other => return Err(format!("compose: top-level key not supported: {other}")),
        }
    }
    let mut services = services_of(&model);
    if services.is_empty() {
        return Err("no service selected".to_string());
    }

    // Profiles.
    let mut active: BTreeSet<String> = o.profiles.iter().cloned().collect();
    if let Ok(p) = std::env::var("COMPOSE_PROFILES") {
        active.extend(p.split(',').filter(|s| !s.is_empty()).map(str::to_string));
    }
    let all = active.contains("*");
    let profile_of = |s: &Map| -> Vec<String> {
        match get(s, "profiles")
            .cloned()
            .map(|v| normalized("profiles", v))
        {
            Some(Value::List(l)) => l
                .iter()
                .filter_map(|x| x.text().map(str::to_string))
                .collect(),
            _ => Vec::new(),
        }
    };
    let mut enabled: BTreeSet<String> = services
        .iter()
        .filter(|(_, s)| {
            let p = profile_of(s);
            p.is_empty() || all || p.iter().any(|x| active.contains(x))
        })
        .map(|(n, _)| n.clone())
        .collect();
    // A named service brings its profile and what it depends on.
    let mut queue: Vec<String> = Vec::new();
    for t in &o.targets {
        if !services.iter().any(|(n, _)| n == t) {
            return Err(format!("no such service: {t}"));
        }
        queue.push(t.clone());
    }
    while let Some(n) = queue.pop() {
        if !enabled.insert(n.clone()) && !o.targets.contains(&n) {
            continue;
        }
        if let Some((_, s)) = services.iter().find(|(x, _)| *x == n)
            && let Some(Value::Map(d)) = get(s, "depends_on")
                .cloned()
                .map(|v| normalized("depends_on", v))
        {
            for (dep, _) in d {
                if !enabled.contains(&dep) {
                    queue.push(dep);
                }
            }
        }
    }
    r.disabled = services
        .iter()
        .filter(|(n, _)| !enabled.contains(n))
        .map(|(n, _)| n.clone())
        .collect();
    services.retain(|(n, _)| enabled.contains(n));
    for (n, s) in &mut services {
        s.retain(|(k, _)| k != "profiles");
        // `depends_on` always in its long form (a map), as Docker prints it.
        if let Some(v) = get(s, "depends_on").cloned() {
            set(s, "depends_on", normalized("depends_on", v));
        }
        if let Some((_, Value::Map(d))) = s.iter_mut().find(|(k, _)| k == "depends_on") {
            let mut keep = Vec::new();
            for (dep, opts) in std::mem::take(d) {
                if enabled.contains(&dep) {
                    keep.push((dep, opts));
                } else if !mode(NO_CONSISTENCY)
                    && (truthy(opts.map().and_then(|m| get(m, "required")))
                        || opts.map().and_then(|m| get(m, "required")).is_none())
                {
                    return Err(format!(
                        "service \"{n}\" depends on service \"{dep}\" which is undefined or disabled by profiles"
                    ));
                }
            }
            *d = keep;
        }
    }
    for (n, s) in &services {
        if let Some(Value::Map(d)) = get(s, "depends_on") {
            for (dep, _) in d {
                if !mode(NO_CONSISTENCY) && !services.iter().any(|(x, _)| x == dep) {
                    return Err(format!(
                        "service \"{n}\" depends on undefined service \"{dep}\": invalid compose project"
                    ));
                }
            }
        }
    }

    // A cycle in `depends_on` (Docker: "dependency cycle detected: a -> b -> a").
    for (start, _) in &services {
        let mut path = vec![start.clone()];
        if !mode(NO_CONSISTENCY)
            && let Some(cycle) = find_cycle(&services, &mut path)
        {
            return Err(format!("dependency cycle detected: {}", cycle.join(" -> ")));
        }
    }

    // `volumes_from` and `label_file`, before anything is renamed.
    let snapshot = services.clone();
    for (n, s) in &mut services {
        volumes_from(n, s, &snapshot)?;
        label_file(s)?;
    }

    // Declared volumes and networks.
    let vol_decls = declared(&model, "volumes");
    let net_decls = declared(&model, "networks");
    let project = r.name.clone();
    let decl = |key: &str, d: &Map, internal: bool| -> Decl {
        let external = match get(d, "external") {
            Some(Value::Map(_)) => true,
            other => truthy(other),
        };
        let given = get(d, "name")
            .and_then(Value::text)
            .filter(|n| !n.is_empty());
        let name = match (given, external) {
            (Some(n), _) => n.to_string(),
            (None, true) => match get(d, "external") {
                Some(Value::Map(e)) => get(e, "name")
                    .and_then(Value::text)
                    .unwrap_or(key)
                    .to_string(),
                _ => key.to_string(),
            },
            (None, false) => format!("{project}_{key}"),
        };
        Decl {
            key: key.to_string(),
            name,
            external,
            internal,
            labels: labels_of(d),
            driver_opts: match get(d, "driver_opts")
                .cloned()
                .map(|v| normalized("driver_opts", v))
            {
                Some(Value::Map(m)) => m
                    .into_iter()
                    .map(|(k, v)| (k, v.text().unwrap_or("").to_string()))
                    .collect(),
                _ => Vec::new(),
            },
            create: Vec::new(),
            used: false,
        }
    };
    r.volumes = vol_decls.iter().map(|(k, d)| decl(k, d, false)).collect();
    r.networks = net_decls
        .iter()
        .map(|(k, d)| {
            let mut n = decl(k, d, truthy(get(d, "internal")));
            n.create = network_flags(d, &n);
            n
        })
        .collect();
    for (k, d) in &vol_decls {
        if let Some(drv) = get(d, "driver").and_then(Value::text)
            && drv != "local"
        {
            return Err(format!("volume {k}: plugin \"{drv}\" not found"));
        }
    }

    let secrets = declared(&model, "secrets");
    let configs = declared(&model, "configs");

    for (n, s) in &mut services {
        names_of_volumes(n, s, r, &vol_decls)?;
        names_of_networks(n, s, r)?;
        mount_secrets(n, s, r, "secrets", &secrets)?;
        mount_secrets(n, s, r, "configs", &configs)?;
        build_secrets(n, s, r, &secrets)?;
        if let Some((_, Value::Map(b))) = s.iter_mut().find(|(k, _)| k == "build") {
            let _ = b;
        }
        // The image of a service that is built.
        if get(s, "build").is_some() && get(s, "image").is_none() {
            set(s, "image", text(&format!("{}-{n}", r.name)));
        }
        if let Some(v) = get(s, "models").cloned() {
            set(s, "models", normalized("models", v));
        }
        if get(s, "image").is_none() && get(s, "build").is_none() && get(s, "provider").is_none() {
            return Err(format!(
                "service \"{n}\" has neither an image nor a build context specified: invalid compose project"
            ));
        }
        for key in ["secrets", "configs"] {
            s.retain(|(k, _)| k != key);
        }
    }

    let models = declared(&model, "models");
    for (k, m) in &models {
        check_model(k, m)?;
    }
    for (n, s) in &services {
        if let Some(Value::Map(used)) = get(s, "models")
            && let Some((k, _)) = used.iter().find(|u| !models.iter().any(|m| m.0 == u.0))
        {
            return Err(format!("service \"{n}\" refers to undefined model {k}"));
        }
        if let Some(p) = get(s, "provider")
            && p.map()
                .and_then(|p| get(p, "type"))
                .and_then(Value::text)
                .is_none_or(str::is_empty)
        {
            return Err(format!("service \"{n}\": provider.type is required"));
        }
    }

    // The resolved model.
    let mut doc: Map = vec![("name".to_string(), text(&r.name))];
    doc.push((
        "services".to_string(),
        Value::Map(
            services
                .iter()
                .map(|(n, s)| (n.clone(), Value::Map(s.clone())))
                .collect(),
        ),
    ));
    r.services = services.iter().map(|(n, _)| n.clone()).collect();
    for (k, v) in model {
        if k.starts_with("x-") || k == "models" {
            doc.push((k, v));
        }
    }
    r.doc = Value::Map(doc);
    Ok(())
}

/// `volumes_from: [other, container:name:ro]`: the volumes of another service or container.
fn volumes_from(name: &str, s: &mut Map, all: &[(String, Map)]) -> Result<(), String> {
    let list = match get(s, "volumes_from")
        .cloned()
        .map(|v| normalized("volumes_from", v))
    {
        Some(Value::List(l)) => l,
        _ => return Ok(()),
    };
    let mut own: Vec<Value> = match get(s, "volumes").cloned() {
        Some(Value::List(l)) => l,
        _ => Vec::new(),
    };
    for item in list {
        let t = item.text().unwrap_or("");
        let parts: Vec<&str> = t.split(':').collect();
        let (source, ro) = match parts.as_slice() {
            ["container", n] => (format!("container:{n}"), false),
            ["container", n, m] => (format!("container:{n}"), *m == "ro"),
            [n] => ((*n).to_string(), false),
            [n, m] => ((*n).to_string(), *m == "ro"),
            _ => return Err(format!("service {name}: volumes_from: invalid format: {t}")),
        };
        let theirs: Vec<Value> = if let Some(c) = source.strip_prefix("container:") {
            crate::engine::container_volumes(c)
                .map_err(|e| format!("service {name}: volumes_from {c}: {e}"))?
        } else {
            let (_, other) = all.iter().find(|(n, _)| *n == source).ok_or_else(|| {
                format!("service {name}: volumes_from: no such service: {source}")
            })?;
            match get(other, "volumes") {
                Some(Value::List(l)) => l.clone(),
                _ => Vec::new(),
            }
        };
        for v in theirs {
            let v = if ro { read_only(v) } else { v };
            let id = item_key("volumes", &v);
            if id.is_some() && own.iter().any(|x| item_key("volumes", x) == id) {
                continue;
            }
            own.push(v);
        }
    }
    s.retain(|(k, _)| k != "volumes_from");
    set(s, "volumes", Value::List(own));
    Ok(())
}

fn read_only(v: Value) -> Value {
    match v {
        Value::Scalar(s) => {
            let (_, rest) = split_origin(&s);
            match rest {
                Some(r) if r.contains(':') => {
                    let (dest, mode) = r.split_once(':').unwrap_or((r, ""));
                    let _ = mode;
                    let origin = &s[..s.len() - r.len() - 1];
                    Value::Scalar(format!("{origin}:{dest}:ro"))
                }
                Some(_) => Value::Scalar(format!("{s}:ro")),
                None => Value::Scalar(s),
            }
        }
        Value::Map(mut m) => {
            set(&mut m, "read_only", text("true"));
            Value::Map(m)
        }
        other => other,
    }
}

/// `label_file`: lines `K=V` become labels.
fn label_file(s: &mut Map) -> Result<(), String> {
    let files = match get(s, "label_file")
        .cloned()
        .map(|v| normalized("label_file", v))
    {
        Some(Value::List(l)) => l,
        _ => return Ok(()),
    };
    let mut labels: Map = match get(s, "labels").cloned().map(|v| normalized("labels", v)) {
        Some(Value::Map(m)) => m,
        _ => Vec::new(),
    };
    let mut from_files: Map = Vec::new();
    for f in files {
        let path = f.text().unwrap_or("");
        let t = std::fs::read_to_string(path).map_err(|e| format!("label_file {path}: {e}"))?;
        for (k, v) in crate::compose::parse_env_file(&t) {
            from_files.retain(|(x, _)| *x != k);
            from_files.push((k, text(&v)));
        }
    }
    // The labels written in the service win.
    for (k, v) in from_files {
        if !labels.iter().any(|(x, _)| *x == k) {
            labels.push((k, v));
        }
    }
    s.retain(|(k, _)| k != "label_file");
    set(s, "labels", Value::Map(labels));
    Ok(())
}

/// Volumes by their final name; `driver_opts` of a bind kind become a bind mount.
fn names_of_volumes(
    svc: &str,
    s: &mut Map,
    r: &mut Resolved,
    decls: &[(String, Map)],
) -> Result<(), String> {
    let Some((_, Value::List(items))) = s.iter_mut().find(|(k, _)| k == "volumes") else {
        return Ok(());
    };
    for item in items.iter_mut() {
        // (is a named volume, its name, where the name is written)
        let named: Option<String> = match &*item {
            Value::Scalar(t) => {
                let (origin, rest) = split_origin(t);
                (rest.is_some() && !crate::compose::is_host_path(origin))
                    .then(|| origin.to_string())
            }
            Value::Map(m) => {
                let kind = get(m, "type").and_then(Value::text).unwrap_or("volume");
                (kind == "volume")
                    .then(|| get(m, "source").and_then(Value::text).map(str::to_string))
                    .flatten()
            }
            Value::List(_) => None,
        };
        let Some(key) = named else { continue };
        let Some(i) = r.volumes.iter().position(|d| d.key == key) else {
            if !mode(NO_CONSISTENCY) {
                return Err(format!(
                    "service \"{svc}\" refers to undefined volume {key}: invalid compose project"
                ));
            }
            continue;
        };
        r.volumes[i].used = true;
        let d = r.volumes[i].clone();
        let decl_map = &decls
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, m)| m.clone())
            .unwrap_or_default();
        let _ = decl_map;
        // `type: none, o: bind, device: /path`: a bind mount of that path.
        let bind = d
            .driver_opts
            .iter()
            .find(|(k, _)| k == "device")
            .map(|(_, v)| v.clone());
        let is_bind = d.driver_opts.iter().any(|(k, v)| {
            (k == "o" && v.split(',').any(|x| x == "bind")) || (k == "type" && v == "none")
        });
        match (&*item, bind, is_bind) {
            (Value::Scalar(t), Some(dev), true) => {
                let (_, rest) = split_origin(t);
                *item = Value::Scalar(format!("{dev}:{}", rest.unwrap_or("")));
            }
            (Value::Map(m), Some(dev), true) => {
                let mut m = m.clone();
                set(&mut m, "type", text("bind"));
                set(&mut m, "source", text(&dev));
                *item = Value::Map(m);
            }
            (Value::Scalar(t), _, _) => {
                let (_, rest) = split_origin(t);
                *item = Value::Scalar(format!("{}:{}", d.name, rest.unwrap_or("")));
            }
            (Value::Map(m), _, _) => {
                let mut m = m.clone();
                set(&mut m, "source", text(&d.name));
                *item = Value::Map(m);
            }
            _ => {}
        }
    }
    Ok(())
}

/// The `networks` of a service by final name, with the service's own name as an alias.
fn names_of_networks(svc: &str, s: &mut Map, r: &mut Resolved) -> Result<(), String> {
    if get(s, "network_mode").is_some() {
        if get(s, "networks").is_some() {
            return Err(format!(
                "service {svc} declares mutually exclusive `network_mode` and `networks`: invalid compose project"
            ));
        }
        return Ok(());
    }
    let current = get(s, "networks")
        .cloned()
        .map(|v| normalized("networks", v));
    let list: Map = match current {
        Some(Value::Map(m)) if !m.is_empty() => m,
        _ => vec![("default".to_string(), Value::Map(Vec::new()))],
    };
    let mut out: Map = Vec::new();
    for (key, opts) in list {
        let idx = match r.networks.iter().position(|d| d.key == key) {
            Some(i) => i,
            None if key == "default" => {
                r.networks.push(Decl {
                    key: "default".into(),
                    name: format!("{}_default", r.name),
                    ..Decl::default()
                });
                r.networks.len() - 1
            }
            None if mode(NO_CONSISTENCY) => {
                r.networks.push(Decl {
                    key: key.clone(),
                    name: format!("{}_{key}", r.name),
                    ..Decl::default()
                });
                r.networks.len() - 1
            }
            None => {
                return Err(format!(
                    "service \"{svc}\" refers to undefined network {key}: invalid compose project"
                ));
            }
        };
        r.networks[idx].used = true;
        let mut opts = opts.map().map(<[_]>::to_vec).unwrap_or_default();
        // Options of the bridge driver: there is no bridge to hand them to.
        opts.retain(|(x, _)| x != "driver_opts");
        out.push((r.networks[idx].name.clone(), Value::Map(opts)));
    }
    set(s, "networks", Value::Map(out));
    Ok(())
}

/// The `network create` flags of a network declaration.
fn network_flags(d: &Map, n: &Decl) -> Vec<(String, Option<String>)> {
    let mut out: Vec<(String, Option<String>)> = Vec::new();
    let mut flag = |name: &str, value: String| out.push((name.to_string(), Some(value)));
    if let Some(driver) = get(d, "driver").and_then(Value::text)
        && driver != "default"
        && !driver.is_empty()
    {
        flag("--driver", driver.to_string());
    }
    for (key, name) in [("internal", "--internal"), ("attachable", "--attachable")] {
        if truthy(get(d, key)) {
            flag(name, "true".to_string());
        }
    }
    if truthy(get(d, "enable_ipv6")) {
        flag("--ipv6", "true".to_string());
    }
    if get(d, "enable_ipv4").is_some() && !truthy(get(d, "enable_ipv4")) {
        flag("--ipv4", "false".to_string());
    }
    for (k, v) in &n.driver_opts {
        flag("--opt", format!("{k}={v}"));
    }
    let config = match get(d, "ipam")
        .and_then(Value::map)
        .and_then(|i| get(i, "config"))
    {
        Some(Value::List(l)) => l.iter().filter_map(Value::map).collect(),
        _ => Vec::new(),
    };
    for c in config {
        for (key, name) in [
            ("subnet", "--subnet"),
            ("gateway", "--gateway"),
            ("ip_range", "--ip-range"),
        ] {
            if let Some(v) = get(c, key).and_then(Value::text) {
                flag(name, v.to_string());
            }
        }
        if let Some(aux) = get(c, "aux_addresses").and_then(Value::map) {
            for (host, address) in aux {
                flag(
                    "--aux-address",
                    format!("{host}={}", address.text().unwrap_or("")),
                );
            }
        }
    }
    out
}

/// `secrets` / `configs` of a service become read-only bind mounts of the file.
fn mount_secrets(
    svc: &str,
    s: &mut Map,
    r: &mut Resolved,
    kind: &str,
    decls: &[(String, Map)],
) -> Result<(), String> {
    let list = match get(s, kind).cloned() {
        Some(Value::List(l)) => l,
        _ => return Ok(()),
    };
    let mut volumes: Vec<Value> = match get(s, "volumes").cloned() {
        Some(Value::List(l)) => l,
        _ => Vec::new(),
    };
    for item in list {
        let (source, target, extras): (String, Option<String>, Option<[u32; 3]>) = match &item {
            Value::Scalar(n) => (n.clone(), None, None),
            Value::Map(m) => (
                get(m, "source")
                    .and_then(Value::text)
                    .unwrap_or("")
                    .to_string(),
                get(m, "target").and_then(Value::text).map(str::to_string),
                owner_of(m).map_err(|e| format!("service {svc}: {kind}: {e}"))?,
            ),
            Value::List(_) => return Err(format!("service {svc}: {kind}: invalid item")),
        };
        let Some((_, d)) = decls.iter().find(|(k, _)| *k == source) else {
            return Err(format!(
                "service \"{svc}\" refers to undefined {} {source}: invalid compose project",
                kind.trim_end_matches('s')
            ));
        };
        if let Some(why) = unset_variable(r, kind, &source, d) {
            r.unset.push((svc.to_string(), why));
            continue;
        }
        // Like Compose: `uid`, `gid` and `mode` apply to what it creates (`content` and
        // `environment`), not to a `file` of the host.
        let host = match extras {
            Some(owner) if get(d, "file").is_none() => {
                let shared = materialize(r, kind, &source, d)?;
                owned_copy(&shared, svc, owner)?
            }
            _ => materialize(r, kind, &source, d)?,
        };
        let target = match target {
            Some(t) if t.starts_with('/') => t,
            Some(t) => format!("/run/secrets/{t}"),
            None if kind == "secrets" => format!("/run/secrets/{source}"),
            None => format!("/{source}"),
        };
        if extras.is_some() && get(d, "file").is_some() {
            r.warnings.push(format!(
                "service {svc}: {kind} {source}: `uid`, `gid` and `mode` are not supported for a \
                 `file`, they are ignored"
            ));
        }
        volumes.retain(|v| item_key("volumes", v).as_deref() != Some(target.as_str()));
        volumes.push(Value::Map(vec![
            ("type".into(), text("bind")),
            ("source".into(), text(&host)),
            ("target".into(), text(&target)),
            ("read_only".into(), text("true")),
        ]));
    }
    set(s, "volumes", Value::List(volumes));
    Ok(())
}

/// Why a secret or config of `environment` cannot be made, if its variable is not set.
fn unset_variable(r: &Resolved, kind: &str, name: &str, d: &Map) -> Option<String> {
    let variable = get(d, "environment").and_then(Value::text)?;
    let given =
        truthy(get(d, "external")) || get(d, "file").is_some() || get(d, "content").is_some();
    (!given && r_env(r, variable).is_none())
        .then(|| format!("{kind} {name}: environment variable {variable} is not set"))
}

/// `uid`, `gid` and `mode` of a secret or config, with Compose's defaults; `None`: none given.
fn owner_of(m: &Map) -> Result<Option<[u32; 3]>, String> {
    let text = |k: &str| get(m, k).and_then(Value::text);
    if ["uid", "gid", "mode"].iter().all(|k| text(k).is_none()) {
        return Ok(None);
    }
    let id = |k: &str| {
        text(k).map_or(Ok(0), |v| {
            v.parse::<u32>().map_err(|_| format!("invalid {k}: {v}"))
        })
    };
    // The mode is octal (`0400`, `0o400` or `"0400"`).
    let mode = text("mode").map_or(Ok(0o444), |v| {
        let digits = v.strip_prefix("0o").unwrap_or(v);
        u32::from_str_radix(digits, 8).map_err(|_| format!("invalid mode: {v}"))
    })?;
    Ok(Some([id("uid")?, id("gid")?, mode]))
}

/// A copy of `from` for one service, with its own owner and mode.
fn owned_copy(from: &str, svc: &str, [uid, gid, mode]: [u32; 3]) -> Result<String, String> {
    let to = std::path::PathBuf::from(format!("{from}.{svc}"));
    let fail = |e: std::io::Error| format!("{}: {e}", to.display());
    // A read-only file of an earlier run is replaced.
    let _ = crate::files::disk::change_mode(&to, 0o600);
    std::fs::copy(from, &to).map_err(fail)?;
    crate::files::permissions::register_root(&to);
    crate::files::disk::change_owner(&to, uid, gid).map_err(fail)?;
    crate::files::disk::change_mode(&to, mode).map_err(fail)?;
    Ok(to.to_string_lossy().into_owned())
}

/// The file behind a secret or config: its `file`, or the text of `content` / `environment`
/// written under the project's folder in the Elfo home.
fn materialize(r: &Resolved, kind: &str, name: &str, d: &Map) -> Result<String, String> {
    if truthy(get(d, "external")) || matches!(get(d, "external"), Some(Value::Map(_))) {
        return Err(format!(
            "{kind} {name}: external {kind} are not supported (there is no {kind} store)"
        ));
    }
    if let Some(f) = get(d, "file").and_then(Value::text) {
        if !Path::new(f).exists() {
            return Err(format!("{kind} {name}: file {f} not found"));
        }
        return Ok(f.to_string());
    }
    let content = if let Some(c) = get(d, "content").and_then(Value::text) {
        c.to_string()
    } else if let Some(e) = get(d, "environment").and_then(Value::text) {
        r_env(r, e).ok_or_else(|| format!("{kind} {name}: environment variable {e} is not set"))?
    } else {
        return Err(format!(
            "{kind} {name}: needs `file`, `content` or `environment`"
        ));
    };
    let dir = crate::store::home()
        .join("projects")
        .join(&r.name)
        .join(kind);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let p = dir.join(name);
    std::fs::write(&p, content).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(p.to_string_lossy().into_owned())
}

fn r_env(r: &Resolved, k: &str) -> Option<String> {
    r.env.iter().find(|(x, _)| x == k).map(|(_, v)| v.clone())
}

/// `build.secrets`: `{source: id, file: path}` for each one.
fn build_secrets(
    svc: &str,
    s: &mut Map,
    r: &mut Resolved,
    decls: &[(String, Map)],
) -> Result<(), String> {
    let Some((_, Value::Map(b))) = s.iter_mut().find(|(k, _)| k == "build") else {
        return Ok(());
    };
    let Some((_, Value::List(list))) = b.iter_mut().find(|(k, _)| k == "secrets") else {
        return Ok(());
    };
    for item in list.iter_mut() {
        let source = match &*item {
            Value::Scalar(n) => n.clone(),
            Value::Map(m) => get(m, "source")
                .and_then(Value::text)
                .unwrap_or("")
                .to_string(),
            Value::List(_) => continue,
        };
        let Some((_, d)) = decls.iter().find(|(k, _)| *k == source) else {
            return Err(format!(
                "service \"{svc}\": build secret {source} is not declared in secrets"
            ));
        };
        if let Some(why) = unset_variable(r, "secrets", &source, d) {
            r.unset.push((svc.to_string(), why));
            continue;
        }
        let host = materialize(r, "secrets", &source, d)?;
        *item = Value::Map(vec![
            ("source".into(), text(&source)),
            ("target".into(), text(&host)),
        ]);
    }
    Ok(())
}

// ───────────────────────────── output ─────────────────────────────

/// Plain JSON of a model (every scalar a string, like it was read).
pub fn to_json(v: &Value) -> serde_json::Value {
    match v {
        Value::Scalar(s) => serde_json::Value::String(s.clone()),
        Value::List(l) => serde_json::Value::Array(l.iter().map(to_json).collect()),
        Value::Map(m) => {
            serde_json::Value::Object(m.iter().map(|(k, x)| (k.clone(), to_json(x))).collect())
        }
    }
}

/// JSON with the types Compose prints: booleans and numbers where the key is not a free text.
pub fn to_typed_json(v: &Value, key: &str) -> serde_json::Value {
    const FREE: &[&str] = &[
        "environment",
        "labels",
        "args",
        "driver_opts",
        "extra_hosts",
        "sysctls",
        "annotations",
        "additional_contexts",
        "command",
        "entrypoint",
        "test",
    ];
    match v {
        Value::Scalar(s) => {
            let free = FREE.contains(&key);
            if !free && (s == "true" || s == "false") {
                return serde_json::Value::Bool(s == "true");
            }
            if !free
                && !s.is_empty()
                && s.len() < 16
                && s.bytes().all(|b| b.is_ascii_digit())
                && (s == "0" || !s.starts_with('0'))
                && !matches!(key, "published" | "target" | "user" | "name" | "image")
                && let Ok(n) = s.parse::<i64>()
            {
                return serde_json::json!(n);
            }
            serde_json::Value::String(s.clone())
        }
        Value::List(l) => {
            serde_json::Value::Array(l.iter().map(|x| to_typed_json(x, key)).collect())
        }
        Value::Map(m) => serde_json::Value::Object(
            m.iter()
                .map(|(k, x)| {
                    let child = if FREE.contains(&key) { key } else { k.as_str() };
                    (k.clone(), to_typed_json(x, child))
                })
                .collect(),
        ),
    }
}

/// YAML of a model, the way `docker compose config` writes it.
pub fn to_yaml(v: &serde_json::Value) -> String {
    fn scalar(v: &serde_json::Value) -> String {
        match v {
            serde_json::Value::String(s) => quote(s),
            serde_json::Value::Null => "null".into(),
            other => other.to_string(),
        }
    }
    fn quote(s: &str) -> String {
        let plain = !s.is_empty()
            && s.chars().all(|c| {
                c.is_ascii_alphanumeric()
                    || matches!(
                        c,
                        '-' | '_'
                            | '.'
                            | '/'
                            | ':'
                            | '@'
                            | '+'
                            | ','
                            | '='
                            | '%'
                            | '\\'
                            | ' '
                            | '('
                            | ')'
                            | '*'
                            | '?'
                            | '$'
                            | '{'
                            | '}'
                            | '['
                            | ']'
                            | '<'
                            | '>'
                            | '#'
                    )
            })
            && !s.starts_with([
                ' ', '-', '?', ':', '[', '{', '}', ']', '#', '*', '&', '!', '|', '>', '%', '@', '`',
            ])
            && !s.ends_with(' ')
            && !s.contains(": ")
            && !s.contains(" #")
            && !matches!(
                s.to_ascii_lowercase().as_str(),
                "true" | "false" | "yes" | "no" | "on" | "off" | "null" | "~"
            )
            && s.parse::<f64>().is_err();
        if plain {
            s.to_string()
        } else {
            serde_json::Value::String(s.to_string()).to_string()
        }
    }
    fn write(v: &serde_json::Value, indent: usize, out: &mut String) {
        let pad = " ".repeat(indent);
        match v {
            serde_json::Value::Object(m) if !m.is_empty() => {
                for (k, x) in m {
                    match x {
                        serde_json::Value::Object(i) if !i.is_empty() => {
                            out.push_str(&format!("{pad}{}:\n", quote(k)));
                            write(x, indent + 2, out);
                        }
                        serde_json::Value::Array(i) if !i.is_empty() => {
                            out.push_str(&format!("{pad}{}:\n", quote(k)));
                            write(x, indent + 2, out);
                        }
                        serde_json::Value::Object(_) => {
                            out.push_str(&format!("{pad}{}: {{}}\n", quote(k)))
                        }
                        serde_json::Value::Array(_) => {
                            out.push_str(&format!("{pad}{}: []\n", quote(k)))
                        }
                        _ => out.push_str(&format!("{pad}{}: {}\n", quote(k), scalar(x))),
                    }
                }
            }
            serde_json::Value::Array(l) => {
                for x in l {
                    match x {
                        serde_json::Value::Object(m) if !m.is_empty() => {
                            let mut inner = String::new();
                            write(x, indent + 2, &mut inner);
                            let rest = inner.trim_start_matches(' ');
                            out.push_str(&format!("{pad}- {rest}"));
                        }
                        serde_json::Value::Array(_) => {
                            let mut inner = String::new();
                            write(x, indent + 2, &mut inner);
                            let rest = inner.trim_start_matches(' ');
                            out.push_str(&format!("{pad}- {rest}"));
                        }
                        _ => out.push_str(&format!("{pad}- {}\n", scalar(x))),
                    }
                }
            }
            _ => out.push_str(&format!("{pad}{}\n", scalar(v))),
        }
    }
    let mut out = String::new();
    write(v, 0, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(t: &str) -> Map {
        match yaml::parse(t).unwrap() {
            Value::Map(m) => m,
            _ => panic!(),
        }
    }

    fn svc<'a>(m: &'a Map, n: &str) -> &'a [(String, Value)] {
        get(m, "services")
            .and_then(Value::map)
            .unwrap()
            .iter()
            .find(|(k, _)| k == n)
            .and_then(|(_, v)| v.map())
            .unwrap()
    }

    #[test]
    fn merge_appends_lists_and_replaces_commands() {
        let a = model(
            "services:\n  web:\n    image: a\n    command: [x, y]\n    ports: ['80:80']\n    environment:\n      - A=1\n      - B=2\n    volumes:\n      - /one:/data\n",
        );
        let b = model(
            "services:\n  web:\n    image: b\n    command: [z]\n    ports: ['81:81']\n    environment:\n      B: 3\n    volumes:\n      - /two:/data\n      - /three:/more\n  db:\n    image: d\n",
        );
        let m = merge_models(a, b);
        let web = svc(&m, "web");
        assert_eq!(get(web, "image").and_then(Value::text), Some("b"));
        assert_eq!(get(web, "command"), Some(&Value::List(vec![text("z")])));
        assert_eq!(get(web, "ports").and_then(Value::list).unwrap().len(), 2);
        let env = get(web, "environment").and_then(Value::map).unwrap();
        assert_eq!(env.len(), 2);
        assert_eq!(env[1].1.text(), Some("3"));
        let vols = get(web, "volumes").and_then(Value::list).unwrap();
        assert_eq!(vols.len(), 2, "the same target is replaced");
        assert_eq!(vols[0].text(), Some("/two:/data"));
        assert!(
            get(
                get(&m, "services")
                    .and_then(Value::map)
                    .map(|_| &m)
                    .unwrap(),
                "services"
            )
            .is_some()
        );
    }

    #[test]
    fn reset_and_override_tags() {
        let a = model("services:\n  web:\n    image: a\n    ports: ['80:80']\n    command: x\n");
        let b = model("services:\n  web:\n    ports: !reset []\n    command: !override [y]\n");
        let m = match clean(Value::Map(merge_models(a, b))) {
            Value::Map(m) => m,
            _ => panic!(),
        };
        let web = svc(&m, "web");
        assert!(get(web, "ports").is_none());
        assert_eq!(get(web, "command"), Some(&Value::List(vec![text("y")])));
    }

    #[test]
    fn short_volume_origin_and_drive_letters() {
        assert_eq!(split_origin("D:\\x:/y:ro"), ("D:\\x", Some("/y:ro")));
        assert_eq!(split_origin("data:/y"), ("data", Some("/y")));
        let base = Path::new("C:\\proj");
        assert!(absolutize_short_volume("./d:/y", base).ends_with("d:/y"));
        assert_eq!(absolutize_short_volume("data:/y", base), "data:/y");
    }

    #[test]
    fn project_names() {
        assert!(valid_project_name("my-app_1"));
        assert!(!valid_project_name("My App"));
        assert_eq!(name_from("My Project!"), "myproject");
        assert_eq!(name_from("!!!"), "elfo");
    }

    #[test]
    fn yaml_output() {
        let v = serde_json::json!({"a": {"b": ["x", {"c": 1}], "e": {}}, "t": "true"});
        let y = to_yaml(&v);
        assert!(
            y.contains("a:\n  b:\n    - x\n    - c: 1\n  e: {}\n"),
            "{y}"
        );
        assert!(y.contains("t: \"true\""), "{y}");
    }
}
