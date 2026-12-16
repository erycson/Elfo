//! The keys of BuildKit's build cache, as BuildKit v0.33 derives them: the digest of each
//! operation (`CacheMap` of `solver/llbsolver/ops`) and the content of the files it reads
//! (`cache/contenthash`). What cannot be derived exactly has no key: a miss, never a guess.

use crate::api::proto::{self, Value};
use crate::dockerfile::patterns::{Matched, Patterns};
use crate::files::{S_IFDIR, S_IFLNK, S_IFMT, S_IFREG};
use crate::image::Node;
use crate::sha256;
use std::collections::{BTreeMap, BTreeSet};

type Nodes = BTreeMap<String, Node>;

pub fn digest(data: &[u8]) -> String {
    format!("sha256:{}", sha256::hex(data))
}

/// The key of output `output` of an operation whose digest is `of`; -1 for a content key.
pub fn root_key(of: &str, output: i64) -> String {
    digest(format!("{of}@{output}").as_bytes())
}

/// A JSON value written as Go's `encoding/json` writes it: fields in the order given.
enum J {
    Obj(Vec<(&'static str, J)>),
    /// A Go map: its keys in order.
    Map(BTreeMap<String, J>),
    Arr(Vec<J>),
    Str(String),
    Num(i64),
    Bool(bool),
}

fn text(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '<' | '>' | '&' | '\u{2028}' | '\u{2029}' => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c if c < ' ' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

impl J {
    fn write(&self, out: &mut String) {
        match self {
            J::Obj(fields) => {
                out.push('{');
                for (i, (name, value)) in fields.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    text(name, out);
                    out.push(':');
                    value.write(out);
                }
                out.push('}');
            }
            J::Arr(items) => {
                out.push('[');
                for (i, value) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    value.write(out);
                }
                out.push(']');
            }
            J::Map(entries) => {
                out.push('{');
                for (i, (name, value)) in entries.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    text(name, out);
                    out.push(':');
                    value.write(out);
                }
                out.push('}');
            }
            J::Str(s) => text(s, out),
            J::Num(n) => out.push_str(&n.to_string()),
            J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        }
    }

    fn digest(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        digest(out.as_bytes())
    }

    fn fields(&mut self) -> Option<&mut Vec<(&'static str, J)>> {
        match self {
            J::Obj(fields) => Some(fields),
            _ => None,
        }
    }
}

/// The type of a field of a message of `solver/pb/ops.proto`.
enum T {
    Str,
    Strs,
    /// `int32`, `int64` and enums.
    Int,
    Uint,
    Bool,
    Bytes,
    Ints,
    Msg(Schema),
    Msgs(Schema),
    /// `map<string, string>`.
    StrMap,
    /// `map<string, Message>`.
    MsgMap(Schema),
    /// The `oneof` of `UserOpt`, which Go writes under the name of its interface field.
    User,
}

/// Number, JSON name and type, in the order of the Go struct.
type Schema = &'static [(u32, &'static str, T)];

