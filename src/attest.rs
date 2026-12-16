//! Attestations of a build (`--provenance`, `--sbom`): in-toto statements about the image,
//! carried beside it as BuildKit does, in an attestation manifest of its image index.

use crate::{sha256, tar};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const INDEX: &str = "application/vnd.oci.image.index.v1+json";
const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const CONFIG: &str = "application/vnd.oci.image.config.v1+json";
const STATEMENT: &str = "application/vnd.in-toto+json";
const PREDICATE: &str = "in-toto.io/predicate-type";
const KIND: &str = "vnd.docker.reference.type";
pub const SPDX: &str = "https://spdx.dev/Document";
const SLSA_1: &str = "https://slsa.dev/provenance/v1";
const SLSA_02: &str = "https://slsa.dev/provenance/v0.2";
const BUILD_TYPE: &str =
    "https://github.com/moby/buildkit/blob/master/docs/attestations/slsa-definitions.md";
/// The scanner BuildKit uses for `--sbom=true`.
pub const SCANNER: &str = "docker/buildkit-syft-scanner:stable-1";

/// (predicate type, predicate or statement).
pub type Typed = Vec<(String, Value)>;

/// What was asked: each is `None` when its attestation was not.
#[derive(Default, Clone)]
pub struct Wanted {
    pub provenance: Option<Provenance>,
    /// The image of the SBOM generator.
    pub sbom: Option<String>,
}

#[derive(Default, Clone)]
pub struct Provenance {
    /// `mode=max`: the arguments and the Dockerfile too.
    pub max: bool,
    pub builder_id: String,
    pub v02: bool,
}

fn attrs(text: &str) -> BTreeMap<&str, &str> {
    text.split(',')
        .map(|p| p.split_once('=').unwrap_or((p, "")))
        .collect()
}

impl Wanted {
    /// `--provenance`, `--sbom` (their values) and `--attest type=…`.
    pub fn flag(&mut self, flag: &str, value: &str) -> Result<(), String> {
        let (kind, rest) = match flag {
            "--attest" => {
                let kind = attrs(value).get("type").copied();
                let kind = kind.ok_or_else(|| format!("--attest {value}: no type="))?;
                (kind.to_string(), value)
            }
            _ => (flag.trim_start_matches('-').to_string(), value),
        };
        let a = attrs(rest);
        let off = a.contains_key("false") || a.get("disabled") == Some(&"true");
        match kind.as_str() {
            "provenance" => {
                self.provenance = (!off).then(|| Provenance {
                    max: a.get("mode") == Some(&"max"),
                    builder_id: a.get("builder-id").copied().unwrap_or_default().into(),
                    v02: a.get("version") == Some(&"v0.2"),
                });
            }
            "sbom" => {
                let generator = a.get("generator").copied().unwrap_or(SCANNER);
                self.sbom = (!off).then(|| generator.to_string());
            }
            other => return Err(format!("unknown attestation type: {other}")),
        }
        Ok(())
    }
}

/// What the provenance tells about a build.
#[derive(Default)]
pub struct Facts {
    pub dockerfile: String,
    pub source: String,
    pub target: String,
    pub args: Vec<(String, String)>,
    /// The base images: (name, digest without `sha256:`).
    pub materials: Vec<(String, String)>,
    pub started: String,
    pub finished: String,
}

fn package(name: &str) -> String {
    let full = crate::store::name_full(name);
    let (repo, tag) = full.rsplit_once(':').unwrap_or((&full, "latest"));
    format!("pkg:docker/{repo}@{tag}?platform=linux%2Famd64")
}

