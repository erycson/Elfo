//! BuildKit's cache records: the keys of a build ([`Graph`]), a cache it wrote
//! (`application/vnd.buildkit.cacheconfig.v0`, or `moby.buildkit.cache.v0` in an image) matched
//! against them as its solver does, and the same written for it to read.

use super::actions::{Service, buildkit_version};
use super::buildkit::{digest, root_key};
use super::{cloud, remote};
use crate::{image, registry};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

const CONFIG: &str = "application/vnd.buildkit.cacheconfig.v0";
const LAYER: &str = "application/vnd.oci.image.layer.v1.tar+gzip";
/// The field of an image's config where BuildKit keeps its inline cache.
const INLINE: &str = "moby.buildkit.cache.v0";
const DIFF_ID: &str = "containerd.io/uncompressed";
const CREATED: &str = "buildkit/createdat";

/// The layers of a result, the lowest first, uncompressed.
pub type Chain = Vec<Arc<Vec<u8>>>;

/// A cache key: its digest and, for each input, the keys it may come from.
struct Key {
    digest: String,
    inputs: Vec<Vec<(String, usize)>>,
}

/// The keys of one build and what its steps made.
#[derive(Default)]
pub struct Graph {
    keys: Vec<Key>,
    contents: HashMap<String, usize>,
    results: HashMap<usize, (Chain, u64)>,
}

impl Graph {
    pub fn key(&mut self, digest: String, inputs: usize) -> usize {
        self.keys.push(Key {
            digest,
            inputs: vec![Vec::new(); inputs],
        });
        self.keys.len() - 1
    }

    pub fn link(&mut self, key: usize, input: usize, selector: &str, to: usize) {
        let slot = &mut self.keys[key].inputs[input];
        if !slot.iter().any(|(s, k)| *k == to && s == selector) {
            slot.push((selector.to_string(), to));
        }
    }

    /// The key of files of content `of`.
    pub fn content(&mut self, of: &str) -> usize {
        if let Some(&key) = self.contents.get(of) {
            return key;
        }
        let key = self.key(root_key(of, -1), 0);
        self.contents.insert(of.to_string(), key);
        key
    }

    pub fn result(&mut self, key: usize, chain: Chain, time: u64) {
        self.results.insert(key, (chain, time));
    }
}

struct Record {
    digest: String,
    inputs: Vec<Vec<(String, usize)>>,
    /// When it was made and the last layer of the chain.
    results: Vec<(String, usize)>,
}

struct Layer {
    blob: String,
    /// The one below.
    parent: Option<usize>,
}

/// Reads a blob of an imported cache by its digest.
type Fetch = Box<dyn FnMut(&str) -> Result<Vec<u8>, String>>;

/// A cache of BuildKit's.
pub struct Import {
    records: Vec<Record>,
    by_digest: HashMap<String, Vec<usize>>,
    layers: Vec<Layer>,
    fetch: Fetch,
    loaded: HashMap<usize, Arc<Vec<u8>>>,
}

