//! A solve: the client's frontend asks for the Dockerfile to be built (`LLBBridge/Solve`), hands
//! back a result (`LLBBridge/Return`), and `Control/Solve` exports it where the client wants.
//! The build itself is `elfo build`, run with its progress on stdout.

use super::ARRIVAL;
use super::records;
use super::session::Session;
use super::{Build, Vertex, build_of, reply, session_of, worker};
use crate::api::grpc::{self, Call};
use crate::api::net::{Listener, Reader};
use crate::api::proto::{self, Writer};
use crate::build_cache::remote::{self, Spec};
use crate::dockerfile::{gateway, lint};
use crate::job::Job;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// An image a solve made, in a scratch folder that goes away with it.
pub struct Built {
    dir: Scratch,
    names: Vec<String>,
    /// The descriptor of the cache put in the client's folder, which it writes in its index.
    cache_manifest: Option<String>,
}

impl Built {
    fn image(&self) -> PathBuf {
        self.dir.0.join("image.tar")
    }
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn number() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    NEXT.fetch_add(1, Relaxed)
}

/// What the frontend may count on.
pub fn pong() -> Writer {
    const FRONTEND: &[&str] = &[
        "solve.base",
        "solve.inlinereturn",
        "resolveimage",
        "resolveimage.resolvemode",
        "readfile",
        "return",
        "returnmap",
        "readdir",
        "statfile",
        "cache.importmultiple",
        "proto.refarray",
        "reference.output",
        "frontend.inputs",
        "gateway.solve.metadata",
        "frontend.caps",
        "gateway.solve.evaluate",
        "gateway.warnings",
        "frontend.sourcepolicy",
        "gateway.exec.secretenv",
        "gateway.exec.validexitcode",
    ];
    const LLB: &[&str] = &[
        "source.image",
        "source.image.resolvemode",
        "source.image.layerlimit",
        "source.local",
        "source.local.unique",
        "source.local.sessionid",
        "source.local.includepatterns",
        "source.local.followpaths",
        "source.local.excludepatterns",
        "source.local.sharedkeyhint",
        "source.local.differ",
        "source.git",
        "source.git.keepgitdir",
        "source.git.fullurl",
        "source.git.httpauth",
        "source.git.knownsshhosts",
        "source.git.mountsshsock",
        "source.git.subdir",
        "source.git.checksum",
        "source.git.skipsubmodules",
        "source.http",
        "source.http.checksum",
        "source.http.perm",
        // Misspelled in BuildKit itself.
        "soruce.http.uidgid",
        "source.ocilayout",
        "file.base",
        "file.rm.wildcard",
        "file.copy.modestring",
        "file.copy.includeexcludepatterns",
        "file.symlink.create",
        "exec.meta.base",
        "exec.meta.cgroup.parent",
        "exec.meta.cdi",
        "exec.meta.network",
        "exec.meta.proxyenv",
        "exec.meta.security",
        "exec.meta.setsdefaultpath",
        "exec.meta.ulimit",
        "exec.meta.removemountstubs.recursive",
        "exec.mount.bind",
        "exec.mount.bind.readwrite-nooutput",
        "exec.mount.cache",
        "exec.mount.cache.sharing",
        "exec.mount.selector",
        "exec.mount.tmpfs",
        "exec.mount.tmpfs.size",
        "exec.mount.secret",
        "exec.mount.ssh",
        "exec.secretenv",
        "exec.validexitcode",
        "constraints",
        "platform",
        "meta.ignorecache",
        "meta.description",
        "meta.exportcache",
        "mergeop",
        "diffop",
        "exporter.image.annotations",
        "exporter.image.attestations",
        "exporter.sourcedateepoch",
    ];
    let cap = |name: &str| {
        let mut c = Writer::new();
        c.string(1, name).uint(2, 1);
        c
    };
    let mut r = Writer::new();
    for c in FRONTEND {
        r.message(1, &cap(c));
    }
    for c in LLB {
        r.message(2, &cap(c));
    }
    r.message(3, &worker());
    r
}

/// The options of one solve: `filename`, `target`, `build-arg:K` and so on.
type Attrs = BTreeMap<String, String>;

#[derive(Clone, Default)]
pub struct Cache {
    imports: Vec<String>,
    exports: Vec<String>,
}

/// `CacheOptionsEntry` as the `--cache-from` / `--cache-to` text.
fn cache_entry(data: &[u8]) -> String {
    let mut out = format!("type={}", proto::string(data, 1));
    for (k, v) in proto::map(data, 2) {
        out.push_str(&format!(",{k}={v}"));
    }
    out
}