/// The predicate type and predicate of the provenance.
pub fn provenance(p: &Provenance, f: &Facts) -> (&'static str, Value) {
    let materials: Vec<Value> = f
        .materials
        .iter()
        .map(|(n, d)| json!({"uri": package(n), "digest": {"sha256": d}}))
        .collect();
    let mut request = json!({"frontend": "dockerfile.v0"});
    if !f.target.is_empty() {
        request["args"] = json!({"target": f.target});
    }
    if p.max {
        for (k, v) in &f.args {
            request["args"][format!("build-arg:{k}")] = v.as_str().into();
        }
    }
    let invocation = sha256::hex(format!("{}{}{}", f.started, f.finished, f.dockerfile).as_bytes());
    if p.v02 {
        let mut predicate = json!({
            "builder": {"id": p.builder_id},
            "buildType": "https://mobyproject.org/buildkit@v1",
            "materials": materials,
            "invocation": {
                "configSource": {"entryPoint": f.source},
                "parameters": request,
                "environment": {"platform": "linux/amd64"},
            },
            "metadata": {
                "buildInvocationID": invocation,
                "buildStartedOn": f.started,
                "buildFinishedOn": f.finished,
            },
        });
        if p.max {
            predicate["buildConfig"] = json!({"dockerfile": f.dockerfile});
        }
        return (SLSA_02, predicate);
    }
    let mut definition = json!({
        "buildType": BUILD_TYPE,
        "externalParameters": {"configSource": {"path": f.source}, "request": request},
        "internalParameters": {"builderPlatform": "linux/amd64"},
        "resolvedDependencies": materials,
    });
    if p.max {
        definition["internalParameters"]["buildConfig"] = json!({"dockerfile": f.dockerfile});
    }
    let predicate = json!({
        "buildDefinition": definition,
        "runDetails": {
            "builder": {"id": p.builder_id},
            "metadata": {
                "invocationId": invocation,
                "startedOn": f.started,
                "finishedOn": f.finished,
            },
        },
    });
    (SLSA_1, predicate)
}

fn files_of(image: &[u8]) -> Result<Vec<tar::Item>, String> {
    tar::read(image).map_err(|e| format!("not an image ({e})"))
}

fn parse(data: &[u8]) -> Result<Value, String> {
    serde_json::from_slice(data).map_err(|e| format!("attestation: {e}"))
}

/// Puts the image tar's files together again, with `blobs` added and this `index.json`.
fn repack(items: Vec<tar::Item>, blobs: &[Vec<u8>], index: &Value) -> Vec<u8> {
    let mut out = tar::Writer::default();
    let mut names = std::collections::BTreeSet::new();
    let mut put = |out: &mut tar::Writer, path: String, data: Vec<u8>| {
        if names.insert(path.clone()) {
            out.write(&tar::Item {
                path,
                kind: tar::FILE,
                mode: 0o644,
                data,
                ..tar::Item::default()
            });
        }
    };
    for i in items {
        if i.path.trim_start_matches("./") != "index.json" && i.kind == tar::FILE {
            put(&mut out, i.path, i.data);
        }
    }
    for b in blobs {
        put(
            &mut out,
            format!("blobs/sha256/{}", sha256::hex(b)),
            b.clone(),
        );
    }
    put(
        &mut out,
        "index.json".into(),
        index.to_string().into_bytes(),
    );
    out.close()
}

fn descriptor(kind: &str, data: &[u8]) -> Value {
    json!({"mediaType": kind, "digest": format!("sha256:{}", sha256::hex(data)), "size": data.len()})
}