impl Import {
    fn new(records: &Value, layers: Vec<Layer>, fetch: Fetch) -> Import {
        let index = |v: &Value| v.as_u64().map(|n| n as usize);
        let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
        let records: Vec<Record> = list(records)
            .iter()
            .map(|r| Record {
                digest: r["digest"].as_str().unwrap_or_default().to_string(),
                inputs: list(&r["inputs"])
                    .iter()
                    .map(|slot| {
                        list(slot)
                            .iter()
                            .filter_map(|i| {
                                let selector = i["selector"].as_str().unwrap_or_default();
                                Some((selector.to_string(), index(&i["link"])?))
                            })
                            .collect()
                    })
                    .collect(),
                results: list(&r["layers"])
                    .iter()
                    .filter_map(|l| {
                        let created = l["createdAt"].as_str().unwrap_or_default();
                        Some((created.to_string(), index(&l["layer"])?))
                    })
                    .collect(),
            })
            .collect();
        let mut by_digest: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, r) in records.iter().enumerate() {
            by_digest.entry(r.digest.clone()).or_default().push(i);
        }
        Import {
            records,
            by_digest,
            layers,
            fetch,
            loaded: HashMap::new(),
        }
    }

    /// The records that stand for `key`: of its digest, with every input reached through a key
    /// it may come from, under the same selector.
    fn matching<'m>(
        &self,
        graph: &Graph,
        key: usize,
        memo: &'m mut HashMap<usize, BTreeSet<usize>>,
    ) -> &'m BTreeSet<usize> {
        if !memo.contains_key(&key) {
            let wanted = &graph.keys[key];
            let mut links = Vec::new();
            for slot in &wanted.inputs {
                let mut found = BTreeSet::new();
                for (selector, from) in slot {
                    for &record in self.matching(graph, *from, memo) {
                        found.insert((selector.as_str(), record));
                    }
                }
                links.push(found);
            }
            let found = self
                .by_digest
                .get(&wanted.digest)
                .into_iter()
                .flatten()
                .copied()
                .filter(|&r| {
                    let inputs = &self.records[r].inputs;
                    inputs.len() == links.len()
                        && inputs.iter().zip(&links).all(|(slot, have)| {
                            slot.iter()
                                .any(|(s, link)| have.contains(&(s.as_str(), *link)))
                        })
                })
                .collect();
            memo.insert(key, found);
        }
        &memo[&key]
    }

    fn layer(&mut self, at: usize) -> Result<Arc<Vec<u8>>, String> {
        if let Some(layer) = self.loaded.get(&at) {
            return Ok(layer.clone());
        }
        let blob = self.layers[at].blob.clone();
        let data = (self.fetch)(&blob)?;
        if digest(&data) != blob {
            return Err(format!("cache: blob {blob} arrived corrupted"));
        }
        let layer = Arc::new(image::decompress(&data)?.to_vec());
        self.loaded.insert(at, layer.clone());
        Ok(layer)
    }

    /// The layers and the time of the newest result of the records that match `key`.
    fn find(&mut self, graph: &Graph, key: usize) -> Option<(Chain, String)> {
        let mut memo = HashMap::new();
        let (created, top) = self
            .matching(graph, key, &mut memo)
            .iter()
            .flat_map(|&r| self.records[r].results.iter().cloned())
            .max()?;
        let mut chain = Vec::new();
        let mut at = Some(top);
        while let Some(i) = at {
            // A chain longer than the cache has layers goes round.
            if i >= self.layers.len() || chain.len() > self.layers.len() {
                return None;
            }
            chain.push(i);
            at = self.layers[i].parent;
        }
        let mut layers = Vec::new();
        for i in chain.into_iter().rev() {
            match self.layer(i) {
                Ok(layer) => layers.push(layer),
                Err(e) => {
                    eprintln!("[loader] warning: {e}");
                    return None;
                }
            }
        }
        Some((layers, created))
    }
}

/// The BuildKit side of the cache of one build.
#[derive(Default)]
pub struct Session {
    pub imports: Vec<Import>,
    pub graph: Graph,
    /// The key of the image built.
    pub target: Option<usize>,
}

impl Session {
    /// What a cache has for `key`: the layers of the result and when it was made.
    pub fn find(&mut self, key: usize) -> Option<(Chain, u64)> {
        let graph = &self.graph;
        self.imports.iter_mut().find_map(|import| {
            let (layers, created) = import.find(graph, key)?;
            let time = crate::images::parse_time(&created).unwrap_or_else(crate::containers::now);
            Some((layers, time))
        })
    }

