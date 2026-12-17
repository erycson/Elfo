//! LLB, the graph of operations of BuildKit (`pb.Definition`): sources, commands, file
//! actions, merges and diffs, each solved to a tree of files and the layers that make it.

use super::patterns::Patterns;
use super::{
    Ignore, Nodes, Request, Stage, dirs_until, host_copy, layout_image, load_image, mounts,
    normalize, parent, put,
};
use crate::api::proto::{self, Value};
use crate::build_cache::buildkit;
use crate::files::{S_IFDIR, S_IFLNK, S_IFMT, S_IFREG};
use crate::image::{self, Config, Node};
use crate::json;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

/// One output of an operation.
#[derive(Clone, Default)]
pub struct Out {
    pub nodes: Arc<Nodes>,
    pub layers: Vec<Arc<Vec<u8>>>,
    /// Stands for its content in the build cache.
    pub key: String,
    /// When the last of the steps it comes from was made; `None` for what no step made.
    pub time: Option<u64>,
    /// Its BuildKit cache key.
    pub cache: Option<usize>,
}

impl Out {
    /// The node at `path`, following symbolic links.
    pub fn lookup(&self, path: &str) -> Result<Node, String> {
        lookup(&self.nodes, path).ok_or_else(|| format!("{path}: no such file or directory"))
    }

    /// The output that has `after` in place of this one: one more layer with what changed.
    fn changed(&self, after: Nodes, key: String) -> Out {
        let diff = crate::build_cache::diff(&self.nodes, &after);
        let mut layers = self.layers.clone();
        if !diff.is_empty() {
            layers.push(Arc::new(image::layer_of(&diff)));
        }
        Out {
            nodes: Arc::new(after),
            layers,
            key,
            time: self.time,
            cache: None,
        }
    }
}

fn root_node() -> Node {
    Node {
        path: "/".to_string(),
        mode: S_IFDIR | 0o755,
        uid: 0,
        gid: 0,
        data: Default::default(),
    }
}

/// The path a name stands for, with the links of its folders (and its own) followed.
fn resolve(nodes: &Nodes, path: &str) -> String {
    let mut rest: Vec<String> = normalize(path)
        .split('/')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .rev()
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
            Some(n) if n.mode & S_IFMT == S_IFLNK && links < 40 => {
                links += 1;
                let target = String::from_utf8_lossy(&n.data).into_owned();
                if target.starts_with('/') {
                    at.clear();
                }
                rest.extend(
                    target
                        .split('/')
                        .filter(|p| !p.is_empty() && *p != ".")
                        .map(str::to_string)
                        .rev(),
                );
            }
            _ => at = next,
        }
    }
    if at.is_empty() { "/".to_string() } else { at }
}

fn lookup(nodes: &Nodes, path: &str) -> Option<Node> {
    let at = resolve(nodes, path);
    nodes
        .get(&at)
        .cloned()
        .or_else(|| (at == "/").then(root_node))
}

/// The entries below the folder `path`, by their names relative to it.
fn below<'a>(nodes: &'a Nodes, path: &str) -> impl Iterator<Item = (&'a str, &'a Node)> {
    let prefix = format!("{}/", path.trim_end_matches('/'));
    let skip = prefix.len();
    nodes
        .range(prefix.clone()..)
        .take_while(move |(p, _)| p.starts_with(&prefix))
        .filter(move |(p, _)| p.len() > skip)
        .map(move |(p, n)| (&p[skip..], n))
}

fn join(folder: &str, name: &str) -> String {
    format!("{}/{name}", folder.trim_end_matches('/'))
}

/// Puts what `from` has at `source` (a file, or the content of a folder) on `dest`.
fn graft(nodes: &mut Nodes, from: &Nodes, source: &str, dest: &str) -> Result<(), String> {
    let node = lookup(from, source).ok_or_else(|| format!("{source}: does not exist"))?;
    let at = resolve(from, source);
    if node.mode & S_IFMT != S_IFDIR {
        put(nodes, dest, node.mode, node.uid, node.gid, node.data);
        return Ok(());
    }
    dirs_until(nodes, dest);
    for (name, n) in below(from, &at) {
        put(
            nodes,
            &join(dest, name),
            n.mode,
            n.uid,
            n.gid,
            n.data.clone(),
        );
    }
    Ok(())
}

/// The tree below `path`, as a tree of its own.
fn subtree(nodes: &Nodes, path: &str) -> Nodes {
    let mut out = Nodes::new();
    let _ = graft(&mut out, nodes, path, "/");
    out.remove("/");
    out
}

fn messages(data: &[u8], field: u32) -> Vec<&[u8]> {
    proto::all(data, field).collect()
}

fn message(data: &[u8], field: u32) -> Option<&[u8]> {
    proto::all(data, field).last()
}

/// An `int64`, where -1 says "none".
fn signed(data: &[u8], field: u32) -> i64 {
    proto::uint(data, field) as i64
}

/// A `repeated int32`, packed or not.
fn integers(data: &[u8], field: u32) -> Vec<i32> {
    let mut all = Vec::new();
    for (f, value) in proto::fields(data) {
        match value {
            proto::Value::Int(n) if f == field => all.push(n as i32),
            proto::Value::Bytes(packed) if f == field => {
                let mut v = 0u64;
                let mut shift = 0;
                for &b in packed {
                    v |= u64::from(b & 0x7f) << shift;
                    shift = (shift + 7).min(63);
                    if b & 0x80 == 0 {
                        all.push(v as i32);
                        (v, shift) = (0, 0);
                    }
                }
            }
            _ => {}
        }
    }
    all
}