/// The image with these (predicate type, predicate) attached, and the statements made of them.
/// `name` is what the statements say they are about.
pub fn attach(
    image: &[u8],
    predicates: &[(String, Value)],
    name: Option<&str>,
) -> Result<(Vec<u8>, Typed), String> {
    let items = files_of(image)?;
    let index = items
        .iter()
        .find(|i| i.path.trim_start_matches("./") == "index.json")
        .ok_or("the image has no index.json")?;
    let mut index = parse(&index.data)?;
    let mut entry = index["manifests"][0].clone();
    let digest = entry["digest"].as_str().unwrap_or_default().to_string();
    let subject = json!([{
        "name": name.map_or_else(|| "_".to_string(), package),
        "digest": {"sha256": digest.trim_start_matches("sha256:")},
    }]);
    let statements: Vec<(String, Value)> = predicates
        .iter()
        .map(|(kind, predicate)| {
            let statement = json!({
                "_type": "https://in-toto.io/Statement/v1",
                "predicateType": kind,
                "subject": subject,
                "predicate": predicate,
            });
            (kind.clone(), statement)
        })
        .collect();
    let mut blobs = Vec::new();
    let mut layers = Vec::new();
    let mut diffs = Vec::new();
    for (kind, statement) in &statements {
        let data = statement.to_string().into_bytes();
        let mut d = descriptor(STATEMENT, &data);
        diffs.push(d["digest"].clone());
        d["annotations"] = json!({PREDICATE: kind});
        layers.push(d);
        blobs.push(data);
    }
    let config = json!({
        "architecture": "unknown",
        "os": "unknown",
        "config": {},
        "rootfs": {"type": "layers", "diff_ids": diffs},
    })
    .to_string()
    .into_bytes();
    let manifest = json!({
        "schemaVersion": 2,
        "mediaType": MANIFEST,
        "config": descriptor(CONFIG, &config),
        "layers": layers,
    })
    .to_string()
    .into_bytes();
    let mut about = descriptor(MANIFEST, &manifest);
    about["annotations"] =
        json!({KIND: "attestation-manifest", "vnd.docker.reference.digest": digest});
    about["platform"] = json!({"architecture": "unknown", "os": "unknown"});
    entry["platform"] = json!({"architecture": "amd64", "os": "linux"});
    let list = json!({"schemaVersion": 2, "mediaType": INDEX, "manifests": [entry, about]})
        .to_string()
        .into_bytes();
    index["manifests"] = json!([descriptor(INDEX, &list)]);
    blobs.extend([config, manifest, list]);
    Ok((repack(items, &blobs, &index), statements))
}

/// The statements an image carries.
pub fn statements(image: &[u8]) -> Result<Vec<(String, Value)>, String> {
    let items = files_of(image)?;
    let files: BTreeMap<&str, &[u8]> = items
        .iter()
        .map(|i| (i.path.trim_start_matches("./"), i.data.as_slice()))
        .collect();
    let blob = |d: &Value| {
        let hex = d["digest"].as_str().unwrap_or_default();
        let path = format!("blobs/sha256/{}", hex.trim_start_matches("sha256:"));
        files.get(path.as_str()).copied()
    };
    let index = parse(files.get("index.json").ok_or("no index.json")?)?;
    let Some(list) = blob(&index["manifests"][0]) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for m in parse(list)?["manifests"].as_array().into_iter().flatten() {
        if m["annotations"][KIND] != "attestation-manifest" {
            continue;
        }
        let manifest = parse(blob(m).ok_or("attestation manifest missing")?)?;
        for l in manifest["layers"].as_array().into_iter().flatten() {
            let kind = l["annotations"][PREDICATE].as_str().unwrap_or_default();
            let statement = parse(blob(l).ok_or("statement missing")?)?;
            out.push((kind.to_string(), statement));
        }
    }
    Ok(out)
}

/// The name BuildKit gives each statement's file in a `local` or `tar` output.
pub fn file_name(kind: &str, nth: usize) -> String {
    let base = match kind {
        SPDX => "sbom.spdx",
        SLSA_1 | SLSA_02 => "provenance",
        _ => "attestation",
    };
    match nth {
        0 => format!("{base}.json"),
        n => format!("{base}-{n}.json"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_say_which_attestations() {
        let mut w = Wanted::default();
        w.flag("--provenance", "mode=max").expect("flag");
        w.flag("--sbom", "true").expect("flag");
        assert!(w.provenance.as_ref().is_some_and(|p| p.max));
        assert_eq!(w.sbom.as_deref(), Some(SCANNER));
        w.flag("--provenance", "false").expect("flag");
        w.flag("--attest", "type=sbom,generator=me").expect("flag");
        assert!(w.provenance.is_none());
        assert_eq!(w.sbom.as_deref(), Some("me"));
    }

    #[test]
    fn an_attached_statement_is_read_back() {
        let image = crate::image::pack_layers(&[b""], &Default::default(), Some("a:b"));
        let predicates = [(SPDX.to_string(), json!({"name": "x"}))];
        let (with, _) = attach(&image, &predicates, Some("a:b")).expect("attach");
        let read = statements(&with).expect("read");
        assert_eq!(read[0].1["predicate"]["name"], "x");
        // The image reads as before.
        assert_eq!(
            crate::image::blobs(&with).expect("blobs").0,
            crate::image::blobs(&image).expect("blobs").0
        );
    }
}