    /// The records of the keys reached from `roots`, each with the layers `place` gives its
    /// result. A key with an input of no key is not exported.
    fn records(
        &self,
        roots: &[usize],
        place: &mut dyn FnMut(&Chain, u64) -> Option<usize>,
    ) -> Vec<Value> {
        fn visit(
            session: &Session,
            key: usize,
            seen: &mut HashMap<usize, Option<usize>>,
            out: &mut Vec<Value>,
            place: &mut dyn FnMut(&Chain, u64) -> Option<usize>,
        ) -> Option<usize> {
            if let Some(&at) = seen.get(&key) {
                return at;
            }
            let wanted = &session.graph.keys[key];
            let mut inputs = Vec::new();
            for slot in &wanted.inputs {
                let mut links = Vec::new();
                for (selector, from) in slot {
                    if let Some(link) = visit(session, *from, seen, out, place) {
                        links.push(if selector.is_empty() {
                            json!({"link": link})
                        } else {
                            json!({"selector": selector, "link": link})
                        });
                    }
                }
                inputs.push(links);
            }
            let whole = inputs.iter().all(|links| !links.is_empty());
            let at = whole.then(|| {
                let mut record = Map::new();
                if let Some((chain, time)) = session.graph.results.get(&key)
                    && !chain.is_empty()
                    && let Some(layer) = place(chain, *time)
                {
                    let created = crate::engine::iso8601(*time);
                    let result = json!([{"layer": layer, "createdAt": created}]);
                    record.insert("layers".into(), result);
                }
                record.insert("digest".into(), wanted.digest.clone().into());
                if !inputs.is_empty() {
                    record.insert("inputs".into(), json!(inputs));
                }
                out.push(Value::Object(record));
                out.len() - 1
            });
            seen.insert(key, at);
            at
        }
        let mut seen = HashMap::new();
        let mut out = Vec::new();
        for &root in roots {
            visit(self, root, &mut seen, &mut out, place);
        }
        out
    }

    fn target_chain(&self) -> Chain {
        self.target
            .and_then(|k| self.graph.results.get(&k))
            .map(|(chain, _)| chain.clone())
            .unwrap_or_default()
    }

    /// The records and layers of a cache: `mode=max` has every step, `min` those whose layers
    /// are in the image.
    fn pack(&self, all: bool) -> Result<Packed, String> {
        let mut roots: Vec<usize> = self.target.into_iter().collect();
        if all {
            let mut others: Vec<usize> = self.graph.results.keys().copied().collect();
            others.sort_unstable();
            roots.extend(others);
        }
        let image: Vec<String> = self.target_chain().iter().map(|l| digest(l)).collect();
        let mut packed = Packed::default();
        let mut failed = None;
        let mut at: HashMap<(Option<usize>, String), usize> = HashMap::new();
        let mut zipped: HashMap<String, String> = HashMap::new();
        let records = self.records(&roots, &mut |chain, time| {
            let diffs: Vec<String> = chain.iter().map(|l| digest(l)).collect();
            if !all && !image.starts_with(&diffs) {
                return None;
            }
            let mut parent = None;
            for (layer, diff) in chain.iter().zip(diffs) {
                let blob = match zipped.get(&diff) {
                    Some(blob) => blob.clone(),
                    None => {
                        let data = remote::gzip(layer).map_err(|e| failed = Some(e)).ok()?;
                        let blob = digest(&data);
                        packed.blobs.push((blob.clone(), data));
                        zipped.insert(diff.clone(), blob.clone());
                        blob
                    }
                };
                let next = *at.entry((parent, diff.clone())).or_insert_with(|| {
                    let size = packed.blobs.iter().find(|b| b.0 == blob);
                    packed.layers.push(PackedLayer {
                        size: size.map_or(0, |b| b.1.len()),
                        blob: blob.clone(),
                        parent,
                        diff: diff.clone(),
                        created: crate::engine::iso8601(time),
                    });
                    packed.layers.len() - 1
                });
                parent = Some(next);
            }
            parent
        });
        packed.records = records;
        match failed {
            Some(e) => Err(e),
            None => Ok(packed),
        }
    }