fn strings(data: &[u8], field: u32) -> Vec<String> {
    proto::all(data, field)
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

/// The repository a `git://` source stands for, with its reference and options.
fn git_source(rest: &str, attrs: &BTreeMap<&str, &str>) -> crate::builder::GitSource {
    let url = attrs
        .get("git.fullurl")
        .map_or_else(|| format!("https://{rest}"), ToString::to_string);
    let url = match rest.split_once('#') {
        Some((_, f)) if !url.contains('#') => format!("{url}#{f}"),
        _ => url,
    };
    crate::builder::GitSource::parse(&url)
        .keep(attrs.get("git.keepgitdir") == Some(&"true"))
        .check(attrs.get("git.checksum").copied())
}

/// The name of the file of an HTTP source, as BuildKit chooses it: the one asked for, the
/// one the server gives, the last of the path of the URL.
fn file_name(url: &str, asked: Option<&str>, served: Option<&str>) -> String {
    let path = url.split_once("://").map_or(url, |x| x.1);
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let name = asked
        .filter(|n| !n.is_empty())
        .or(served.filter(|n| !n.is_empty() && !n.ends_with('/')))
        .or(path.split_once('/').map(|x| x.1.trim_end_matches('/')))
        .unwrap_or("");
    match name.trim().rsplit('/').next() {
        Some("" | "." | "..") | None => "download".to_string(),
        Some(name) => name.to_string(),
    }
}

pub struct Solver<'a, 'b> {
    p: &'a Request<'b>,
    /// The folder of `local://dockerfile`.
    dockerfile: PathBuf,
    ops: HashMap<String, Vec<u8>>,
    /// Operations whose cache is not to be used.
    uncached: HashMap<String, bool>,
    /// The names a frontend gave the operations (`llb.customname`): what the progress shows.
    names: HashMap<String, String>,
    solved: HashMap<String, Vec<Out>>,
    /// Where in its source each operation comes from: file, text and lines.
    lines: HashMap<String, (String, String, usize, usize)>,
    /// The failure was already placed: the innermost operation is the one that says where.
    placed: bool,
    /// The BuildKit cache key of each output.
    keys: HashMap<(String, i64), Option<usize>>,
    /// The operations the cache did not have.
    missed: HashSet<String>,
    /// The files of web servers already asked for: a key takes what the source takes.
    downloads: HashMap<String, Rc<crate::registry::Download>>,
}

/// What the BuildKit cache needs of an operation.
struct Plan {
    map: buildkit::CacheMap,
    outputs: Vec<i64>,
    inputs: Vec<(String, i64)>,
}

impl<'a, 'b> Solver<'a, 'b> {
    pub fn new(p: &'a Request<'b>, dockerfile: &Path) -> Solver<'a, 'b> {
        Solver {
            p,
            dockerfile: dockerfile.to_path_buf(),
            ops: HashMap::new(),
            uncached: HashMap::new(),
            names: HashMap::new(),
            solved: HashMap::new(),
            lines: HashMap::new(),
            placed: false,
            keys: HashMap::new(),
            missed: HashSet::new(),
            downloads: HashMap::new(),
        }
    }

    /// The result of a definition: the input of its last operation.
    pub fn definition(&mut self, definition: &[u8]) -> Result<Out, String> {
        let mut last = None;
        for op in proto::all(definition, 1) {
            let digest = format!("sha256:{}", crate::sha256::hex(op));
            self.ops.insert(digest.clone(), op.to_vec());
            last = Some(digest);
        }
        for entry in proto::all(definition, 2) {
            let meta = proto::bytes(entry, 2);
            if proto::uint(meta, 1) != 0 {
                self.uncached.insert(proto::string(entry, 1), true);
            }
            if let Some((_, name)) = proto::map(meta, 2)
                .into_iter()
                .find(|(k, _)| k == "llb.customname")
            {
                self.names.insert(proto::string(entry, 1), name);
            }
        }
        if let Some(source) = message(definition, 3) {
            self.map_lines(source);
        }
        let Some(last) = last else {
            return Ok(Out::default());
        };
        let end = self.ops[&last].clone();
        match message(&end, 1) {
            Some(input) => self.output(&proto::string(input, 1), signed(input, 2)),
            None => Ok(Out::default()),
        }
    }

    /// `pb.Source`: the files the definition was made from and the lines of each operation.
    fn map_lines(&mut self, source: &[u8]) {
        let infos: Vec<(String, String)> = proto::all(source, 2)
            .map(|i| {
                let text = String::from_utf8_lossy(proto::bytes(i, 2)).into_owned();
                (proto::string(i, 1), text)
            })
            .collect();
        for entry in proto::all(source, 1) {
            let found = proto::all(proto::bytes(entry, 2), 1).find_map(|location| {
                let (file, text) = infos.get(proto::uint(location, 1) as usize)?;
                let ranges: Vec<&[u8]> = proto::all(location, 2).collect();
                let line =
                    |range: &[u8], end: u32| proto::uint(proto::bytes(range, end), 1) as usize;
                let start = ranges.iter().map(|r| line(r, 1)).min()?;
                let end = ranges.iter().map(|r| line(r, 2)).max()?;
                Some((file.clone(), text.clone(), start, end.max(start)))
            });
            if let Some(found) = found {
                self.lines.insert(proto::string(entry, 1), found);
            }
        }
    }

    fn place(&mut self, digest: &str) {
        if !self.placed
            && let Some((file, text, start, end)) = self.lines.get(digest)
        {
            self.placed = true;
            crate::progress::failed_at(Some(file), text, *start, *end);
        }
    }

    fn output(&mut self, digest: &str, index: i64) -> Result<Out, String> {
        if !self.solved.contains_key(digest) {
            let op = self
                .ops
                .get(digest)
                .cloned()
                .ok_or_else(|| format!("unknown operation {digest}"))?;
            let outputs = match self.restore(digest) {
                Some(found) => found,
                None => self.make(digest, &op)?,
            };
            self.solved.insert(digest.to_string(), outputs);
        }
        usize::try_from(index)
            .ok()
            .and_then(|i| self.solved[digest].get(i).cloned())
            .ok_or_else(|| format!("{digest} has no output {index}"))
    }

    // ---- the cache of BuildKit ----

    /// The inputs, outputs and `CacheMap` of an operation whose key can be derived.
    fn plan(&self, digest: &str) -> Option<Plan> {
        let op = self.ops.get(digest)?;
        let inputs: Vec<(String, i64)> = proto::all(op, 1)
            .map(|i| (proto::string(i, 1), signed(i, 2)))
            .collect();
        let count = inputs.len();
        let (map, outputs) = if let Some(exec) = message(op, 2) {
            let mut outputs = Vec::new();
            for m in proto::all(exec, 2) {
                let readonly = proto::uint(m, 5) != 0;
                let root = proto::string(m, 3) == "/";
                if proto::uint(m, 6) != 0 || (readonly && !root) || signed(m, 4) < 0 {
                    continue;
                }
                // The output of a part of a mount is not the one BuildKit keeps.
                if !matches!(proto::string(m, 2).as_str(), "" | "/") {
                    return None;
                }
                outputs.push(signed(m, 4));
            }
            (buildkit::exec(exec, message(op, 10), count)?, outputs)
        } else if let Some(file) = message(op, 4) {
            let outputs = proto::all(file, 2)
                .map(|a| signed(a, 3))
                .filter(|&o| o >= 0)
                .collect();
            (buildkit::file(file, count)?, outputs)
        } else if let Some(diff) = message(op, 7) {
            (buildkit::diff(diff, count), vec![0])
        } else if let Some(build) = message(op, 5) {
            (buildkit::build(build, count), vec![0])
        } else {
            (buildkit::merge(message(op, 6)?, count), vec![0])
        };
        Some(Plan {
            map,
            outputs,
            inputs,
        })
    }

    /// The key of the output `index` of an operation, linked to what is known of its inputs
    /// without solving them.
    fn key_of(&mut self, digest: &str, index: i64) -> Option<usize> {
        let at = (digest.to_string(), index);
        if let Some(&key) = self.keys.get(&at) {
            return key;
        }
        let key = self.new_key(digest, index);
        self.keys.insert(at, key);
        key
    }

    fn new_key(&mut self, digest: &str, index: i64) -> Option<usize> {
        if let Some(source) = message(self.ops.get(digest)?, 3) {
            let identifier = proto::string(source, 1);
            if identifier.starts_with("local://") {
                return None;
            }
            let Some(name) = identifier.strip_prefix("docker-image://") else {
                let of = self.source_key(&identifier, &proto::map(source, 2))?;
                if index != 0 {
                    return None;
                }
                let mut session = self.p.cache.buildkit.borrow_mut();
                return Some(session.graph.key(buildkit::root_key(&of, 0), 0));
            };
            let (tagged, pinned) = name.split_once('@')?;
            // The key names what is pinned: the image here must be that one. An image only
            // Elfo has is pinned to its id, a key BuildKit never derives.
            let known = [tagged, name]
                .iter()
                .any(|n| match crate::images::repo_digest(n) {
                    Some(digest) => digest == pinned,
                    None => super::stored(n)
                        .and_then(|file| std::fs::read(file).ok())
                        .and_then(|tar| image::read_bytes(&tar).ok())
                        .is_some_and(|i| pinned.strip_prefix("sha256:") == Some(&i.id)),
                });
            if !known || index != 0 {
                return None;
            }
            let limit = proto::map(source, 2)
                .into_iter()
                .find(|(k, _)| k == "image.layerlimit")
                .and_then(|(_, v)| v.parse().ok());
            let platform = message(self.ops.get(digest)?, 10);
            let of = buildkit::image(pinned, platform, limit);
            let mut session = self.p.cache.buildkit.borrow_mut();
            return Some(session.graph.key(buildkit::root_key(&of, 0), 0));
        }
        let plan = self.plan(digest)?;
        if !plan.outputs.contains(&index) {
            return None;
        }
        let from: Vec<Option<usize>> = plan
            .inputs
            .iter()
            .map(|(d, i)| self.key_of(d, *i))
            .collect();
        let mut session = self.p.cache.buildkit.borrow_mut();
        let of = buildkit::root_key(&plan.map.digest, index);
        let key = session.graph.key(of, plan.inputs.len());
        for (i, (dep, from)) in plan.map.deps.iter().zip(from).enumerate() {
            if let Some(from) = from {
                session.graph.link(key, i, &dep.selector, from);
            }
        }
        Some(key)
    }

    /// The key BuildKit gives a git or HTTP source. None if it is not known without what
    /// Elfo does not do, or the source does not answer.
    fn source_key(&mut self, identifier: &str, attrs: &[(String, String)]) -> Option<String> {
        let attrs: BTreeMap<&str, &str> = attrs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let (scheme, rest) = identifier.split_once("://")?;
        let other = |prefix: &str| attrs.keys().any(|k| k.starts_with(prefix));
        match scheme {
            "git" => {
                if ["git.mtime", "git.skipsubmodules", "git.bundle", "git.sig"]
                    .iter()
                    .chain(&["git.fetchbycommit", "git.checkoutbundle"])
                    .any(|p| other(p))
                {
                    return None;
                }
                let token = self.p.secrets.iter().find(|(k, _)| k == "GIT_AUTH_TOKEN");
                let key = git_source(rest, &attrs)
                    .cache_key(token.map(|(_, f)| f.as_path()))
                    .ok()?;
                Some(buildkit::source(&key))
            }
            "http" | "https" => {
                if ["http.header", "http.authheadersecret", "http.sig"]
                    .iter()
                    .any(|p| other(p))
                {
                    return None;
                }
                let number = |a: &str| attrs.get(a).and_then(|v| v.parse().ok()).unwrap_or(0);
                let manual = attrs.get("http.filename").copied();
                let (name, checksum, modified) = match attrs.get("http.checksum") {
                    Some(sum) => (file_name(identifier, manual, None), sum.to_string(), None),
                    None => {
                        let got = self.download(identifier).ok()?;
                        (
                            file_name(identifier, manual, got.name.as_deref()),
                            format!("sha256:{}", crate::sha256::hex(&got.body)),
                            got.modified.clone(),
                        )
                    }
                };
                Some(buildkit::source(&buildkit::http(
                    &name,
                    number("http.perm"),
                    number("http.uid"),
                    number("http.gid"),
                    &checksum,
                    modified.as_deref(),
                )))
            }
            _ => None,
        }
    }

    fn download(&mut self, url: &str) -> Result<Rc<crate::registry::Download>, String> {
        if let Some(got) = self.downloads.get(url) {
            return Ok(got.clone());
        }
        let got = Rc::new(crate::registry::download(url)?);
        self.downloads.insert(url.to_string(), got.clone());
        Ok(got)
    }

    /// Links `keys` to the content of the input `at`, solved as `from`.
    fn link_content(&mut self, plan: &Plan, at: usize, from: &Out, keys: &[usize]) {
        let Some(selectors) = &plan.map.deps[at].content else {
            return;
        };
        let local = self
            .ops
            .get(&plan.inputs[at].0)
            .and_then(|op| message(op, 3))
            .is_some_and(|source| proto::string(source, 1).starts_with("local://"));
        let Some(content) = buildkit::content(&from.nodes, selectors, local) else {
            return;
        };
        let mut session = self.p.cache.buildkit.borrow_mut();
        let content = session.graph.content(&content);
        for &key in keys {
            session.graph.link(key, at, "", content);
        }
    }

    /// The outputs of an operation as an imported cache of BuildKit has them: the inputs are
    /// solved only as far as their content is needed for the keys.
    fn restore(&mut self, digest: &str) -> Option<Vec<Out>> {
        if let Some(solved) = self.solved.get(digest) {
            return Some(solved.clone());
        }
        let cache = self.p.cache;
        if self.missed.contains(digest)
            || !cache.keyed
            || cache.off
            || self.uncached.contains_key(digest)
            || cache.buildkit.borrow().imports.is_empty()
        {
            return None;
        }
        self.missed.insert(digest.to_string());
        let plan = self.plan(digest)?;
        let keys: Vec<usize> = plan
            .outputs
            .iter()
            .map(|&i| self.key_of(digest, i))
            .collect::<Option<_>>()?;
        if keys.is_empty() {
            return None;
        }
        let find = |keys: &[usize]| {
            let mut session = cache.buildkit.borrow_mut();
            keys.iter()
                .map(|&k| session.find(k))
                .collect::<Option<Vec<_>>>()
        };
        // The steps before this one first: what they read of the context is part of their keys.
        for (input, _) in &plan.inputs {
            if message(self.ops.get(input)?, 3).is_none() {
                self.restore(input);
            }
        }
        let found = match find(&keys) {
            Some(found) => found,
            None => {
                for at in 0..plan.inputs.len() {
                    if plan.map.deps[at].content.is_none() {
                        continue;
                    }
                    let (input, index) = plan.inputs[at].clone();
                    let source = message(self.ops.get(&input)?, 3).is_some();
                    let from = if source {
                        self.output(&input, index).ok()
                    } else {
                        let outputs = self.restore(&input);
                        outputs.and_then(|o| o.get(usize::try_from(index).ok()?).cloned())
                    };
                    if let Some(from) = from {
                        self.link_content(&plan, at, &from, &keys);
                    }
                }
                find(&keys)?
            }
        };
        let mut outputs = Vec::new();
        for (&key, (chain, time)) in keys.iter().zip(found) {
            let nodes = self.tree(&chain).ok()?;
            cache
                .buildkit
                .borrow_mut()
                .graph
                .result(key, chain.clone(), time);
            let diffs: Vec<String> = chain.iter().map(|l| buildkit::digest(l)).collect();
            let diffs: Vec<&str> = diffs.iter().map(String::as_str).collect();
            outputs.push(Out {
                nodes: Arc::new(nodes),
                layers: chain,
                key: crate::build_cache::key(&diffs),
                time: Some(time),
                cache: Some(key),
            });
        }
        if let Some(name) = self.title(digest) {
            crate::progress::start(&name);
            crate::progress::cached();
            crate::progress::done(None);
            if !crate::progress::enabled() {
                eprintln!("[loader] CACHED {name}");
            }
        }
        self.solved.insert(digest.to_string(), outputs.clone());
        Some(outputs)
    }

    /// What the progress calls a step.
    fn title(&self, digest: &str) -> Option<String> {
        let op = self.ops.get(digest)?;
        if let Some(name) = self.names.get(digest) {
            return Some(name.clone());
        }
        message(op, 2).map(|exec| strings(proto::bytes(exec, 1), 1).join(" "))
    }

    /// The files of a chain of layers, from those of the longest part of it already solved.
    fn tree(&self, chain: &[Arc<Vec<u8>>]) -> Result<Nodes, String> {
        let below = self
            .solved
            .values()
            .flatten()
            .filter(|o| chain.len() >= o.layers.len() && chain.starts_with(&o.layers))
            .max_by_key(|o| o.layers.len());
        let mut nodes = below.map_or_else(Nodes::new, |o| (*o.nodes).clone());
        for layer in &chain[below.map_or(0, |o| o.layers.len())..] {
            image::apply_layer(&crate::tar::read(layer)?, &mut nodes)?;
        }
        Ok(nodes)
    }

    /// Records what the solving of an operation made, under its keys.
    fn keep(&mut self, digest: &str, made: &mut [Out]) {
        if !self.p.cache.keyed {
            return;
        }
        if self.ops.get(digest).and_then(|op| message(op, 3)).is_some() {
            if let Some(out) = made.first_mut() {
                out.cache = self.key_of(digest, 0);
            }
            return;
        }
        let Some(plan) = self.plan(digest) else {
            return;
        };
        for &index in &plan.outputs {
            let Some(key) = self.key_of(digest, index) else {
                continue;
            };
            for (at, (input, i)) in plan.inputs.iter().enumerate() {
                let from = self.solved.get(input);
                let from = from.and_then(|o| o.get(usize::try_from(*i).ok()?).cloned());
                if let Some(from) = from {
                    self.link_content(&plan, at, &from, &[key]);
                }
            }
            if let Some(out) = usize::try_from(index).ok().and_then(|i| made.get_mut(i)) {
                let time = out.time.unwrap_or_else(crate::containers::now);
                out.cache = Some(key);
                let mut session = self.p.cache.buildkit.borrow_mut();
                session.graph.result(key, out.layers.clone(), time);
            }
        }
    }

    /// Runs an operation the cache did not give at first.
    fn make(&mut self, digest: &str, op: &[u8]) -> Result<Vec<Out>, String> {
        // With the inputs solved, the content of all of them is known: the cache may have it.
        if self.p.cache.keyed && !self.p.cache.buildkit.borrow().imports.is_empty() {
            for input in proto::all(op, 1) {
                self.output(&proto::string(input, 1), signed(input, 2))?;
            }
            self.missed.remove(digest);
            if let Some(found) = self.restore(digest) {
                return Ok(found);
            }
        }
        let mut made = self.op(digest, op).inspect_err(|_| self.place(digest))?;
        self.keep(digest, &mut made);
        Ok(made)
    }

    fn op(&mut self, digest: &str, op: &[u8]) -> Result<Vec<Out>, String> {
        let mut inputs = Vec::new();
        for input in proto::all(op, 1) {
            inputs.push(self.output(&proto::string(input, 1), signed(input, 2))?);
        }
        if let Some(exec) = message(op, 2) {
            return self
                .exec(digest, exec, &inputs)
                .inspect(|_| crate::progress::done(None))
                .inspect_err(|e| crate::progress::done(Some(e)));
        }
        if let Some(source) = message(op, 3) {
            return Ok(vec![self.source(source)?]);
        }
        if let Some(file) = message(op, 4) {
            if let Some(name) = self.names.get(digest) {
                crate::progress::start(name);
            }
            let fresh = self.p.cache.off || self.uncached.contains_key(digest);
            return self
                .file(file, &inputs, fresh)
                .inspect(|_| crate::progress::done(None))
                .inspect_err(|e| crate::progress::done(Some(e)));
        }
        if let Some(build) = message(op, 5) {
            return Ok(vec![self.nested(build, &inputs)?]);
        }
        let input = |i: i64| -> Result<Out, String> {
            if i < 0 {
                return Ok(Out::default());
            }
            inputs
                .get(i as usize)
                .cloned()
                .ok_or_else(|| "an operation names a missing input".to_string())
        };
        if let Some(merge) = message(op, 6) {
            let mut nodes = Nodes::new();
            let mut layers = Vec::new();
            let mut keys = vec!["merge".to_string()];
            let mut time = None;
            for m in proto::all(merge, 1) {
                let from = input(signed(m, 1))?;
                for layer in &from.layers {
                    image::apply_layer(&crate::tar::read(layer)?, &mut nodes)?;
                }
                time = time.max(from.time);
                layers.extend(from.layers);
                keys.push(from.key);
            }
            let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
            return Ok(vec![Out {
                nodes: Arc::new(nodes),
                layers,
                key: crate::build_cache::key(&keys),
                time,
                cache: None,
            }]);
        }
        if let Some(diff) = message(op, 7) {
            let side = |field| match message(diff, field) {
                Some(m) => input(signed(m, 1)),
                None => Ok(Out::default()),
            };
            let (lower, upper) = (side(1)?, side(2)?);
            let changes = crate::build_cache::diff(&lower.nodes, &upper.nodes);
            let layer = image::layer_of(&changes);
            let mut nodes = Nodes::new();
            image::apply_layer(&crate::tar::read(&layer)?, &mut nodes)?;
            return Ok(vec![Out {
                nodes: Arc::new(nodes),
                key: crate::build_cache::key(&["diff", &lower.key, &upper.key]),
                time: upper.time,
                layers: vec![Arc::new(layer)],
                cache: None,
            }]);
        }
        Err("an LLB operation of an unknown kind".to_string())
    }

    /// `BuildOp`: a definition read from a file of an input.
    fn nested(&mut self, build: &[u8], inputs: &[Out]) -> Result<Out, String> {
        let from = inputs.first().ok_or("BuildOp: no input")?;
        let name = proto::map(build, 4)
            .into_iter()
            .find(|(k, _)| k == "llbbuild.filename")
            .map_or_else(|| "buildkit.llb.definition".to_string(), |(_, v)| v);
        let data = from.lookup(&format!("/{name}"))?;
        self.definition(&data.data)
    }

    // ---- sources ----

    fn source(&mut self, source: &[u8]) -> Result<Out, String> {
        let identifier = proto::string(source, 1);
        let attrs: BTreeMap<String, String> = proto::map(source, 2).into_iter().collect();
        let attr = |name: &str| attrs.get(name).map(String::as_str);
        let (scheme, rest) = identifier
            .split_once("://")
            .ok_or_else(|| format!("invalid source {identifier}"))?;
        match scheme {
            "docker-image" => {
                let pull = self.p.pull || attr("image.resolvemode") == Some("pull");
                let base = load_image(rest, pull)?;
                self.p
                    .cache
                    .materials
                    .borrow_mut()
                    .push((rest.to_string(), base.key.clone()));
                Ok(from_base(base))
            }
            "oci-layout" => Ok(from_base(layout_image(rest)?)),
            "local" => {
                let list = |name: &str| -> Vec<String> {
                    attr(name)
                        .and_then(|v| json::parse(v).ok())
                        .map(|j| {
                            j.list()
                                .iter()
                                .filter_map(|x| x.text().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default()
                };
                let mut only = list("local.includepattern");
                only.extend(list("local.followpaths"));
                let exclude = list("local.excludepatterns");
                self.files(rest, &only, &exclude)
            }
            "git" => {
                let token = self.p.secrets.iter().find(|(k, _)| k == "GIT_AUTH_TOKEN");
                let attrs = attrs
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                let (root, scratch) =
                    git_source(rest, &attrs).fetch(token.map(|(_, f)| f.as_path()))?;
                let mut nodes = Nodes::new();
                let copied = host_copy(&mut nodes, &root, "", "/", (0, 0), &Ignore(Vec::new()));
                let _ = std::fs::remove_dir_all(scratch);
                copied?;
                Ok(fresh(nodes))
            }
            "http" | "https" => {
                let got = self.download(&identifier)?;
                let data = got.body.clone();
                if let Some(sum) = attr("http.checksum") {
                    let got = format!("sha256:{}", crate::sha256::hex(&data));
                    if got != sum {
                        return Err(format!("digest mismatch {got}: {sum}"));
                    }
                }
                let name = file_name(&identifier, attr("http.filename"), got.name.as_deref());
                let number = |a: &str| attr(a).and_then(|v| v.parse::<u32>().ok());
                let mode = number("http.perm").unwrap_or(0o600) & 0o7777;
                let mut nodes = Nodes::new();
                put(
                    &mut nodes,
                    &normalize(&name),
                    S_IFREG | mode,
                    number("http.uid").unwrap_or(0),
                    number("http.gid").unwrap_or(0),
                    data.into(),
                );
                Ok(fresh(nodes))
            }
            other => Err(format!("unsupported source {other}://")),
        }
    }

    /// `local://name`: a folder of the client.
    pub fn local(&mut self, name: &str) -> Result<Out, String> {
        self.files(name, &[], &[])
    }

    fn files(&mut self, name: &str, only: &[String], exclude: &[String]) -> Result<Out, String> {
        let (folder, mut ignore) = match name {
            "context" => (
                self.p.context.to_path_buf(),
                Ignore::read(self.p.context, self.p.ignore.as_deref()),
            ),
            "dockerfile" => (self.dockerfile.clone(), Ignore(Vec::new())),
            other => {
                let value = self
                    .p
                    .contexts
                    .iter()
                    .find(|(k, _)| k == other)
                    .map(|(_, v)| v)
                    .ok_or_else(|| format!("no local source {other}"))?;
                let folder = PathBuf::from(value);
                let ignore = Ignore::read(&folder, None);
                (folder, ignore)
            }
        };
        ignore
            .0
            .extend(exclude.iter().map(|x| match x.strip_prefix('!') {
                Some(r) => (true, r.trim_matches('/').to_string()),
                None => (false, x.trim_matches('/').to_string()),
            }));
        let mut nodes = Nodes::new();
        host_copy(&mut nodes, &folder, "", "/", (0, 0), &ignore)?;
        nodes.remove("/");
        if !only.is_empty() {
            let kept: Vec<String> = nodes
                .keys()
                .filter(|path| {
                    only.iter().any(|x| {
                        let x = x.trim_start_matches("./").trim_matches('/');
                        let mut at = path.trim_start_matches('/');
                        loop {
                            if x.is_empty() || x == "." || super::glob_match_text(x, at) {
                                return true;
                            }
                            match at.rfind('/') {
                                Some(i) => at = &at[..i],
                                None => return false,
                            }
                        }
                    })
                })
                .cloned()
                .collect();
            let mut some = Nodes::new();
            for path in kept {
                dirs_until(&mut some, parent(&path));
                some.insert(path.clone(), nodes[&path].clone());
            }
            some.remove("/");
            nodes = some;
        }
        Ok(fresh(nodes))
    }

    // ---- commands ----

    fn exec(&mut self, digest: &str, exec: &[u8], inputs: &[Out]) -> Result<Vec<Out>, String> {
        let meta = proto::bytes(exec, 1);
        let args = strings(meta, 1);
        let network = proto::uint(exec, 3);
        let insecure = proto::uint(exec, 4) == 1;
        let mut flags = self.p.run_flags.clone();
        if network == 2 {
            flags.push("--network=none".into());
        }
        if insecure {
            if !self.p.allow.iter().any(|a| a == "security.insecure") {
                return Err("security.insecure is not allowed".into());
            }
            flags.push("--privileged".into());
        }
        for host in proto::all(meta, 6) {
            let (name, ip) = (proto::string(host, 1), proto::string(host, 2));
            flags.push(format!("--add-host={name}:{ip}"));
        }
        let hostname = proto::string(meta, 7);
        if !hostname.is_empty() {
            flags.push(format!("--hostname={hostname}"));
        }
        for limit in proto::all(meta, 9) {
            let name = proto::string(limit, 1);
            let (soft, hard) = (signed(limit, 2), signed(limit, 3));
            flags.push(format!("--ulimit={name}={soft}:{hard}"));
        }
        for device in proto::all(exec, 6) {
            let name = proto::string(device, 1);
            let required = proto::uint(device, 2) == 0;
            if !super::build_device(&name, required, &self.p.allow, &mut flags)? {
                return Err("a device needs the device entitlement".into());
            }
        }
        let env: Vec<(String, String)> = strings(meta, 2)
            .iter()
            .filter_map(|e| e.split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();

        // The root, then the mounts on it, the ones above before those below.
        let mut all = messages(exec, 2);
        all.sort_by_key(|m| proto::string(m, 3));
        let input = |m: &[u8]| -> Out {
            usize::try_from(signed(m, 1))
                .ok()
                .and_then(|i| inputs.get(i).cloned())
                .unwrap_or_default()
        };
        let root = all.iter().find(|m| proto::string(m, 3) == "/").copied();
        let root_input = root.map(input).unwrap_or_default();
        let selector = root.map(|m| proto::string(m, 2)).unwrap_or_default();
        let base = if selector.is_empty() || selector == "/" {
            (*root_input.nodes).clone()
        } else {
            subtree(&root_input.nodes, &selector)
        };
        let (mut stage, mut mounted) =
            self.prepare(&all, base, &|m| (signed(m, 1) >= 0).then(|| input(m)))?;
        stage.cfg = Config {
            env: env.clone(),
            workdir: proto::string(meta, 3),
            user: proto::string(meta, 4),
            ..Config::default()
        };
        let before = stage.nodes.clone();
        let mut run_env = Vec::new();
        if let Some(proxy) = message(meta, 5) {
            for (field, name) in [
                (1, "HTTP_PROXY"),
                (2, "HTTPS_PROXY"),
                (3, "FTP_PROXY"),
                (4, "NO_PROXY"),
                (5, "ALL_PROXY"),
            ] {
                let value = proto::string(proxy, field);
                if !value.is_empty() {
                    run_env.push((name.to_lowercase(), value.clone()));
                    run_env.push((name.to_string(), value));
                }
            }
        }
        for secret in proto::all(exec, 5) {
            let (id, name) = (proto::string(secret, 1), proto::string(secret, 2));
            let mount = mounts::Mount {
                kind: "secret".into(),
                id,
                env: name,
                required: proto::uint(secret, 3) == 0,
                ..mounts::Mount::default()
            };
            mounted.add(&mut stage.nodes, &mount, "/", self.p, &mut |_, _| {
                Ok(Nodes::new())
            })?;
        }
        run_env.extend(mounted.env.iter().cloned());
        if let Some((guest, _)) = mounted.forward.first()
            && !env.iter().any(|(k, _)| k == "SSH_AUTH_SOCK")
        {
            let path = guest.split('\t').next().unwrap_or_default();
            run_env.push(("SSH_AUTH_SOCK".to_string(), path.to_string()));
        }

        let outputs: Vec<(usize, &[u8])> = all
            .iter()
            .filter_map(|m| {
                let readonly = proto::uint(m, 5) != 0;
                let at = usize::try_from(signed(m, 4)).ok()?;
                // Only a bind mount has an output: the others leave the field at 0.
                let bind = proto::uint(m, 6) == 0;
                (bind && (!readonly || proto::string(m, 3) == "/")).then_some((at, *m))
            })
            .collect();
        let count = outputs.iter().map(|(i, _)| i + 1).max().unwrap_or(0);
        let keys: Vec<&str> = inputs.iter().map(|i| i.key.as_str()).collect();
        // Of the command and of what its inputs hold, not of the operation's digest: that one
        // has the session of the client in it, a new one each time.
        let command = crate::sha256::hex(exec);
        let key = crate::build_cache::key(&[&command, &keys.join(" ")]);
        let entry = |i: usize| crate::build_cache::key(&[&key, &i.to_string()]);
        let cached: Option<Vec<Vec<u8>>> = (!self.p.cache.off
            && !self.uncached.contains_key(digest))
        .then(|| {
            (0..count)
                .map(|i| crate::build_cache::get(&entry(i)))
                .collect()
        })
        .flatten();

        // What each output was before the command: the layer is what changed since.
        let previous = |m: &[u8]| -> Nodes {
            if proto::string(m, 3) == "/" {
                return before.clone();
            }
            let from = input(m);
            subtree(&from.nodes, &proto::string(m, 2))
        };
        let name = || {
            let custom = self.names.get(digest).cloned();
            custom.unwrap_or_else(|| args.join(" "))
        };
        let layers = match cached {
            Some(layers) => {
                crate::progress::start(&name());
                crate::progress::cached();
                layers
            }
            None => {
                crate::progress::start(&name());
                let forward = &mounted.forward;
                let codes = integers(meta, 12);
                super::run(&mut stage, args.clone(), &flags, &run_env, forward, &codes)?;
                mounted.save_caches(&stage.nodes);
                let after = stage.nodes;
                let mut layers = vec![Vec::new(); count];
                for &(i, m) in &outputs {
                    let target = normalize(&proto::string(m, 3));
                    let now = if target == "/" {
                        let mut rest = after.clone();
                        mounted.remove(&mut rest, &before);
                        rest
                    } else {
                        subtree(&after, &target)
                    };
                    let diff = crate::build_cache::diff(&previous(m), &now);
                    layers[i] = crate::build_cache::layer(&diff);
                    if let Err(e) = crate::build_cache::put(&entry(i), &layers[i]) {
                        eprintln!("[loader] warning: build cache: {e}");
                    }
                }
                layers
            }
        };
        self.p.cache.used.borrow_mut().extend((0..count).map(entry));

        let mut results = vec![Out::default(); count];
        for &(i, m) in &outputs {
            let mut nodes = previous(m);
            image::apply_layer(&crate::tar::read(&layers[i])?, &mut nodes)?;
            let from = input(m);
            let at = previous(m);
            let changed = crate::build_cache::diff(&at, &nodes);
            let mut stack = if proto::string(m, 2).is_empty() || proto::string(m, 2) == "/" {
                from.layers
            } else {
                vec![Arc::new(image::layer_of(
                    &at.values().cloned().collect::<Vec<_>>(),
                ))]
            };
            if !changed.is_empty() {
                stack.push(Arc::new(image::layer_of(&changed)));
            }
            results[i] = Out {
                key: crate::build_cache::key(&[&entry(i), &crate::sha256::hex(&layers[i])]),
                nodes: Arc::new(nodes),
                layers: stack,
                time: crate::build_cache::created(&entry(i)),
                cache: None,
            };
        }
        Ok(results)
    }

    /// The root `base` with `mounts` on it (those of "/" aside); `input` is what each one is
    /// made of, `None` for an empty one.
    fn prepare(
        &mut self,
        mounts: &[&[u8]],
        base: Nodes,
        input: &dyn Fn(&[u8]) -> Option<Out>,
    ) -> Result<(Stage, mounts::Mounted), String> {
        let mut stage = Stage {
            name: None,
            nodes: base,
            cfg: Config::default(),
            shell: Vec::new(),
            args: BTreeMap::new(),
            layers: Vec::new(),
            key: String::new(),
            made: None,
        };
        let mut mounted = mounts::Mounted::default();
        for m in mounts {
            let target = normalize(&proto::string(m, 3));
            if target == "/" {
                continue;
            }
            let given = input(m);
            let from = given.clone().unwrap_or_default();
            let source = proto::string(m, 2);
            let kind = proto::uint(m, 6);
            let mut mount = mounts::Mount {
                target: target.clone(),
                ..mounts::Mount::default()
            };
            match kind {
                // BIND
                0 => {
                    if given.is_none() {
                        dirs_until(&mut stage.nodes, &target);
                    } else {
                        graft(&mut stage.nodes, &from.nodes, &source, &target)?;
                    }
                    mounted.targets.push(target);
                    continue;
                }
                // SECRET and SSH
                1 | 2 => {
                    let options = proto::bytes(m, if kind == 1 { 21 } else { 22 });
                    mount.kind = if kind == 1 { "secret" } else { "ssh" }.into();
                    mount.id = proto::string(options, 1);
                    mount.uid = proto::uint(options, 2) as u32;
                    mount.gid = proto::uint(options, 3) as u32;
                    mount.mode = Some(proto::uint(options, 4) as u32);
                    mount.required = proto::uint(options, 5) == 0;
                }
                // CACHE
                3 => {
                    let options = proto::bytes(m, 20);
                    mount.kind = "cache".into();
                    mount.id = proto::string(options, 1);
                    mount.sharing = match proto::uint(options, 2) {
                        1 => "private",
                        2 => "locked",
                        _ => "shared",
                    }
                    .into();
                    mount.source = source.clone();
                    if given.is_some() {
                        mount.from = "input".into();
                    }
                }
                4 => mount.kind = "tmpfs".into(),
                other => return Err(format!("unsupported mount type {other}")),
            }
            let nodes = from.nodes.clone();
            mounted.add(&mut stage.nodes, &mount, "/", self.p, &mut |_, _| {
                Ok((*nodes).clone())
            })?;
        }
        Ok((stage, mounted))
    }

    /// The files of a gateway container: `mounts` are made of the outputs `of` names.
    pub fn container(
        &mut self,
        mounts: &[&[u8]],
        of: &dyn Fn(&str) -> Option<Out>,
    ) -> Result<(Nodes, Vec<(String, String)>), String> {
        let mut all = mounts.to_vec();
        all.sort_by_key(|m| proto::string(m, 3));
        let input = |m: &[u8]| of(&proto::string(m, 23));
        let root = all.iter().find(|m| proto::string(m, 3) == "/").copied();
        let selector = root.map(|m| proto::string(m, 2)).unwrap_or_default();
        let base = root.and_then(input).map_or_else(Nodes::new, |o| {
            if selector.is_empty() || selector == "/" {
                (*o.nodes).clone()
            } else {
                subtree(&o.nodes, &selector)
            }
        });
        let (stage, mounted) = self.prepare(&all, base, &input)?;
        Ok((stage.nodes, mounted.forward))
    }

    // ---- file actions ----

    fn file(&mut self, file: &[u8], inputs: &[Out], fresh: bool) -> Result<Vec<Out>, String> {
        let actions = messages(file, 2);
        // Indices past the inputs name the results of earlier actions.
        let mut made: Vec<Out> = inputs.to_vec();
        let mut results: Vec<(usize, Out)> = Vec::new();
        let mut all_kept = true;
        for (n, action) in actions.iter().enumerate() {
            let pick = |i: i64| -> Result<Out, String> {
                if i < 0 {
                    return Ok(Out::default());
                }
                made.get(i as usize)
                    .cloned()
                    .ok_or_else(|| "a file action names a missing input".to_string())
            };
            let base = pick(signed(action, 1))?;
            let other = pick(signed(action, 2))?;
            let mut nodes = (*base.nodes).clone();
            apply(action, &mut nodes, &other.nodes)?;
            let done = crate::sha256::hex(action);
            let key = crate::build_cache::key(&[&done, &n.to_string(), &base.key, &other.key]);
            let mut out = base.changed(nodes, key);
            if let Ok(i) = usize::try_from(signed(action, 3)) {
                // An output whose layer the cache has is that of a build before this one.
                let diff = crate::build_cache::diff(&base.nodes, &out.nodes);
                let layer = image::layer_of(&diff);
                let kept = !fresh && crate::build_cache::get(&out.key).is_some_and(|o| o == layer);
                if !kept {
                    all_kept = false;
                    if let Err(e) = crate::build_cache::put(&out.key, &layer) {
                        eprintln!("[loader] warning: build cache: {e}");
                    }
                }
                out.time = crate::build_cache::created(&out.key).max(out.time);
                self.p.cache.used.borrow_mut().push(out.key.clone());
                results.push((i, out.clone()));
            }
            made.push(out);
        }
        if all_kept && !results.is_empty() {
            crate::progress::cached();
        }
        results.sort_by_key(|(i, _)| *i);
        Ok(results.into_iter().map(|(_, o)| o).collect())
    }
}

fn from_base(base: super::Base) -> Out {
    Out {
        nodes: Arc::new(base.nodes),
        layers: base.layers.iter().map(|l| Arc::new(l.to_vec())).collect(),
        key: base.key,
        time: None,
        cache: None,
    }
}

/// The output of a source that is a set of files: one layer.
fn fresh(nodes: Nodes) -> Out {
    let mut nodes = nodes;
    nodes.remove("/");
    let all: Vec<Node> = nodes.values().cloned().collect();
    Out {
        key: crate::build_cache::digest(&all),
        layers: vec![Arc::new(image::layer_of(&all))],
        nodes: Arc::new(nodes),
        time: None,
        cache: None,
    }
}

/// `ChownOpt`: the user and group of what an action writes.
fn owner(chown: Option<&[u8]>, nodes: &Nodes) -> Result<Option<(u32, u32)>, String> {
    let Some(chown) = chown else {
        return Ok(None);
    };
    let id = |field: u32, file: &str| -> Result<Option<u32>, String> {
        let Some(user) = message(chown, field) else {
            return Ok(None);
        };
        let Some(by_name) = message(user, 1) else {
            return Ok(Some(proto::uint(user, 2) as u32));
        };
        let name = proto::string(by_name, 1);
        let text = lookup(nodes, file)
            .map(|n| String::from_utf8_lossy(&n.data).into_owned())
            .unwrap_or_default();
        text.lines()
            .filter_map(|l| {
                let c: Vec<&str> = l.split(':').collect();
                (c.first() == Some(&name.as_str())).then(|| c.get(2)?.parse().ok())?
            })
            .next()
            .map(Some)
            .ok_or_else(|| format!("{name}: does not exist in {file}"))
    };
    let user = id(1, "/etc/passwd")?.unwrap_or(0);
    let group = id(2, "/etc/group")?.unwrap_or(user);
    Ok(Some((user, group)))
}

/// One `FileAction` on `nodes`; `from` is the secondary input, the source of a copy.
fn apply(action: &[u8], nodes: &mut Nodes, from: &Nodes) -> Result<(), String> {
    let has_parent = |nodes: &Nodes, path: &str| {
        let folder = parent(path);
        folder == "/"
            || nodes
                .get(folder)
                .is_some_and(|n| n.mode & S_IFMT == S_IFDIR)
    };
    if let Some(mkfile) = message(action, 5) {
        let path = resolve(nodes, &proto::string(mkfile, 1));
        if !has_parent(nodes, &path) {
            return Err(format!("{path}: no such file or directory"));
        }
        let mode = S_IFREG | (proto::uint(mkfile, 2) as u32 & 0o7777);
        let (uid, gid) = owner(message(mkfile, 4), nodes)?.unwrap_or((0, 0));
        let data = proto::bytes(mkfile, 3).to_vec();
        put(nodes, &path, mode, uid, gid, data.into());
    } else if let Some(mkdir) = message(action, 6) {
        let path = resolve(nodes, &proto::string(mkdir, 1));
        let parents = proto::uint(mkdir, 3) != 0;
        if !parents && !has_parent(nodes, &path) {
            return Err(format!("{path}: no such file or directory"));
        }
        if let Some(n) = nodes.get(&path) {
            if !parents || n.mode & S_IFMT != S_IFDIR {
                return Err(format!("{path}: file exists"));
            }
            return Ok(());
        }
        let mode = S_IFDIR | (proto::uint(mkdir, 2) as u32 & 0o7777);
        let (uid, gid) = owner(message(mkdir, 4), nodes)?.unwrap_or((0, 0));
        put(nodes, &path, mode, uid, gid, Default::default());
    } else if let Some(rm) = message(action, 7) {
        let pattern = normalize(&proto::string(rm, 1));
        let found: Vec<String> = if proto::uint(rm, 3) != 0 {
            nodes
                .keys()
                .filter(|p| super::glob_match_text(&pattern, p))
                .cloned()
                .collect()
        } else {
            let folder = resolve(nodes, parent(&pattern));
            let name = pattern.rsplit('/').next().unwrap_or_default();
            let path = join(&folder, name);
            nodes
                .contains_key(&path)
                .then_some(path)
                .into_iter()
                .collect()
        };
        if found.is_empty() && proto::uint(rm, 2) == 0 && proto::uint(rm, 3) == 0 {
            return Err(format!("{pattern}: no such file or directory"));
        }
        for path in found {
            let under: Vec<String> = below(nodes, &path)
                .map(|(name, _)| join(&path, name))
                .collect();
            for p in under {
                nodes.remove(&p);
            }
            nodes.remove(&path);
        }
    } else if let Some(link) = message(action, 8) {
        // `oldpath` is what the link says; `newpath` is the link.
        let path = normalize(&proto::string(link, 2));
        if nodes.contains_key(&path) {
            return Err(format!("{path}: file exists"));
        }
        let (uid, gid) = owner(message(link, 3), nodes)?.unwrap_or((0, 0));
        let target = proto::string(link, 1).into_bytes();
        put(nodes, &path, S_IFLNK | 0o777, uid, gid, target.into());
    } else if let Some(copy) = message(action, 4) {
        copy_action(copy, nodes, from)?;
    } else {
        return Err("a file action of an unknown kind".to_string());
    }
    Ok(())
}

/// What `FileActionCopy` says.
struct Copy {
    owner: Option<(u32, u32)>,
    mode: Option<u32>,
    mode_text: String,
    include: Vec<String>,
    exclude: Vec<String>,
}

impl Copy {
    /// The folders missing above `path`, which take the owner of the copy.
    fn folders(&self, nodes: &mut Nodes, path: &str) {
        let mut missing = Vec::new();
        let mut at = parent(path);
        while at != "/" && !nodes.contains_key(at) {
            missing.push(at.to_string());
            at = parent(at);
        }
        let (uid, gid) = self.owner.unwrap_or((0, 0));
        for folder in missing.iter().rev() {
            put(nodes, folder, S_IFDIR | 0o755, uid, gid, Default::default());
        }
    }

    /// Whether the entry `name` of a copied folder is wanted.
    fn wants(&self, name: &str) -> bool {
        let matches = |patterns: &[String]| Patterns::new(patterns).matches(name, None).0;
        (self.include.is_empty() || matches(&self.include)) && !matches(&self.exclude)
    }

    fn put(&self, nodes: &mut Nodes, path: &str, n: &Node) -> Result<(), String> {
        let mut mode = n.mode;
        if n.mode & S_IFMT != S_IFLNK {
            if let Some(m) = self.mode {
                mode = (mode & S_IFMT) | (m & 0o7777);
            } else if !self.mode_text.is_empty() {
                mode = (mode & S_IFMT) | super::chmod_of(&self.mode_text, mode)?;
            }
        }
        let (uid, gid) = self.owner.unwrap_or((n.uid, n.gid));
        // A folder that is there keeps what is in it.
        put(nodes, path, mode, uid, gid, n.data.clone());
        Ok(())
    }
}

fn copy_action(copy: &[u8], nodes: &mut Nodes, from: &Nodes) -> Result<(), String> {
    let source = proto::string(copy, 1);
    let dest_text = proto::string(copy, 2);
    let flag = |field| proto::uint(copy, field) != 0;
    let (contents, unpack, create) = (flag(6), flag(7), flag(8));
    let (wildcard, empty_ok) = (flag(9), flag(10));
    // `mode` is an `int32` whose -1 says "as it is".
    let mode = proto::fields(copy).find_map(|(f, v)| match v {
        Value::Int(m) if f == 4 => Some(m as u32),
        _ => None,
    });
    let options = Copy {
        owner: owner(message(copy, 3), nodes)?,
        mode: mode.filter(|&m| m != u32::MAX && m != 0),
        mode_text: proto::string(copy, 15),
        include: strings(copy, 12),
        exclude: strings(copy, 13),
    };
    let source = normalize(&source);
    // Every copy of the Dockerfile frontend allows wildcards: only a source that has one may
    // match nothing.
    let wildcard = wildcard && source.contains(['*', '?', '[']);
    let sources: Vec<String> = if wildcard {
        from.keys()
            .filter(|p| super::glob_match_text(&source, p))
            .cloned()
            .collect()
    } else if lookup(from, &source).is_some() {
        vec![source.clone()]
    } else {
        Vec::new()
    };
    if sources.is_empty() {
        if empty_ok && wildcard {
            return Ok(());
        }
        return Err(format!("\"{source}\": not found"));
    }
    let into = dest_text.ends_with('/') || dest_text.ends_with("/.") || sources.len() > 1;
    let dest = resolve(nodes, &dest_text);
    let is_dir = |nodes: &Nodes, path: &str| {
        path == "/" || nodes.get(path).is_some_and(|n| n.mode & S_IFMT == S_IFDIR)
    };
    for source in sources {
        let at = resolve(from, &source);
        let node = lookup(from, &source).ok_or_else(|| format!("\"{source}\": not found"))?;
        if !create && !is_dir(nodes, parent(&dest)) {
            return Err(format!("{dest}: no such file or directory"));
        }
        let name = source.rsplit('/').next().unwrap_or_default();
        if node.mode & S_IFMT == S_IFDIR {
            // The root of the source has no name to make a folder of.
            let target = if contents || name.is_empty() || !is_dir(nodes, &dest) && !into {
                dest.clone()
            } else {
                join(&dest, name)
            };
            options.folders(nodes, &target);
            if !nodes.contains_key(&target) && target != "/" {
                options.put(nodes, &target, &node)?;
            }
            for (name, n) in below(from, &at) {
                if options.wants(name) {
                    options.put(nodes, &join(&target, name), n)?;
                }
            }
            continue;
        }
        if unpack && node.mode & S_IFMT == S_IFREG && super::is_tar(&node.data) {
            super::extract_tar(nodes, &node.data, &dest, options.owner)?;
            continue;
        }
        let target = if into || is_dir(nodes, &dest) {
            join(&dest, name)
        } else {
            dest.clone()
        };
        options.folders(nodes, &target);
        options.put(nodes, &target, &node)?;
    }
    Ok(())
}