/// `LLBBridge/Solve`: builds, and answers with a reference to the result.
pub fn frontend(call: Call, id: &str, request: &[u8]) -> io::Result<()> {
    let build = build_of(id);
    let attrs: Attrs = proto::map(request, 3).into_iter().collect();
    let imports: Vec<String> = proto::all(request, 12).map(cache_entry).collect();
    if let Some(wanted) = attrs.get("requestid") {
        return match ask(&build, &attrs, wanted) {
            Ok(answer) => {
                let status = answer.status.to_string();
                let mut result = Writer::new();
                for (key, value) in [
                    ("result.json", answer.json.to_string()),
                    ("result.txt", answer.text),
                    ("result.statuscode", status),
                    ("version", "1.0.0".to_string()),
                ] {
                    result.entry(10, key, value.as_bytes());
                }
                let mut response = Writer::new();
                response.message(3, &result);
                reply(call, &response)
            }
            Err(e) => call.end(grpc::UNKNOWN, &e),
        };
    }
    match dockerfile(&build, &attrs, &imports, &[]) {
        Ok(built) => {
            let reference = format!("elfo-{}", number());
            let config = config_of(&built.image()).unwrap_or_default();
            build.update(|s| s.results.insert(reference.clone(), built));
            let mut r = Writer::new();
            r.string(1, &reference);
            let mut result = Writer::new();
            result
                .message(3, &r)
                .entry(10, "containerimage.config", &config);
            let mut response = Writer::new();
            response.message(3, &result);
            reply(call, &response)
        }
        Err(e) => refuse(call, &build, &e),
    }
}

/// Ends a solve that failed, saying where in the Dockerfile when that is known.
fn refuse(call: Call, build: &Build, message: &str) -> io::Result<()> {
    let details = build.update(|s| s.source.clone()).map(|source| {
        let mut any = Writer::new();
        any.string(1, "github.com/moby/buildkit/errdefs.Source+json")
            .bytes(2, &source);
        let mut status = Writer::new();
        status.uint(1, u64::from(grpc::UNKNOWN)).string(2, message);
        status.message(3, &any);
        status.0
    });
    call.end_with(grpc::UNKNOWN, message, details.as_deref())
}

/// `errdefs.Source` of the event a build tells where it failed with. It travels as the JSON of
/// the Go structure, as its type URL says.
fn source_of(event: &Value) -> Vec<u8> {
    serde_json::json!({
        "info": {"filename": event["file"], "data": event["data"], "language": "Dockerfile"},
        "ranges": [{"start": {"line": event["start"]}, "end": {"line": event["end"]}}],
    })
    .to_string()
    .into_bytes()
}

fn config_of(image: &Path) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(image).map_err(|e| e.to_string())?;
    Ok(crate::image::blobs(&bytes)?.0)
}

/// `docker build --check` and `--call`: an answer about the Dockerfile, without a build.
fn ask(build: &Arc<Build>, attrs: &Attrs, wanted: &str) -> Result<lint::Answer, String> {
    let dir = scratch_dir()?;
    let file = attrs.get("filename").map_or("Dockerfile", String::as_str);
    let text = match attrs.get("context").filter(|url| is_remote(url)) {
        Some(url) => {
            let (folder, temporary) = crate::builder::context_dir(url)?;
            let text = std::fs::read_to_string(folder.join(file))
                .map_err(|e| format!("failed to read dockerfile: {file}: {e}"));
            if let Some(t) = temporary {
                let _ = std::fs::remove_dir_all(t);
            }
            text?
        }
        None => {
            let session = build.session()?;
            definition(build, &session, file, &dir.0.join("definition"))?
        }
    };
    lint::call(
        wanted,
        &text,
        file,
        &build_args(attrs),
        attrs.get("target").map(String::as_str),
        &|name| crate::builder::base_env(name, true),
    )
}

fn build_args(attrs: &Attrs) -> Vec<(String, String)> {
    attrs
        .iter()
        .filter_map(|(k, v)| Some((k.strip_prefix("build-arg:")?.to_string(), v.clone())))
        .collect()
}

/// The checks of a finished build, which the client shows.
fn warn(build: &Arc<Build>, file: &str, text: &str, warnings: &[lint::Warning]) {
    if warnings.is_empty() {
        return;
    }
    let step = Vertex::new(build, "[internal] check the Dockerfile");
    for w in warnings {
        step.warning(w, file, text);
    }
    step.done();
}