const HOST: Schema = &[(1, "Host", T::Str), (2, "IP", T::Str)];
const ULIMIT: Schema = &[
    (1, "Name", T::Str),
    (2, "Soft", T::Int),
    (3, "Hard", T::Int),
];
const META: Schema = &[
    (1, "args", T::Strs),
    (2, "env", T::Strs),
    (3, "cwd", T::Str),
    (4, "user", T::Str),
    // `proxy_env` (5) is cleared before the digest.
    (6, "extraHosts", T::Msgs(HOST)),
    (7, "hostname", T::Str),
    (9, "ulimit", T::Msgs(ULIMIT)),
    (10, "cgroupParent", T::Str),
    (11, "removeMountStubsRecursive", T::Bool),
    (12, "validExitCodes", T::Ints),
];
const TMPFS: Schema = &[(1, "size", T::Int)];
const CACHE: Schema = &[(1, "ID", T::Str), (2, "sharing", T::Int)];
const SECRET: Schema = &[
    (1, "ID", T::Str),
    (2, "uid", T::Uint),
    (3, "gid", T::Uint),
    (4, "mode", T::Uint),
    (5, "optional", T::Bool),
];
const MOUNT: Schema = &[
    (1, "input", T::Int),
    (2, "selector", T::Str),
    (3, "dest", T::Str),
    (4, "output", T::Int),
    (5, "readonly", T::Bool),
    (6, "mountType", T::Int),
    (19, "TmpfsOpt", T::Msg(TMPFS)),
    (20, "cacheOpt", T::Msg(CACHE)),
    (21, "secretOpt", T::Msg(SECRET)),
    (22, "SSHOpt", T::Msg(SECRET)),
    (23, "resultID", T::Str),
    (24, "contentCache", T::Int),
];
const SECRET_ENV: Schema = &[
    (1, "ID", T::Str),
    (2, "name", T::Str),
    (3, "optional", T::Bool),
];
const CDI: Schema = &[(1, "name", T::Str), (2, "optional", T::Bool)];
const EXEC: Schema = &[
    (1, "meta", T::Msg(META)),
    (2, "mounts", T::Msgs(MOUNT)),
    (3, "network", T::Int),
    (4, "security", T::Int),
    (5, "secretenv", T::Msgs(SECRET_ENV)),
    (6, "cdiDevices", T::Msgs(CDI)),
];
const CHOWN: Schema = &[(1, "user", T::User), (2, "group", T::User)];
const NAMED: Schema = &[(1, "name", T::Str), (2, "input", T::Int)];
const COPY: Schema = &[
    (1, "src", T::Str),
    (2, "dest", T::Str),
    (3, "owner", T::Msg(CHOWN)),
    (4, "mode", T::Int),
    (5, "followSymlink", T::Bool),
    (6, "dirCopyContents", T::Bool),
    (7, "attemptUnpackDockerCompatibility", T::Bool),
    (8, "createDestPath", T::Bool),
    (9, "allowWildcard", T::Bool),
    (10, "allowEmptyWildcard", T::Bool),
    (11, "timestamp", T::Int),
    (12, "include_patterns", T::Strs),
    (13, "exclude_patterns", T::Strs),
    (14, "alwaysReplaceExistingDestPaths", T::Bool),
    (15, "modeStr", T::Str),
    (16, "required_paths", T::Strs),
];
const MKFILE: Schema = &[
    (1, "path", T::Str),
    (2, "mode", T::Int),
    (3, "data", T::Bytes),
    (4, "owner", T::Msg(CHOWN)),
    (5, "timestamp", T::Int),
];
const MKDIR: Schema = &[
    (1, "path", T::Str),
    (2, "mode", T::Int),
    (3, "makeParents", T::Bool),
    (4, "owner", T::Msg(CHOWN)),
    (5, "timestamp", T::Int),
];
const RM: Schema = &[
    (1, "path", T::Str),
    (2, "allowNotFound", T::Bool),
    (3, "allowWildcard", T::Bool),
];
const SYMLINK: Schema = &[
    (1, "oldpath", T::Str),
    (2, "newpath", T::Str),
    (3, "owner", T::Msg(CHOWN)),
    (4, "timestamp", T::Int),
];
const MERGE_INPUT: Schema = &[(1, "input", T::Int)];
const MERGE: Schema = &[(1, "inputs", T::Msgs(MERGE_INPUT))];
const DIFF_INPUT: Schema = &[(1, "input", T::Int)];
const DIFF: Schema = &[
    (1, "lower", T::Msg(DIFF_INPUT)),
    (2, "upper", T::Msg(DIFF_INPUT)),
];
const BUILD_INPUT: Schema = &[(1, "input", T::Int)];
const BUILD: Schema = &[
    (1, "builder", T::Int),
    (2, "inputs", T::MsgMap(BUILD_INPUT)),
    (4, "attrs", T::StrMap),
];

fn last(data: &[u8], field: u32) -> Option<Value<'_>> {
    proto::fields(data)
        .filter(|(f, _)| *f == field)
        .map(|(_, v)| v)
        .last()
}

fn ints(data: &[u8], field: u32) -> Vec<J> {
    let mut all = Vec::new();
    for (f, value) in proto::fields(data) {
        match value {
            Value::Int(n) if f == field => all.push(J::Num(n as i64)),
            Value::Bytes(packed) if f == field => {
                let (mut v, mut shift) = (0u64, 0);
                for &b in packed {
                    v |= u64::from(b & 0x7f) << shift;
                    shift = (shift + 7).min(63);
                    if b & 0x80 == 0 {
                        all.push(J::Num(v as i64));
                        (v, shift) = (0, 0);
                    }
                }
            }
            _ => {}
        }
    }
    all
}

fn user(data: &[u8]) -> J {
    let inner = match (last(data, 1), last(data, 2)) {
        (Some(Value::Bytes(named)), _) => J::Obj(vec![("byName", go(named, NAMED))]),
        (_, Some(Value::Int(id))) if id != 0 => J::Obj(vec![("byId", J::Num(id as i64))]),
        _ => J::Obj(Vec::new()),
    };
    J::Obj(vec![("User", inner)])
}