    /// `"moby.buildkit.cache.v0":"…"` for the config of the image of layers `image`.
    pub fn inline_field(&self, image: &[&[u8]]) -> String {
        let image: Vec<String> = image.iter().map(|l| digest(l)).collect();
        let roots: Vec<usize> = self.target.into_iter().collect();
        let records = self.records(&roots, &mut |chain, _| {
            let diffs: Vec<String> = chain.iter().map(|l| digest(l)).collect();
            image.starts_with(&diffs).then(|| diffs.len() - 1)
        });
        let text = Value::Array(records).to_string();
        format!(
            "\"{INLINE}\":\"{}\"",
            crate::registry::base64(text.as_bytes())
        )
    }

    /// Writes the cache where `spec` says; `false` when its kind is not one BuildKit's format
    /// is written to here.
    pub fn export(&self, spec: &remote::Spec) -> Result<bool, String> {
        match spec.kind.as_str() {
            "registry" => {
                let packed = self.pack(spec.all_steps())?;
                let mut to = registry::Repository::open(spec.reference()?, "pull,push")?;
                let (manifest, config) = packed.manifest();
                for (digest, data) in packed.blobs.iter().chain([&config]) {
                    to.upload(digest, data)?;
                }
                to.put_manifest(remote::MANIFEST, &manifest)?;
            }
            "local" => {
                let folder = spec.folder(["dest", "destination"])?;
                let packed = self.pack(spec.all_steps())?;
                let tag = Some(spec.get("tag"))
                    .filter(|t| !t.is_empty())
                    .unwrap_or("latest");
                let (manifest, config) = packed.manifest();
                let mut blobs = packed.blobs;
                blobs.push(config);
                remote::write_layout(folder, tag, &manifest, &blobs)?;
            }
            "s3" | "azblob" => {
                let Some(store) = cloud::open(spec) else {
                    return Ok(false);
                };
                let store = store?;
                let packed = self.pack(spec.all_steps())?;
                for (digest, data) in &packed.blobs {
                    let at = format!("blobs/{digest}");
                    if !store.has(&at)? {
                        store.put(&at, data)?;
                    }
                }
                store.put(&store.manifest(), &packed.config(true))?;
            }
            "gha" => {
                let service = Service::open(spec, buildkit_version())?;
                let packed = self.pack(spec.all_steps())?;
                for (digest, data) in &packed.blobs {
                    let key = blob_key(digest);
                    if service.find(&[&key])?.is_none() {
                        service.save(&key, data)?;
                    }
                }
                let scopes = service.scopes()?;
                let writable = scopes.iter().rev().find(|s| s.1);
                let scope = writable.map_or("", |s| s.0.as_str());
                service.save_newest(&index_key(spec, scope), &packed.config(true))?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

struct PackedLayer {
    blob: String,
    parent: Option<usize>,
    diff: String,
    size: usize,
    created: String,
}

#[derive(Default)]
struct Packed {
    records: Vec<Value>,
    layers: Vec<PackedLayer>,
    blobs: remote::Blobs,
}

impl Packed {
    /// The cache config; the object stores keep what describes each layer in it.
    fn config(&self, annotated: bool) -> Vec<u8> {
        let layers: Vec<Value> = self
            .layers
            .iter()
            .map(|l| {
                let mut layer = json!({"blob": l.blob});
                // Go leaves out a zero; "no parent" is -1.
                match l.parent {
                    Some(0) => {}
                    Some(p) => layer["parent"] = p.into(),
                    None => layer["parent"] = (-1).into(),
                }
                if annotated {
                    layer["annotations"] = json!({
                        "mediaType": LAYER,
                        "diffID": l.diff,
                        "size": l.size,
                        "createdAt": l.created,
                    });
                }
                layer
            })
            .collect();
        json!({"layers": layers, "records": self.records})
            .to_string()
            .into_bytes()
    }

    /// The image manifest of the registry and of a folder, and its config blob.
    fn manifest(&self) -> (Vec<u8>, (String, Vec<u8>)) {
        let config = self.config(false);
        let of = digest(&config);
        let layers: Vec<Value> = self
            .blobs
            .iter()
            .filter_map(|(blob, data)| {
                let l = self.layers.iter().find(|l| l.blob == *blob)?;
                Some(json!({
                    "mediaType": LAYER,
                    "digest": blob,
                    "size": data.len(),
                    "annotations": {CREATED: l.created, DIFF_ID: l.diff},
                }))
            })
            .collect();
        let manifest = json!({
            "schemaVersion": 2,
            "mediaType": remote::MANIFEST,
            "config": {"mediaType": CONFIG, "digest": of, "size": config.len()},
            "layers": layers,
        });
        (manifest.to_string().into_bytes(), (of, config))
    }
}

fn parse(data: &[u8]) -> Result<Value, String> {
    serde_json::from_slice(data).map_err(|e| format!("cache: {e}"))
}

/// The cache config `config`, its blobs read by `fetch`.
fn of_config(config: &Value, fetch: Fetch) -> Import {
    let layers = config["layers"].as_array().cloned().unwrap_or_default();
    let layers = layers
        .iter()
        .map(|l| Layer {
            blob: l["blob"].as_str().unwrap_or_default().to_string(),
            parent: match l["parent"].as_i64() {
                None => Some(0),
                Some(p) => usize::try_from(p).ok(),
            },
        })
        .collect();
    Import::new(&config["records"], layers, fetch)
}

/// The descriptor of the cache config in a manifest or index BuildKit wrote.
fn config_of(manifest: &Value) -> Option<String> {
    let listed = manifest["manifests"].as_array().into_iter().flatten();
    [&manifest["config"]]
        .into_iter()
        .chain(listed)
        .find(|d| d["mediaType"] == CONFIG)
        .and_then(|d| d["digest"].as_str().map(str::to_string))
}

/// The inline cache of the image of `manifest`, if it has one.
fn inline(manifest: &Value, mut fetch: Fetch) -> Result<Option<Import>, String> {
    let Some(config) = manifest["config"]["digest"].as_str() else {
        return Ok(None);
    };
    let config = parse(&fetch(config)?)?;
    let Some(field) = config[INLINE].as_str() else {
        return Ok(None);
    };
    let text = crate::registry::unbase64(field).ok_or("inline cache: not base64")?;
    let layers = manifest["layers"].as_array().cloned().unwrap_or_default();
    let layers = layers
        .iter()
        .enumerate()
        .map(|(i, l)| Layer {
            blob: l["digest"].as_str().unwrap_or_default().to_string(),
            parent: i.checked_sub(1),
        })
        .collect();
    Ok(Some(Import::new(&parse(&text)?, layers, fetch)))
}

fn of_manifest(data: &[u8], mut fetch: Fetch) -> Result<Option<Import>, String> {
    match config_of(&parse(data)?) {
        Some(config) => {
            let config = parse(&fetch(&config)?)?;
            Ok(Some(of_config(&config, fetch)))
        }
        None => Ok(None),
    }
}

/// The key BuildKit writes a layer under in the GitHub Actions cache.
fn blob_key(digest: &str) -> String {
    format!("buildkit-blob-1-{digest}")
}

/// The key of the index of the cache `scope=` names, written by a job of the branch `branch`.
fn index_key(spec: &remote::Spec, branch: &str) -> String {
    let scope = Some(spec.get("scope"))
        .filter(|s| !s.is_empty())
        .unwrap_or("buildkit");
    let branch = digest(branch.as_bytes());
    format!("index-{scope}-1-{}", &branch[7..15])
}

/// BuildKit's caches in the GitHub Actions cache: one for each scope of the token.
fn import_actions(spec: &remote::Spec) -> Result<Vec<Import>, String> {
    let service = Arc::new(Service::open(spec, buildkit_version())?);
    let mut found = Vec::new();
    for (scope, _) in service.scopes()? {
        let Some((_, url)) = service.find(&[&index_key(spec, &scope)])? else {
            continue;
        };
        let Some(data) = service.download(&url)? else {
            continue;
        };
        let from = service.clone();
        let fetch: Fetch = Box::new(move |d| {
            from.get(&blob_key(d))?
                .ok_or_else(|| format!("cache: blob {d} is gone"))
        });
        found.push(of_config(&parse(&data)?, fetch));
    }
    Ok(found)
}

/// The BuildKit caches `spec` names; none when what is there is not one.
pub fn import(spec: &remote::Spec) -> Result<Vec<Import>, String> {
    if spec.kind == "gha" {
        return import_actions(spec);
    }
    import_one(spec).map(|i| i.into_iter().collect())
}

fn import_one(spec: &remote::Spec) -> Result<Option<Import>, String> {
    match spec.kind.as_str() {
        "registry" => {
            let mut from = registry::Repository::open(spec.reference()?, "pull")?;
            let Some(data) = from.tagged()? else {
                return Ok(None);
            };
            let found = config_of(&parse(&data)?).is_some();
            // An image with `inline` cache: the one of this platform.
            let image = if found { None } else { Some(from.manifest()?) };
            let fetch: Fetch = Box::new(move |d| from.blob(d));
            match image {
                Some(manifest) => inline(&manifest, fetch),
                None => of_manifest(&data, fetch),
            }
        }
        "local" => {
            let folder = spec.folder(["src", "source"])?.to_path_buf();
            let tag = Some(spec.get("tag"))
                .filter(|t| !t.is_empty())
                .unwrap_or("latest");
            let data = match spec.get("digest") {
                "" => remote::tagged(&folder, tag)?,
                digest => std::fs::read(remote::blob_file(&folder, digest)?).ok(),
            };
            let Some(data) = data else {
                return Ok(None);
            };
            let fetch: Fetch = Box::new(move |d| {
                let file = remote::blob_file(&folder, d)?;
                std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))
            });
            of_manifest(&data, fetch)
        }
        "s3" | "azblob" => {
            let Some(store) = cloud::open(spec) else {
                return Ok(None);
            };
            let store = store?;
            let Some(data) = store.get(&store.manifest())? else {
                return Ok(None);
            };
            let config = parse(&data)?;
            if !config["records"].is_array() {
                return Ok(None);
            }
            let fetch: Fetch = Box::new(move |d| {
                store
                    .get(&format!("blobs/{d}"))?
                    .ok_or_else(|| format!("cache: blob {d} is gone"))
            });
            Ok(Some(of_config(&config, fetch)))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn built(command: &str) -> Session {
        let mut s = Session::default();
        let base = s.graph.key(digest(b"base"), 0);
        let run = s.graph.key(digest(command.as_bytes()), 1);
        s.graph.link(run, 0, "sel", base);
        s.graph.result(run, vec![Arc::new(command.into())], 1);
        s.target = Some(run);
        s
    }

    fn read_back(s: &Session) -> Import {
        let packed = s.pack(true).expect("pack");
        let blobs = packed.blobs.clone();
        let config = parse(&packed.config(false)).expect("json");
        of_config(
            &config,
            Box::new(move |d| {
                Ok(blobs
                    .iter()
                    .find(|b| b.0 == d)
                    .map(|b| b.1.clone())
                    .expect("blob"))
            }),
        )
    }

    #[test]
    fn a_key_is_found_only_through_its_inputs() {
        let mut cache = read_back(&built("one"));
        let same = built("one");
        let (layers, _) = cache.find(&same.graph, same.target.unwrap()).expect("hit");
        assert_eq!(*layers[0], b"one");
        let other = built("two");
        assert!(cache.find(&other.graph, other.target.unwrap()).is_none());
        // The same step on another selector of the input is another key.
        let mut moved = Session::default();
        let base = moved.graph.key(digest(b"base"), 0);
        let run = moved.graph.key(digest(b"one"), 1);
        moved.graph.link(run, 0, "other", base);
        assert!(cache.find(&moved.graph, run).is_none());
    }
}