fn scratch_dir() -> Result<Scratch, String> {
    let dir =
        crate::store::home()
            .join("tmp")
            .join(format!("bk-{}-{}", std::process::id(), number()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(Scratch(dir))
}

/// `LLBBridge/Return`: what the client's frontend ended with.
pub fn returned(build: &Arc<Build>, request: &[u8]) {
    let error = proto::bytes(request, 2);
    let value = if error.is_empty() {
        Ok(proto::bytes(request, 1).to_vec())
    } else {
        Err(proto::string(error, 2))
    };
    build.update(|s| s.returned = Some(value));
}

/// The reference a returned result names (of the linux/amd64 platform when there are several).
fn reference_of(result: &[u8]) -> Option<String> {
    let single = proto::bytes(result, 3);
    if !single.is_empty() {
        return Some(proto::string(single, 1));
    }
    let many = proto::bytes(result, 4);
    proto::all(many, 1)
        .next()
        .map(|entry| proto::string(proto::bytes(entry, 2), 1))
}

/// `Control/Solve`: waits for the result and exports it.
pub fn control(call: Call, request: &[u8]) -> io::Result<()> {
    let build = build_of(&proto::string(request, 1));
    let options = proto::bytes(request, 8);
    let cache = Cache {
        imports: proto::all(options, 5).map(cache_entry).collect(),
        exports: proto::all(options, 4).map(cache_entry).collect(),
    };
    let allow: Vec<String> = proto::all(request, 9)
        .map(|e| String::from_utf8_lossy(e).into_owned())
        .collect();
    build.update(|b| {
        b.cache = Some(cache);
        b.allow = allow;
    });
    let session = proto::string(request, 5);
    if !session.is_empty()
        && let Some(s) = session_of(&session)
    {
        build.update(|b| b.session = Some(s));
    }
    // The client cancels by resetting the call or dropping the connection.
    let watched = call.exchange.another();
    let watch = build.clone();
    std::thread::spawn(move || {
        watched.wait_gone();
        watch.update(|s| s.cancelled = true);
    });
    let (id, started) = (proto::string(request, 1), SystemTime::now());
    let history = |finished, status: &[Vec<u8>]| {
        records::keep(&records::Record {
            id: &id,
            request,
            started,
            finished,
            status,
        });
    };
    history(None, &[]);
    let result = solve(&build, request);
    let status = build.status();
    history(
        Some(result.as_ref().map(drop).map_err(String::clone)),
        &status,
    );
    build.update(|s| {
        s.done = true;
        s.results.clear();
        s.session = None;
    });
    match result {
        Ok(response) => {
            let mut r = Writer::new();
            for (k, v) in response {
                r.entry(1, &k, v.as_bytes());
            }
            reply(call, &r)
        }
        Err(e) => refuse(call, &build, &e),
    }
}

fn solve(build: &Arc<Build>, request: &[u8]) -> Result<Vec<(String, String)>, String> {
    let frontend = proto::string(request, 6);
    let mut exporters: Vec<(String, Attrs)> = proto::all(request, 13)
        .map(|e| (proto::string(e, 1), proto::map(e, 2).into_iter().collect()))
        .collect();
    if exporters.is_empty() {
        let kind = proto::string(request, 3);
        if !kind.is_empty() {
            exporters.push((kind, proto::map(request, 4).into_iter().collect()));
        }
    }
    let names: Vec<String> = exporters
        .iter()
        .filter_map(|(_, a)| a.get("name"))
        .flat_map(|n| n.split(','))
        .map(str::to_string)
        .collect();
    let built = if frontend.is_empty() {
        let result = build
            .wait(None, |s| s.returned.clone())
            .ok_or("canceled")??;
        let Some(reference) = reference_of(&result) else {
            return Ok(Vec::new());
        };
        build
            .update(|s| s.results.remove(&reference))
            .ok_or("the result names no build of this solve")?
    } else if frontend.starts_with("dockerfile") || frontend == "gateway.v0" {
        let mut attrs: Attrs = proto::map(request, 7).into_iter().collect();
        if frontend == "gateway.v0" {
            let source = attrs.get("source").ok_or("gateway.v0 needs source=")?;
            let line = attrs.get("cmdline").unwrap_or(source).clone();
            attrs.insert("build-arg:BUILDKIT_SYNTAX".to_string(), line);
        }
        dockerfile(build, &attrs, &[], &names)?
    } else {
        return Err(format!("frontend {frontend} is not known"));
    };
    export(build, &built, &exporters, &names)
}

fn export(
    build: &Arc<Build>,
    built: &Built,
    exporters: &[(String, Attrs)],
    names: &[String],
) -> Result<Vec<(String, String)>, String> {
    let mut image = std::fs::read(built.image()).map_err(|e| format!("export: {e}"))?;
    let (config, _) = crate::image::blobs(&image)?;
    let id = format!("sha256:{}", crate::sha256::hex(&config));
    let mut response = Vec::new();
    let inline_only = build
        .wait(Some(ARRIVAL), |s| Some(s.inline_only))
        .unwrap_or_default();
    for (kind, attrs) in exporters {
        let step = Vertex::new(build, &format!("exporting to {}", exporter_name(kind)));
        let result = (|| -> Result<(), String> {
            match kind.as_str() {
                "moby" | "image" => {
                    step.status("exporting layers", 0);
                    step.status(&format!("writing image {id}"), 0);
                    if names.is_empty() {
                        crate::store::keep(&crate::store::untagged(&id), &image)?;
                    }
                    for n in names {
                        crate::store::keep(n, &image)?;
                        step.status(&format!("naming to {n}"), 0);
                    }
                    if attrs.get("push").is_some_and(|v| v == "true") {
                        for n in names {
                            push(build, n)?;
                            step.status(&format!("pushing {n}"), 0);
                        }
                    }
                }
                "docker" | "oci" => {
                    if names != built.names {
                        image = rename(&image, names.first())?;
                    }
                    build.session()?.send_stream(&image, &[])?;
                    step.status("sending tarball", image.len() as u64);
                }
                "tar" | "local" => {
                    let mut files = crate::image::read_bytes(&image)?.inputs;
                    // The provenance buildx adds on its own stays in the image only.
                    let mut statements = crate::attest::statements(&image)?;
                    if inline_only {
                        statements.retain(|(kind, _)| kind == crate::attest::SPDX);
                    }
                    files.extend(crate::builder::statement_nodes(&statements));
                    if kind == "tar" {
                        let tar = crate::image::layer_of(&files);
                        build.session()?.send_stream(&tar, &[])?;
                        step.status("sending tarball", tar.len() as u64);
                    } else {
                        build.session()?.send_folder(&files, &[])?;
                        step.status("copying files", 0);
                    }
                }
                "cacheonly" => {}
                other => return Err(format!("exporter \"{other}\" could not be found")),
            }
            Ok(())
        })();
        match result {
            Ok(()) => step.done(),
            Err(e) => {
                step.failed(&e);
                return Err(e);
            }
        }
    }
    if let Some(descriptor) = &built.cache_manifest {
        response.push(("cache.manifest".to_string(), descriptor.clone()));
    }
    if !exporters.is_empty() {
        response.push(("containerimage.config.digest".to_string(), id.clone()));
        response.push(("containerimage.digest".to_string(), id));
        if !names.is_empty() {
            response.push(("image.name".to_string(), names.join(",")));
        }
    }
    Ok(response)
}

fn exporter_name(kind: &str) -> &str {
    match kind {
        "moby" | "image" => "image",
        "oci" => "oci image format",
        "docker" => "docker image format",
        "tar" => "client tarball",
        "local" => "client directory",
        other => other,
    }
}

/// The same image with this name in it.
fn rename(image: &[u8], name: Option<&String>) -> Result<Vec<u8>, String> {
    let (_, layers) = crate::image::blobs(image)?;
    let config = crate::image::read_bytes(image)?.config;
    let layers: Vec<&[u8]> = layers.iter().map(Vec::as_slice).collect();
    let name = name.map(|n| crate::store::name_full(n));
    let renamed = crate::image::pack_layers(&layers, &config, name.as_deref());
    let predicates: Vec<_> = crate::attest::statements(image)?
        .into_iter()
        .map(|(kind, statement)| (kind, statement["predicate"].clone()))
        .collect();
    if predicates.is_empty() {
        return Ok(renamed);
    }
    Ok(crate::attest::attach(&renamed, &predicates, name.as_deref())?.0)
}

fn push(build: &Arc<Build>, name: &str) -> Result<(), String> {
    let mut cmd = elfo(&["push", name])?;
    cmd.env("ELFO_REGISTRY_AUTHS", lent(&*build.session()?, &[name]));
    let out = cmd.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// The client's credentials for the registries of these images.
fn lent(session: &Session, images: &[&str]) -> String {
    let mut hosts = Vec::new();
    for i in images {
        if let Ok(r) = crate::registry::reference(i) {
            hosts.push(r.registry);
        }
    }
    hosts.sort();
    hosts.dedup();
    let mut out = String::new();
    for h in hosts {
        let asked = if h == "registry-1.docker.io" {
            "https://index.docker.io/v1/"
        } else {
            &h
        };
        if let Some((u, p)) = session.credentials(asked) {
            out.push_str(&format!("{h} {u}:{p}\n"));
        }
    }
    out
}

fn elfo(args: &[&str]) -> Result<Command, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut c = Command::new(exe);
    c.args(args).stdin(Stdio::null());
    Ok(c)
}

/// What a Dockerfile takes from the client: the images it starts or copies from and the ids of
/// the secrets and SSH agents it mounts.
#[derive(Default)]
struct Needs {
    images: Vec<String>,
    secrets: Vec<String>,
    ssh: Vec<String>,
}

fn needs(text: &str) -> Needs {
    let (mut images, mut secrets, mut ssh) = (Vec::new(), Vec::new(), Vec::new());
    for line in text.lines() {
        let mut words = line.split_whitespace();
        if words.next().is_some_and(|w| w.eq_ignore_ascii_case("from"))
            && let Some(image) = words.find(|w| !w.starts_with("--"))
        {
            images.push(image.to_string());
        }
        for w in line.split_whitespace() {
            if let Some(from) = w.strip_prefix("--from=") {
                images.push(from.to_string());
            }
            let Some(mount) = w.strip_prefix("--mount=") else {
                continue;
            };
            let field = |names: &[&str]| {
                mount
                    .split(',')
                    .filter_map(|kv| kv.split_once('='))
                    .find(|(k, _)| names.contains(k))
                    .map(|(_, v)| v)
            };
            match field(&["type"]) {
                Some("secret") => {}
                Some("ssh") => {
                    ssh.push(field(&["id"]).unwrap_or("default").to_string());
                    continue;
                }
                _ => continue,
            }
            let id = field(&["id"]).or_else(|| {
                field(&["target", "dst", "destination"]).and_then(|t| t.rsplit('/').next())
            });
            secrets.extend(id.map(str::to_string));
        }
    }
    secrets.sort();
    secrets.dedup();
    ssh.sort();
    ssh.dedup();
    Needs {
        images,
        secrets,
        ssh,
    }
}

fn local_patterns<'a>(key: &'a str, values: &'a [String]) -> Vec<(&'a str, &'a str)> {
    values.iter().map(|v| (key, v.as_str())).collect()
}

/// The client's `dockerfile` folder: the Dockerfile and its own ignore file.
fn definition(
    build: &Arc<Build>,
    session: &Session,
    file: &str,
    to: &Path,
) -> Result<String, String> {
    let step = Vertex::new(
        build,
        &format!("[internal] load build definition from {file}"),
    );
    let mut follow = vec![file.to_string(), format!("{file}.dockerignore")];
    if file == "Dockerfile" {
        follow.push("dockerfile".into());
    }
    let r = session
        .receive_folder(
            "dockerfile",
            &local_patterns("followpaths", &follow),
            to,
            &|| build.cancelled(),
        )
        .and_then(|bytes| {
            step.status("transferring dockerfile:", bytes);
            let mut path = crate::files::host_join(to, file)?;
            if !path.is_file() && file == "Dockerfile" {
                path = to.join("dockerfile");
            }
            std::fs::read_to_string(&path)
                .map_err(|e| format!("failed to read dockerfile: open {file}: {e}"))
        });
    match &r {
        Ok(_) => step.done(),
        Err(e) => step.failed(e),
    }
    r
}

/// The client's context folder, without what `.dockerignore` leaves out.
fn context(
    build: &Arc<Build>,
    session: &Session,
    name: &str,
    ignore: Option<&Path>,
    scratch: &Path,
) -> Result<PathBuf, String> {
    let step = Vertex::new(build, "[internal] load .dockerignore");
    let text = match ignore {
        Some(p) => std::fs::read_to_string(p).map_err(|e| e.to_string())?,
        None => {
            let dir = scratch.join(format!("ignore-{}", number()));
            let follow = [".dockerignore".to_string()];
            let mut patterns = local_patterns("followpaths", &follow);
            patterns.push(("include-patterns", ".dockerignore"));
            session.receive_folder(name, &patterns, &dir, &|| build.cancelled())?;
            std::fs::read_to_string(dir.join(".dockerignore")).unwrap_or_default()
        }
    };
    step.status("transferring context:", text.len() as u64);
    step.done();
    let excluded: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect();
    let to = scratch.join(format!("context-{}", number()));
    let step = Vertex::new(build, "[internal] load build context");
    let r = session.receive_folder(
        name,
        &local_patterns("exclude-patterns", &excluded),
        &to,
        &|| build.cancelled(),
    );
    match r {
        Ok(bytes) => {
            step.status("transferring context:", bytes);
            step.done();
        }
        Err(e) => {
            step.failed(&e);
            return Err(e);
        }
    }
    if !text.is_empty() {
        std::fs::write(to.join(".dockerignore"), text).map_err(|e| e.to_string())?;
    }
    Ok(to)
}

/// The `elfo build` options these attributes stand for.
fn options(attrs: &Attrs) -> Vec<String> {
    let mut args = Vec::new();
    let mut add = |flag: &str, value: String| args.extend([flag.to_string(), value]);
    for (k, v) in attrs {
        if let Some(name) = k.strip_prefix("build-arg:") {
            add("--build-arg", format!("{name}={v}"));
        } else if let Some(name) = k.strip_prefix("label:") {
            add("--label", format!("{name}={v}"));
        } else {
            match k.as_str() {
                "attest:provenance" => add("--provenance", v.clone()),
                "attest:sbom" => add(
                    "--sbom",
                    if v.is_empty() {
                        "true".into()
                    } else {
                        v.clone()
                    },
                ),
                "target" => add("--target", v.clone()),
                "platform" => add("--platform", v.clone()),
                "shm-size" => add("--shm-size", v.clone()),
                "force-network-mode" => add("--network", v.clone()),
                "add-hosts" => {
                    for h in v.split(',') {
                        add("--add-host", h.replacen('=', ":", 1));
                    }
                }
                "ulimit" => {
                    for u in v.split(',') {
                        add("--ulimit", u.to_string());
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(stages) = attrs.get("no-cache") {
        if stages.is_empty() {
            args.push("--no-cache".into());
        } else {
            args.extend(["--no-cache-filter".to_string(), stages.clone()]);
        }
    }
    if attrs.get("image-resolve-mode").is_some_and(|m| m == "pull") {
        args.push("--pull".into());
    }
    args
}

fn is_remote(context: &str) -> bool {
    [
        "http://",
        "https://",
        "git://",
        "git@",
        "ssh://",
        "github.com/",
    ]
    .iter()
    .any(|p| context.starts_with(p))
}

/// Builds a Dockerfile with these options, reporting every step.
fn dockerfile(
    build: &Arc<Build>,
    attrs: &Attrs,
    imports: &[String],
    names: &[String],
) -> Result<Built, String> {
    if attrs
        .get("attest:provenance")
        .is_some_and(|v| v.contains("inline-only=true"))
    {
        build.update(|s| s.inline_only = true);
    }
    let session = build.session()?;
    let scratch = scratch_dir()?;
    let dir = scratch.0.as_path();
    let file = attrs.get("filename").map_or("Dockerfile", String::as_str);
    let mut args = options(attrs);
    for allowed in build
        .wait(Some(ARRIVAL), |s| Some(s.allow.clone()))
        .unwrap_or_default()
    {
        args.extend(["--allow".to_string(), allowed]);
    }
    let mut text = String::new();
    let remote = attrs.get("context").map(String::as_str);
    let context_arg = match remote {
        // `docker build -`: the client uploads its standard input.
        Some(url) if url.starts_with("http://buildkit-session/") => {
            let tar = dir.join("upload.tar");
            std::fs::write(&tar, session.upload(url)?).map_err(|e| e.to_string())?;
            args.extend(["-f".to_string(), file.to_string()]);
            tar.to_string_lossy().into_owned()
        }
        Some(url) if is_remote(url) => {
            args.extend(["-f".to_string(), file.to_string()]);
            url.to_string()
        }
        _ => {
            let definition_dir = dir.join("definition");
            text = definition(build, &session, file, &definition_dir)?;
            let own = definition_dir.join(format!("{file}.dockerignore"));
            let context = context(
                build,
                &session,
                "context",
                own.is_file().then_some(own.as_path()),
                dir,
            )?;
            // Under the name the client knows it by, which errors and warnings show.
            let stored = dir.join("stored");
            std::fs::create_dir_all(&stored).map_err(|e| e.to_string())?;
            let stored = stored.join(Path::new(file).file_name().unwrap_or("Dockerfile".as_ref()));
            std::fs::write(&stored, &text).map_err(|e| e.to_string())?;
            args.extend(["-f".to_string(), stored.to_string_lossy().into_owned()]);
            context.to_string_lossy().into_owned()
        }
    };
    for (k, v) in attrs {
        let Some(name) = k.strip_prefix("context:") else {
            continue;
        };
        let value = match v.strip_prefix("local:") {
            Some(local) => context(build, &session, local, None, dir)?
                .to_string_lossy()
                .into_owned(),
            None => v.clone(),
        };
        args.extend(["--build-context".to_string(), format!("{name}={value}")]);
    }
    let Needs {
        images,
        secrets,
        ssh,
    } = needs(&text);
    let mut agents = Vec::new();
    for id in ssh {
        if let Some(agent) = session.forward_ssh(&id) {
            args.extend(["--ssh".to_string(), format!("{id}={}", agent.pipe)]);
            agents.push(agent);
        }
    }
    for id in secrets {
        if let Some(value) = session.secret(&id)? {
            let at = dir.join(format!("secret-{}", number()));
            std::fs::write(&at, value).map_err(|e| e.to_string())?;
            args.extend([
                "--secret".to_string(),
                format!("id={id},src={}", at.display()),
            ]);
        }
    }
    let mut cache = build
        .wait(Some(ARRIVAL), |s| s.cache.clone())
        .unwrap_or_default();
    for more in imports {
        if !cache.imports.contains(more) {
            cache.imports.push(more.clone());
        }
    }
    let mut registries = Vec::new();
    let mut folders = Vec::new();
    for (i, entry) in cache.imports.iter().enumerate() {
        let spec = Spec::parse(entry);
        let mut entry = entry.clone();
        if spec.kind == "registry" {
            registries.push(spec.get("ref").to_string());
        } else if spec.kind == "local" {
            let at = dir.join(format!("cache-in-{i}"));
            match fetch_cache(&session, &spec, &at) {
                Ok(()) => {
                    let digest = spec.get("digest");
                    entry = format!("type=local,src={},digest={digest}", at.display());
                }
                Err(e) => {
                    eprintln!("[buildkit] warning: importing cache: {e}");
                    continue;
                }
            }
        }
        args.extend(["--cache-from".to_string(), entry]);
    }
    for (i, entry) in cache.exports.iter().enumerate() {
        let spec = Spec::parse(entry);
        let mut entry = entry.clone();
        if spec.kind == "registry" {
            registries.push(spec.get("ref").to_string());
        } else if spec.kind == "local" {
            let at = dir.join(format!("cache-out-{i}"));
            let mode = spec.get("mode");
            entry = format!("type=local,dest={},mode={mode}", at.display());
            folders.push((at, spec.get("dest").to_string()));
        }
        args.extend(["--cache-to".to_string(), entry]);
    }
    for n in names {
        args.extend(["-t".to_string(), n.clone()]);
    }
    args.extend([
        "--output".to_string(),
        format!("type=oci,dest={}", dir.join("image.tar").display()),
        context_arg,
    ]);
    let mut command = elfo(&["build"])?;
    command.args(&args);
    let images: Vec<&str> = images
        .iter()
        .chain(&registries)
        .map(String::as_str)
        .collect();
    command.env("ELFO_REGISTRY_AUTHS", lent(&session, &images));
    // A frontend of its own says which secrets and agents it mounts only as it runs.
    let own = gateway::frontend_of(&text, &build_args(attrs));
    let asked = (own.is_some() || text.is_empty())
        .then(|| Asked::serve(session.clone()))
        .transpose()?;
    if let Some(asked) = &asked {
        command.env(gateway::ASK, &asked.pipe);
    }
    run(build, command)?;
    drop(asked);
    let mut cache_manifest = None;
    for (folder, name) in folders {
        let step = Vertex::new(build, "exporting cache to client directory");
        match send_cache(&session, &folder, &name) {
            Ok(descriptor) => {
                cache_manifest = Some(descriptor);
                step.done();
            }
            Err(e) => {
                step.failed(&e);
                return Err(e);
            }
        }
    }
    if !text.is_empty() && own.is_none() {
        let env_of = |name: &str| crate::builder::base_env(name, false);
        let (warnings, _) = lint::check(&text, &build_args(attrs), &env_of);
        warn(build, file, &text, &warnings);
    }
    Ok(Built {
        dir: scratch,
        names: names.to_vec(),
        cache_manifest,
    })
}

/// The pipe of [`gateway::ASK`]: the build asks it for the client's secrets and agents.
struct Asked {
    pipe: String,
}

impl Asked {
    fn serve(session: Arc<Session>) -> Result<Asked, String> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let pipe = format!(
            r"\\.\pipe\elfo-ask-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Relaxed)
        );
        let at = format!("npipe://{}", pipe.replace('\\', "/"));
        let mut listener = Listener::open(&at)?;
        std::thread::spawn(move || {
            // The agents stay as long as the build does.
            let mut agents = Vec::new();
            while let Ok(stream) = listener.accept() {
                let mut line = String::new();
                if BufReader::new(Reader(stream.clone()))
                    .read_line(&mut line)
                    .is_err()
                {
                    continue;
                }
                let Some((what, id)) = line.trim_end().split_once(' ') else {
                    break;
                };
                let value = match what {
                    "secret" => session.secret(id).ok().flatten(),
                    "ssh" => session.forward_ssh(id).map(|agent| {
                        let pipe = agent.pipe.clone().into_bytes();
                        agents.push(agent);
                        pipe
                    }),
                    _ => None,
                };
                let mut reply = vec![u8::from(value.is_some())];
                let value = value.unwrap_or_default();
                reply.extend_from_slice(&(value.len() as u32).to_le_bytes());
                reply.extend_from_slice(&value);
                if stream.send(&reply).is_ok() {
                    stream.finish();
                }
            }
        });
        Ok(Asked { pipe })
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        // A line with no request ends the thread.
        if let Ok(mut pipe) = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&self.pipe)
        {
            let _ = pipe.write_all(b"end\n");
        }
    }
}

/// Copies the cache of the client's folder, which it shares as a content store, to `at`.
fn fetch_cache(session: &Session, spec: &Spec, at: &Path) -> Result<(), String> {
    let store = format!("local:{}", spec.get("src"));
    let digest = spec.get("digest");
    if digest.is_empty() {
        return Err("the folder has no cache yet".to_string());
    }
    remote::fetch_layout(at, digest, &mut |d| session.read_blob(&store, d))
}

/// Puts the cache the builder wrote at `folder` in the client's store; returns its descriptor.
fn send_cache(session: &Session, folder: &Path, name: &str) -> Result<String, String> {
    let store = format!("local:{name}");
    let (descriptor, blobs) = remote::layout_blobs(folder)?;
    for (digest, data) in blobs {
        session.write_blob(&store, &digest, &data)?;
    }
    Ok(descriptor)
}

/// Runs the builder, turning its events into the steps of the build.
fn run(build: &Arc<Build>, mut command: Command) -> Result<(), String> {
    let mut child = command
        .env(crate::progress::VAR, "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let job = Arc::new(Job::of(&child));
    let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (watch, ended, job2) = (build.clone(), finished.clone(), job.clone());
    let watcher = std::thread::spawn(move || {
        while !ended.load(Relaxed) {
            if watch.cancelled() {
                job2.end();
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    });
    let errors = Arc::new(Mutex::new(Vec::new()));
    let kept = errors.clone();
    let stderr = child.stderr.take().expect("piped");
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            kept.lock().expect("errors").push(line);
        }
    });
    let mut steps: HashMap<u64, Vertex> = HashMap::new();
    // The builder's own account of what failed, which may have several lines.
    let mut failure = None;
    for line in BufReader::new(child.stdout.take().expect("piped"))
        .split(b'\n')
        .map_while(Result::ok)
    {
        let Ok(event) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if !event["source"].is_null() {
            let source = source_of(&event["source"]);
            build.update(|s| s.source = Some(source));
            continue;
        }
        let id = event["v"].as_u64().unwrap_or(0);
        if let Some(name) = event["name"].as_str() {
            steps.insert(id, Vertex::new(build, name));
        } else if event["done"] == true {
            if let Some(e) = event["error"].as_str() {
                failure = Some(e.to_string());
            }
            if let Some(step) = steps.remove(&id) {
                match event["error"].as_str() {
                    Some(e) => step.failed(e),
                    None => step.done(),
                }
            }
        } else if event["cached"] == true {
            if let Some(step) = steps.get_mut(&id) {
                step.cached();
            }
        } else if let Some(data) = event["log"].as_str().and_then(crate::registry::unbase64)
            && let Some(step) = steps.get(&id)
        {
            step.log(event["s"].as_u64().unwrap_or(1), &data);
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let _ = reader.join();
    finished.store(true, Relaxed);
    let _ = watcher.join();
    let errors = errors.lock().expect("errors");
    let message = failure
        .or_else(|| {
            errors
                .iter()
                .rfind(|l| !l.trim().is_empty())
                .map(|l| l.trim_start_matches("[loader] ").to_string())
        })
        .unwrap_or_else(|| "the build failed".into());
    for step in steps.into_values() {
        if status.success() {
            step.done();
        } else {
            step.failed(&message);
        }
    }
    if status.success() {
        Ok(())
    } else if build.cancelled() {
        Err("canceled".into())
    } else {
        Err(message)
    }
}