/// A message as the JSON of its Go struct, every field with `omitempty`.
fn go(data: &[u8], schema: Schema) -> J {
    let mut out = Vec::new();
    for (number, name, kind) in schema {
        let number = *number;
        let value = match kind {
            T::Strs => {
                let all: Vec<J> = proto::all(data, number)
                    .map(|s| J::Str(String::from_utf8_lossy(s).into_owned()))
                    .collect();
                (!all.is_empty()).then_some(J::Arr(all))
            }
            T::Msgs(inner) => {
                let all: Vec<J> = proto::all(data, number).map(|m| go(m, inner)).collect();
                (!all.is_empty()).then_some(J::Arr(all))
            }
            T::Ints => {
                let all = ints(data, number);
                (!all.is_empty()).then_some(J::Arr(all))
            }
            T::StrMap => {
                let all: BTreeMap<String, J> = proto::map(data, number)
                    .into_iter()
                    .map(|(k, v)| (k, J::Str(v)))
                    .collect();
                (!all.is_empty()).then_some(J::Map(all))
            }
            T::MsgMap(inner) => {
                let all: BTreeMap<String, J> = proto::all(data, number)
                    .map(|entry| {
                        let value = match last(entry, 2) {
                            Some(Value::Bytes(m)) => go(m, inner),
                            _ => J::Obj(Vec::new()),
                        };
                        (proto::string(entry, 1), value)
                    })
                    .collect();
                (!all.is_empty()).then_some(J::Map(all))
            }
            _ => match (kind, last(data, number)) {
                (T::Str, Some(Value::Bytes(s))) if !s.is_empty() => {
                    Some(J::Str(String::from_utf8_lossy(s).into_owned()))
                }
                (T::Bytes, Some(Value::Bytes(b))) if !b.is_empty() => {
                    Some(J::Str(crate::registry::base64(b)))
                }
                (T::Int, Some(Value::Int(n))) if n != 0 => Some(J::Num(n as i64)),
                (T::Uint, Some(Value::Int(n))) if n != 0 => Some(J::Num(i64::from(n as u32))),
                (T::Bool, Some(Value::Int(n))) if n != 0 => Some(J::Bool(true)),
                (T::Msg(inner), Some(Value::Bytes(m))) => Some(go(m, inner)),
                (T::User, Some(Value::Bytes(m))) => Some(user(m)),
                _ => None,
            },
        };
        if let Some(value) = value {
            out.push((*name, value));
        }
    }
    J::Obj(out)
}

/// `pb.Platform`, defaulted as `NormalizeRuntimePlatforms` does for an operation without one.
fn platform(data: Option<&[u8]>) -> Vec<(&'static str, J)> {
    let get = |n| data.map_or_else(String::new, |d| proto::string(d, n));
    let or = |v: String, d: &str| if v.is_empty() { d.to_string() } else { v };
    let mut out = vec![
        ("OS", J::Str(or(get(2), "linux"))),
        ("Arch", J::Str(or(get(1), "amd64"))),
    ];
    for (number, name) in [(3, "Variant"), (4, "OSVersion")] {
        if !get(number).is_empty() {
            out.push((name, J::Str(get(number))));
        }
    }
    out
}

/// `docker-image://name@digest`: the digest of the source operation, of the platform and of the
/// manifest the name is pinned to.
pub fn image(manifest: &str, of: Option<&[u8]>, layer_limit: Option<i64>) -> String {
    let mut fields = vec![("Digest", J::Str(manifest.to_string()))];
    fields.extend(platform(of));
    if let Some(limit) = layer_limit {
        fields.push(("Limit", J::Num(limit)));
    }
    source(&J::Obj(fields).digest())
}

/// The digest of a source operation whose source gives `key`.
pub fn source(key: &str) -> String {
    digest(format!("buildkit.source.v0:{key}").as_bytes())
}

/// The key of an HTTP source: the name and attributes of the file, its checksum and the
/// `Last-Modified` of the server (none when the checksum was given).
pub fn http(
    name: &str,
    perm: u32,
    uid: u32,
    gid: u32,
    checksum: &str,
    modified: Option<&str>,
) -> String {
    let mut fields = vec![
        ("Filename", J::Str(name.to_string())),
        ("Perm", J::Num(perm.into())),
        ("UID", J::Num(uid.into())),
        ("GID", J::Num(gid.into())),
        ("Checksum", J::Str(checksum.to_string())),
    ];
    if let Some(modified) = modified {
        fields.push(("LastModTime", J::Str(modified.to_string())));
    }
    J::Obj(fields).digest()
}

/// What `contenthash` is asked about one path of an input.
#[derive(Clone, Debug, PartialEq)]
pub struct Selector {
    pub path: String,
    pub follow: bool,
    pub wildcard: bool,
    /// `--parents` and `--exclude`: which of the files below the path are read.
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

impl Selector {
    /// Picks entries, by wildcard or patterns, instead of reading the whole path.
    fn reads_some(&self) -> bool {
        self.wildcard || !self.include.is_empty() || !self.exclude.is_empty()
    }
}

/// One input of an operation as its key sees it.
#[derive(Default)]
pub struct Dep {
    pub selector: String,
    /// The files whose content is a second key of the input.
    pub content: Option<Vec<Selector>>,
}

pub struct CacheMap {
    pub digest: String,
    pub deps: Vec<Dep>,
}

/// Go's `path.Join("/", p)`.
fn clean(path: &str) -> String {
    crate::dockerfile::normalize(&format!("/{path}"))
}

/// `dedupePaths`: the paths without those below another one, sorted.
fn dedupe(paths: &[String]) -> Vec<String> {
    let all: BTreeSet<&String> = paths.iter().collect();
    all.iter()
        .filter(|p| {
            !all.iter().any(|over| {
                let folder = format!("{}/", over.trim_end_matches('/'));
                over != *p && p.starts_with(&folder)
            })
        })
        .map(|p| (*p).clone())
        .collect()
}

/// `ExecOp.CacheMap`, of an operation with `inputs` inputs.
pub fn exec(exec: &[u8], of: Option<&[u8]>, inputs: usize) -> Option<CacheMap> {
    let mut deps: Vec<Dep> = (0..inputs).map(|_| Dep::default()).collect();
    let mut selectors: Vec<Vec<String>> = vec![Vec::new(); inputs];
    let mut content = vec![false; inputs];
    for m in proto::all(exec, 2) {
        let number = |f| proto::uint(m, f) as i64;
        let kind = number(6);
        let input = number(1);
        // SECRET, SSH and TMPFS mounts have no part in it.
        if matches!(kind, 1 | 2 | 4) || input == -1 {
            continue;
        }
        let input = usize::try_from(input).ok().filter(|&i| i < inputs)?;
        let selector = clean(&proto::string(m, 2));
        let dest = proto::string(m, 3);
        let mut by_content = number(4) == -1 || number(5) != 0 || selector == "/";
        match number(24) {
            1 => by_content = false,
            2 if !by_content => return None,
            2 => {}
            _ if dest == "/" => by_content = false,
            _ => {}
        }
        selectors[input].push(selector);
        content[input] = by_content;
    }
    for (i, dep) in deps.iter_mut().enumerate() {
        if !selectors[i].is_empty() {
            dep.selector = digest(selectors[i].join("\0").as_bytes());
        }
        if content[i] {
            let paths = dedupe(&selectors[i]);
            // A selector of the root is the whole tree: the empty one, without links.
            let whole = paths.iter().any(|p| p == "/" || p.is_empty());
            let found = if whole {
                vec![Selector {
                    path: "/".into(),
                    follow: false,
                    wildcard: false,
                    include: Vec::new(),
                    exclude: Vec::new(),
                }]
            } else {
                paths
                    .into_iter()
                    .map(|path| Selector {
                        path,
                        follow: true,
                        wildcard: false,
                        include: Vec::new(),
                        exclude: Vec::new(),
                    })
                    .collect()
            };
            dep.content = Some(found);
        }
    }

    let mut op = go(exec, EXEC);
    let fields = op.fields()?;
    let mut trivial = false;
    for (name, value) in fields.iter_mut() {
        match (*name, value) {
            ("meta", meta) => {
                let meta = meta.fields()?;
                for (n, hosts) in meta.iter_mut() {
                    if let ("extraHosts", J::Arr(hosts)) = (*n, hosts) {
                        for host in hosts {
                            host.fields()?.retain(|(n, _)| *n != "IP");
                        }
                    }
                }
            }
            ("mounts", J::Arr(mounts)) => {
                for mount in mounts.iter_mut() {
                    let mount = mount.fields()?;
                    mount.retain(|(n, _)| *n != "selector");
                    let dest = mount.iter().find_map(|(n, v)| match (*n, v) {
                        ("dest", J::Str(s)) => Some(s.clone()),
                        _ => None,
                    });
                    for (n, cache) in mount.iter_mut() {
                        if *n == "cacheOpt" {
                            clear_cache(cache.fields()?, dest.as_deref().unwrap_or_default());
                        }
                    }
                }
                // A single plain root mount is left out.
                if let [only] = &mut mounts[..] {
                    let only = only.fields()?;
                    trivial = only.iter().all(|(n, v)| match (*n, v) {
                        ("dest", J::Str(s)) => s == "/",
                        ("input" | "output" | "contentCache", _) => true,
                        _ => false,
                    });
                }
            }
            _ => {}
        }
    }
    if trivial {
        fields.retain(|(n, _)| *n != "mounts");
    }
    let mut all = vec![("Type", J::Str("buildkit.exec.v0".into())), ("Exec", op)];
    all.extend(platform(of));
    Some(CacheMap {
        digest: J::Obj(all).digest(),
        deps,
    })
}

/// `checkShouldClearCacheOpts`: an id or sharing other than the Dockerfile's own is not part of
/// the key.
fn clear_cache(options: &mut Vec<(&'static str, J)>, dest: &str) {
    let id = options
        .iter()
        .find_map(|(n, v)| match (*n, v) {
            ("ID", J::Str(s)) => Some(s.clone()),
            _ => None,
        })
        .unwrap_or_default();
    let shared = options.iter().all(|(n, _)| *n != "sharing");
    let plain = id == dest || id.split_once('/').is_some_and(|(_, rest)| rest == dest);
    if !(plain && shared) {
        options.clear();
    }
}

/// `FileOp.CacheMap`.
pub fn file(file: &[u8], inputs: usize) -> Option<CacheMap> {
    let mut selectors: BTreeMap<usize, Vec<Selector>> = BTreeMap::new();
    let mut primary: BTreeSet<i64> = BTreeSet::new();
    let mut actions = Vec::new();
    let mut indexes: Vec<[i64; 3]> = Vec::new();
    for action in proto::all(file, 2) {
        let number = |f| proto::uint(action, f) as i64;
        let (input, secondary, output) = (number(1), number(2), number(3));
        let (kind, data) = proto::fields(action).find_map(|(f, v)| match v {
            Value::Bytes(data) if (4..=8).contains(&f) => Some((f, data)),
            _ => None,
        })?;
        if input != -1 {
            primary.insert(input);
        }
        let schema = [COPY, MKFILE, MKDIR, RM, SYMLINK][(kind - 4) as usize];
        let mut json = go(data, schema);
        // `processOwner`: a named user or group reads a file of its input.
        let owner = match kind {
            4 | 8 => Some(3),
            5 | 6 => Some(4),
            _ => None,
        };
        if let Some(owner) = owner.and_then(|f| proto::all(data, f).last()) {
            for (field, path) in [(1, "/etc/passwd"), (2, "/etc/group")] {
                let named = proto::all(owner, field)
                    .last()
                    .and_then(|user| proto::all(user, 1).last());
                if let Some(named) = named {
                    let at = usize::try_from(proto::uint(named, 2) as i64).ok()?;
                    selectors.entry(at).or_default().push(Selector {
                        path: path.into(),
                        follow: true,
                        wildcard: false,
                        include: Vec::new(),
                        exclude: Vec::new(),
                    });
                }
            }
        }
        if kind == 4
            && secondary != -1
            && let Ok(at) = usize::try_from(secondary)
            && at < inputs
        {
            let source = proto::string(data, 1);
            let patterns = |field| {
                proto::all(data, field)
                    .map(|b| String::from_utf8_lossy(b).into_owned())
                    .collect()
            };
            selectors.entry(at).or_default().push(Selector {
                follow: proto::uint(data, 5) != 0,
                wildcard: proto::uint(data, 9) != 0 && source.contains(['*', '?', '[']),
                include: patterns(12),
                exclude: patterns(13),
                path: source.clone(),
            });
            // The action is digested with the last name of its source alone.
            let base = clean(&source);
            let base = match base.rsplit('/').next() {
                Some("") | None => "/",
                Some(name) => name,
            };
            let fields = json.fields()?;
            fields.retain(|(n, _)| *n != "src");
            fields.insert(0, ("src", J::Str(base.to_string())));
        }
        let mut written = String::new();
        json.write(&mut written);
        actions.push(J::Str(crate::registry::base64(written.as_bytes())));
        indexes.push([input, secondary, output]);
    }
    let count = indexes.len();
    let plain = indexes
        .iter()
        .enumerate()
        .all(|(i, [input, second, output])| {
            let expected = if i == 0 { 0 } else { inputs + i - 1 };
            *input == expected as i64
                && (*second == -1 || *second == 1)
                && *output == if i + 1 == count { 0 } else { -1 }
        });
    let mut all = vec![
        ("Type", J::Str("buildkit.file.v0".into())),
        ("Actions", J::Arr(actions)),
    ];
    if !plain {
        let rows = indexes
            .iter()
            .map(|row| J::Arr(row.iter().map(|&n| J::Num(n)).collect()))
            .collect();
        all.push(("indexes", J::Arr(rows)));
    }
    let mut deps: Vec<Dep> = (0..inputs).map(|_| Dep::default()).collect();
    for (at, mut found) in selectors {
        let dep = deps.get_mut(at)?;
        if primary.contains(&(at as i64)) {
            continue;
        }
        let mut paths: Vec<&str> = found.iter().map(|s| s.path.as_str()).collect();
        paths.sort_unstable_by(|a, b| b.cmp(a));
        dep.selector = digest(paths.join("\0").as_bytes());
        // `dedupeSelectors`: plain paths below another one say nothing more.
        let of = |follow: bool| {
            let plain: Vec<String> = found
                .iter()
                .filter(|s| !s.reads_some() && s.follow == follow)
                .map(|s| s.path.clone())
                .collect();
            dedupe(&plain).into_iter().map(move |path| Selector {
                path,
                follow,
                wildcard: false,
                include: Vec::new(),
                exclude: Vec::new(),
            })
        };
        let mut kept: Vec<Selector> = of(false).chain(of(true)).collect();
        found.retain(Selector::reads_some);
        kept.append(&mut found);
        kept.sort_by(|a, b| a.path.cmp(&b.path));
        dep.content = Some(kept);
    }
    Some(CacheMap {
        digest: J::Obj(all).digest(),
        deps,
    })
}

/// `MergeOp.CacheMap`.
pub fn merge(merge: &[u8], inputs: usize) -> CacheMap {
    plain("buildkit.merge.v0", "Merge", go(merge, MERGE), inputs)
}

/// `DiffOp`: the operation alone, linked to its inputs.
pub fn diff(diff: &[u8], inputs: usize) -> CacheMap {
    plain("buildkit.diff.v0", "Diff", go(diff, DIFF), inputs)
}

/// `BuildOp`, under the field name BuildKit gives it.
pub fn build(build: &[u8], inputs: usize) -> CacheMap {
    plain("buildkit.build.v0", "Exec", go(build, BUILD), inputs)
}

fn plain(kind: &str, name: &'static str, op: J, inputs: usize) -> CacheMap {
    let all = vec![("Type", J::Str(kind.into())), (name, op)];
    CacheMap {
        digest: J::Obj(all).digest(),
        deps: (0..inputs).map(|_| Dep::default()).collect(),
    }
}

// ---- contenthash ----

/// The digest of one entry: the headers of a v1 tarsum, then the contents.
fn entry(node: Option<&Node>) -> Option<String> {
    let (mode, uid, gid) = node.map_or((S_IFDIR | 0o755, 0, 0), |n| (n.mode, n.uid, n.gid));
    let (kind, size, link, data): (char, usize, String, &[u8]) = match (mode & S_IFMT, node) {
        (S_IFDIR, _) => ('5', 0, String::new(), &[]),
        (S_IFLNK, Some(n)) => ('2', 0, String::from_utf8_lossy(&n.data).into_owned(), &[]),
        (S_IFREG, Some(n)) => ('0', n.data.len(), String::new(), &n.data),
        _ => return None,
    };
    let mut all = format!(
        "namemode{}uid{uid}gid{gid}size{size}typeflag{kind}linkname{link}unamegnamedevmajor0devminor0",
        mode & 0o7777
    )
    .into_bytes();
    all.extend_from_slice(data);
    Some(digest(&all))
}

/// The names directly under `folder`, in the order of their bytes.
fn children<'a>(nodes: &'a Nodes, folder: &str) -> BTreeMap<&'a str, &'a Node> {
    let prefix = format!("{}/", folder.trim_end_matches('/'));
    nodes
        .range(prefix.clone()..)
        .take_while(|(p, _)| p.starts_with(&prefix))
        .filter_map(|(p, n)| {
            let name = &p[prefix.len()..];
            (!name.is_empty() && !name.contains('/')).then_some((name, n))
        })
        .collect()
}

/// The record of the folder at `path`: its own header, then the name and digest of each entry.
/// The root of a context has a header of nothing.
fn folder(nodes: &Nodes, path: &str) -> Option<String> {
    let header = match nodes.get(path) {
        Some(n) => entry(Some(n))?,
        None if path == "/" => digest(b""),
        None => return None,
    };
    let mut all = format!("\0{header}");
    for (name, node) in children(nodes, path) {
        let of = if node.mode & S_IFMT == S_IFDIR {
            folder(nodes, &format!("{}/{name}", path.trim_end_matches('/')))?
        } else {
            entry(Some(node))?
        };
        all.push('\0');
        all.push_str(name);
        all.push_str(&of);
    }
    Some(digest(all.as_bytes()))
}

/// `path` with the links of its folders followed, and its own when `follow`.
fn resolve(nodes: &Nodes, path: &str, follow: bool) -> String {
    let mut rest: Vec<String> = clean(path)
        .split('/')
        .filter(|p| !p.is_empty())
        .rev()
        .map(str::to_string)
        .collect();
    let mut at = String::new();
    let mut links = 0;
    while let Some(name) = rest.pop() {
        if name == ".." {
            at.truncate(at.rfind('/').unwrap_or(0));
            continue;
        }
        let next = format!("{at}/{name}");
        match nodes.get(&next) {
            Some(n) if n.mode & S_IFMT == S_IFLNK && links < 40 && (follow || !rest.is_empty()) => {
                links += 1;
                let target = String::from_utf8_lossy(&n.data).into_owned();
                if target.starts_with('/') {
                    at.clear();
                }
                let parts = target.split('/').filter(|p| !p.is_empty() && *p != ".");
                rest.extend(parts.rev().map(str::to_string));
            }
            _ => at = next,
        }
    }
    if at.is_empty() { "/".into() } else { at }
}

fn path_digest(nodes: &Nodes, path: &str, follow: bool) -> Option<String> {
    let at = resolve(nodes, path, follow);
    match nodes.get(&at) {
        Some(n) if n.mode & S_IFMT != S_IFDIR => entry(Some(n)),
        _ => folder(nodes, &at),
    }
}

/// Go's `path.Match` for the patterns of `*` and `?`.
fn matches(pattern: &str, path: &str) -> bool {
    pattern.split('/').count() == path.split('/').count()
        && pattern
            .split('/')
            .zip(path.split('/'))
            .all(|(p, s)| crate::dockerfile::glob_match_text(p, s))
}

/// A folder whose entries are being walked.
struct Above {
    path: String,
    included: Option<Matched>,
    excluded: Option<Matched>,
    /// Its header, until an entry below it (or itself) is taken.
    header: Option<String>,
}

/// `Checksum` of a source with a wildcard or patterns: the headers and files of what is
/// selected, by name (`includedPaths` of `cache/contenthash`).
fn selected(nodes: &Nodes, s: &Selector) -> Option<String> {
    let pattern = clean(&s.path);
    if s.wildcard && (pattern.contains(['[', '\\']) || pattern.contains("**")) {
        return None;
    }
    let include = Patterns::new(&s.include);
    let exclude = Patterns::new(&s.exclude);
    let prefix = if s.wildcard {
        let fixed: Vec<&str> = pattern
            .split('/')
            .take_while(|p| !p.contains(['*', '?']))
            .collect();
        fixed.join("/")
    } else if pattern == "/" {
        String::new()
    } else {
        pattern.clone()
    };
    // Where the walk really starts, with the links on the way followed.
    let from = if prefix.is_empty() {
        String::new()
    } else {
        resolve(nodes, &prefix, false)
    };
    // A link in the fixed part of a wildcard would change the names matched.
    if s.wildcard && !prefix.is_empty() && from != clean(&prefix) {
        return None;
    }
    // In the order of the keys of BuildKit, where "/" sorts before every other byte.
    let below = format!("{from}/");
    let mut all: Vec<(String, &Node)> = nodes
        .iter()
        .filter(|(p, _)| {
            *p != "/" && (p.starts_with(&below) || !s.wildcard && !from.is_empty() && **p == from)
        })
        // BuildKit starts after the record of the path: of a file, nothing is left.
        .filter(|(p, n)| **p != from || n.mode & S_IFMT == S_IFDIR)
        .map(|(p, n)| {
            (
                format!("{prefix}{}", &p[from.len()..]).replace('/', "\0"),
                n,
            )
        })
        .collect();
    all.sort_by(|a, b| a.0.cmp(&b.0));
    // The root itself is never listed.
    let entries = all.iter().map(|(key, n)| (key.replace('\0', "/"), *n));
    let mut folders: Vec<Above> = Vec::new();
    let mut taken: Vec<(String, String)> = Vec::new();
    let mut under: Option<String> = None;
    for (path, node) in entries {
        while folders
            .last()
            .is_some_and(|f| !path.starts_with(&format!("{}/", f.path)))
        {
            folders.pop();
        }
        let is_folder = node.mode & S_IFMT == S_IFDIR;
        let candidate = if s.wildcard {
            let inside = under.as_ref().is_some_and(|u| path.starts_with(u.as_str()));
            if !inside {
                if !matches(&pattern, &path) {
                    continue;
                }
                under = Some(format!("{path}/"));
            }
            let top = under.as_deref().unwrap_or_default();
            path.get(top.len()..).unwrap_or_default().to_string()
        } else {
            path.get(prefix.len() + 1..).unwrap_or_default().to_string()
        };
        let parent = folders.last();
        let mut included = None;
        let mut excluded = None;
        let mut wanted = true;
        if !include.is_empty() {
            let (hit, each) = include.matches(&candidate, parent.and_then(|f| f.included.as_ref()));
            included = Some(each);
            wanted = hit;
        }
        if wanted && !exclude.is_empty() {
            let (hit, each) = exclude.matches(&candidate, parent.and_then(|f| f.excluded.as_ref()));
            excluded = Some(each);
            wanted = !hit;
        }
        if !wanted && !is_folder {
            continue;
        }
        let link = node.mode & S_IFMT == S_IFLNK;
        let of = if link && s.follow && parent.is_none() {
            path_digest(nodes, &path, true)?
        } else {
            entry(Some(node))?
        };
        if wanted {
            for f in &mut folders {
                if let Some(header) = f.header.take() {
                    taken.push((f.path.clone(), header));
                }
            }
            taken.push((path.clone(), of.clone()));
        }
        if is_folder {
            folders.push(Above {
                path,
                included,
                excluded,
                header: (!wanted).then_some(of),
            });
        }
    }
    if taken.is_empty() {
        return Some(digest(b""));
    }
    let last = |p: &str| p.rsplit('/').next().unwrap_or_default().to_string();
    if let [(path, of)] = &taken[..]
        && last(path) == last(&pattern)
    {
        return Some(of.clone());
    }
    let mut all = String::new();
    for (path, of) in taken {
        let rest = path.strip_prefix(&prefix).unwrap_or(&path);
        if rest.is_empty() {
            all.push('\0');
        } else {
            all.push_str(&rest.replace('/', "\0"));
        }
        all.push_str(&of);
    }
    Some(digest(all.as_bytes()))
}

/// `NewContentHashFunc`: the content key of the selected paths of an input. `context` says the
/// input is a folder of the client, whose root has no header of its own; the root of any
/// other input has that of a folder of mode 0755 unless its files say otherwise.
pub fn content(nodes: &Nodes, selectors: &[Selector], context: bool) -> Option<String> {
    let mut all = Vec::new();
    for s in selectors {
        all.push(if s.reads_some() {
            selected(nodes, s)?
        } else if !context && clean(&s.path) == "/" && !nodes.contains_key("/") {
            let mut rooted = nodes.clone();
            let root = Node {
                path: "/".to_string(),
                mode: S_IFDIR | 0o755,
                uid: 0,
                gid: 0,
                data: Vec::new().into(),
            };
            rooted.insert("/".to_string(), root);
            folder(&rooted, "/")?
        } else {
            path_digest(nodes, &s.path, s.follow)?
        });
    }
    Some(digest(all.join("\0").as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// The keys BuildKit v0.33.1 exported for a `COPY a.txt .` and a `COPY sub ./sub`.
    #[test]
    fn content_keys_are_those_of_buildkit() {
        let nodes: Nodes = [
            node("/a.txt", S_IFREG | 0o755, "hello\n"),
            node("/sub", S_IFDIR | 0o755, ""),
            node("/sub/b.txt", S_IFREG | 0o755, "two\n"),
        ]
        .into();
        let key = |path: &str| {
            let s = Selector {
                path: path.into(),
                follow: true,
                wildcard: false,
                include: Vec::new(),
                exclude: Vec::new(),
            };
            root_key(&content(&nodes, &[s], true).expect("content"), -1)
        };
        assert_eq!(
            key("/a.txt"),
            "sha256:b5fe4e67b8fb0657ca48c06f3587eda4d055f6afbcb89cb2540afbf4e0f5e538"
        );
        assert_eq!(
            key("/sub"),
            "sha256:e5e3f795acf3386d8d5734bd8b5ff2065ab11212e421b8b4c0b0e507f05e8306"
        );
    }

    #[test]
    fn the_key_of_an_image_is_that_of_buildkit() {
        let pinned = "sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc";
        assert_eq!(
            root_key(&image(pinned, None, None), 0),
            "sha256:02426d0d4617099eea25b6347799981deedc8ca0090d9e8444ea827cb25d3df9"
        );
    }

    #[test]
    fn json_is_written_as_go_writes_it() {
        let mut out = String::new();
        J::Str("a > b & \"c\"\n".into()).write(&mut out);
        assert_eq!(out, r#""a \u003e b \u0026 \"c\"\n""#);
    }
}
