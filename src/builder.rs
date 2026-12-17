//! `docker build` (and `image build`, `buildx build`): flags, contexts (folder, tar from a file,
//! `-` or a URL, git repository), and where the result goes.

use crate::attest;
use crate::build_cache::{records, remote};
use crate::{dockerfile, image, store, tar};
use std::path::{Path, PathBuf};

/// Options that take a value (the next word, or `=value`).
pub const VALUE_FLAGS: &[&str] = &[
    "--allow",
    "-t",
    "--tag",
    "-f",
    "--file",
    "-o",
    "--output",
    "--target",
    "--build-arg",
    "--label",
    "--platform",
    "--secret",
    "--ssh",
    "--progress",
    "--network",
    "--add-host",
    "--iidfile",
    "--cache-from",
    "--cache-to",
    "--build-context",
    "--shm-size",
    "--ulimit",
    "-m",
    "--memory",
    "--memory-swap",
    "--cpu-period",
    "--cpu-quota",
    "--cpu-shares",
    "--cpuset-cpus",
    "--cpuset-mems",
    "--cgroup-parent",
    "--isolation",
    "--security-opt",
    "--no-cache-filter",
    "--provenance",
    "--sbom",
    "--builder",
    "--attest",
    "--metadata-file",
    "--call",
];

/// Options that stand alone.
const SWITCHES: &[&str] = &[
    "--no-cache",
    "--pull",
    "-q",
    "--quiet",
    "--rm",
    "--force-rm",
    "--compress",
    "--squash",
    "--load",
    "--push",
    "--disable-content-trust",
    "--check",
    "-D",
    "--debug",
];

/// Options that are accepted and have nothing to act on here; named in a warning. The memory
/// and CPU ones are not among them: BuildKit ignores those too, and so does Elfo, silently.
const IGNORED: &[&str] = &[];

#[derive(Default)]
struct Options {
    tags: Vec<String>,
    file: Option<String>,
    outputs: Vec<String>,
    target: Option<String>,
    args: Vec<(String, String)>,
    labels: Vec<(String, String)>,
    secrets: Vec<(String, PathBuf)>,
    /// `--ssh id[=socket]`.
    ssh: Vec<(String, String)>,
    /// `--provenance`, `--sbom` and `--attest`, in the order given.
    attest: Vec<(String, String)>,
    iidfile: Option<String>,
    pull: bool,
    quiet: bool,
    push: bool,
    contexts: Vec<(String, String)>,
    context: Option<String>,
    no_cache: bool,
    no_cache_stages: Vec<String>,
    cache_from: Vec<String>,
    cache_to: Vec<String>,
    run_flags: Vec<String>,
    /// `--allow`: the entitlements the Dockerfile may use.
    allow: Vec<String>,
    /// `--check`, `--call`: answers about the Dockerfile instead of building.
    call: Option<String>,
}

fn now() -> String {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    crate::engine::iso8601(since.map_or(0, |d| d.as_secs()))
}

/// One `-o`: `type=...,dest=...`, a bare folder (`local`) or `-` (a tar on stdout).
#[derive(Debug, Default, PartialEq)]
struct Output {
    kind: String,
    dest: String,
    names: Vec<String>,
    push: bool,
}

impl Output {
    fn parse(spec: &str) -> Output {
        let mut o = Output::default();
        if !spec.contains('=') {
            (o.kind, o.dest) = match spec {
                "-" => ("tar".into(), "-".into()),
                folder => ("local".into(), folder.into()),
            };
            return o;
        }
        for part in spec.split(',') {
            match part.split_once('=') {
                Some(("type", v)) => o.kind = v.to_string(),
                Some(("dest", v)) => o.dest = v.to_string(),
                Some(("name", v)) => o.names.push(v.to_string()),
                Some(("push", v)) => o.push = v != "false",
                _ => {}
            }
        }
        o.push |= o.kind == "registry";
        o
    }

    fn known(&self) -> bool {
        [
            "local",
            "tar",
            "oci",
            "docker",
            "image",
            "registry",
            "cacheonly",
        ]
        .contains(&self.kind.as_str())
    }

    /// Whether the image stays in the store.
    fn kept(&self) -> bool {
        matches!(self.kind.as_str(), "image" | "registry")
            || (self.kind == "docker" && self.dest.is_empty())
    }
}

/// `provenance.json` and `sbom.spdx.json`, the files a `local` or `tar` output gets.
pub(crate) fn statement_nodes(statements: &[(String, serde_json::Value)]) -> Vec<image::Node> {
    statements
        .iter()
        .enumerate()
        .map(|(i, (kind, statement))| {
            let nth = statements[..i].iter().filter(|(k, _)| k == kind).count();
            image::Node {
                path: format!("/{}", attest::file_name(kind, nth)),
                mode: crate::files::S_IFREG | 0o644,
                uid: 0,
                gid: 0,
                data: statement.to_string().into_bytes().into(),
            }
        })
        .collect()
}

fn write_statements(statements: &[(String, serde_json::Value)], to: &Path) -> Result<(), String> {
    for n in statement_nodes(statements) {
        let at = to.join(&n.path[1..]);
        std::fs::write(&at, &n.data).map_err(|e| format!("{}: {e}", at.display()))?;
    }
    Ok(())
}

/// `--sbom`: runs the generator over the files of the image, as BuildKit's scanner protocol
/// says, in a stage after the target's, and takes the statements it wrote.
fn scan(
    build: &dockerfile::Request,
    generator: &str,
) -> Result<Vec<(String, serde_json::Value)>, String> {
    eprintln!("[loader] generating the SBOM with {generator}");
    if store::find_image(generator).is_none() {
        crate::registry::pull(generator, crate::registry::Show::Nothing)?;
    }
    let path = store::find_image(generator).ok_or("the generator image is not in the store")?;
    let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let config = image::read_bytes(&bytes)?.config;
    let command = [config.entrypoint, config.cmd].concat();
    if command.is_empty() {
        return Err(format!("{generator}: the generator has no entrypoint"));
    }
    let (stage, text) = dockerfile::named_target(build)?;
    let text = format!(
        "{}\nFROM {generator} AS elfo-sbom\n\
         ENV BUILDKIT_SCAN_DESTINATION=/run/out BUILDKIT_SCAN_SOURCE=/run/src/core\n\
         USER 0\nWORKDIR /run/out\n\
         RUN --mount=type=bind,from={stage},target=/run/src/core {}\n",
        text,
        crate::json::texts_list(&command),
    );
    // Its own record: what the scan uses is not part of the image's build.
    let cache = dockerfile::Cache {
        off: build.cache.off,
        ..Default::default()
    };
    let scanned = dockerfile::build(
        &dockerfile::Request {
            text: &text,
            context: build.context,
            args: build.args.clone(),
            target: Some("elfo-sbom".to_string()),
            labels: Vec::new(),
            pull: false,
            secrets: build.secrets.clone(),
            ssh: build.ssh.clone(),
            contexts: build.contexts.clone(),
            ignore: build.ignore.clone(),
            cache: &cache,
            run_flags: build.run_flags.clone(),
            allow: build.allow.clone(),
            quiet: true,
        },
        None,
    )?;
    let mut out = Vec::new();
    for node in image::read_bytes(&scanned)?.inputs {
        if node.path.starts_with("/run/out/") && node.path.ends_with(".spdx.json") {
            let statement: serde_json::Value = serde_json::from_slice(&node.data)
                .map_err(|e| format!("{generator}: {}: {e}", node.path))?;
            out.push((attest::SPDX.to_string(), statement["predicate"].clone()));
        }
    }
    if out.is_empty() {
        return Err(format!("{generator}: the generator wrote no *.spdx.json"));
    }
    Ok(out)
}

/// A source of cache that cannot be read leaves the build without it, as in Docker.
fn import_cache(spec: &remote::Spec, cache: &dockerfile::Cache) {
    if spec.kind == "inline" {
        return;
    }
    let name = ["ref", "src", "source"]
        .iter()
        .map(|k| spec.get(k))
        .find(|v| !v.is_empty())
        .unwrap_or_default();
    eprintln!("[loader] importing cache manifest from {name}");
    crate::progress::start(&format!("importing cache manifest from {name}"));
    // A cache of BuildKit's is matched as the build goes; one of Elfo's is brought here.
    let found = match cache.keyed {
        true => records::import(spec),
        false => Ok(Vec::new()),
    };
    let result = match found {
        Ok(imports) if !imports.is_empty() => {
            cache.buildkit.borrow_mut().imports.extend(imports);
            Ok(0)
        }
        Ok(_) => remote::import(spec),
        Err(e) => Err(e),
    };
    if let Err(e) = &result {
        eprintln!("[loader] warning: importing cache from {name}: {e}");
    }
    crate::progress::done(result.err().as_deref());
}

/// `--cache-to`: the entries of the steps in the image (`mode=max`: of all those used).
fn export_cache(spec: &remote::Spec, cache: &dockerfile::Cache) -> Result<(), String> {
    let keys = if spec.all_steps() {
        cache.used.borrow()
    } else {
        cache.shipped.borrow()
    };
    let entries: Vec<(String, Vec<u8>)> = keys
        .iter()
        .filter_map(|k| Some((k.clone(), crate::build_cache::get(k)?)))
        .collect();
    // The step, as BuildKit names it; `inline` goes with the image.
    crate::progress::start(&match spec.kind.as_str() {
        "inline" => "preparing layers for inline cache".to_string(),
        "local" => "exporting cache to client directory".to_string(),
        "s3" => "exporting cache to Amazon S3".to_string(),
        "azblob" => "exporting cache to Azure".to_string(),
        "gha" => "exporting cache to GitHub Actions Cache".to_string(),
        kind => format!("exporting cache to {kind}"),
    });
    let shared = match cache.keyed {
        // `inline` is in the image already.
        true if spec.kind != "inline" => cache.buildkit.borrow().export(spec),
        _ => Ok(false),
    };
    let result = match shared {
        Ok(true) => Ok(()),
        Ok(false) => remote::export(spec, &entries),
        Err(e) => Err(e),
    };
    crate::progress::done(result.as_ref().err().map(String::as_str));
    match result {
        Err(e) if spec.ignores_errors() => {
            eprintln!("[loader] warning: exporting cache: {e}");
            Ok(())
        }
        other => other.map_err(|e| format!("exporting cache: {e}")),
    }
}

/// The named pipe of the agent `--ssh id[=from]` means: the given one, else `SSH_AUTH_SOCK`, else
/// that of the OpenSSH agent of Windows. Key files (`a,b`) get an agent of their own.
fn agent_pipe(id: &str, from: &str) -> Result<String, String> {
    let from = match from {
        "" => std::env::var("SSH_AUTH_SOCK")
            .ok()
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| r"\\.\pipe\openssh-ssh-agent".to_string()),
        given => given.to_string(),
    };
    let pipe = from.replace('/', "\\");
    if !pipe.starts_with(r"\\.\pipe\") {
        let files: Vec<&Path> = from.split(',').map(Path::new).collect();
        return crate::ssh_agent::serve(&files).map_err(|e| format!("--ssh {id}: {e}"));
    }
    if std::fs::metadata(&pipe).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return Err(format!("--ssh {id}: no SSH agent listens at {pipe}"));
    }
    Ok(pipe)
}

fn parse(a: &[String]) -> Result<Options, String> {
    let mut o = Options::default();
    let mut warned: Vec<String> = Vec::new();
    let mut it = a.iter();
    while let Some(x) = it.next() {
        let (key, inline) = match x.split_once('=') {
            Some((k, v)) if x.starts_with("--") => (k, Some(v.to_string())),
            _ => (x.as_str(), None),
        };
        if VALUE_FLAGS.contains(&key) {
            let v = match inline {
                Some(v) => v,
                None => it.next().cloned().ok_or(format!("{key} needs a value"))?,
            };
            match key {
                "-t" | "--tag" => o.tags.push(v),
                "-f" | "--file" => o.file = Some(v),
                "-o" | "--output" => o.outputs.push(v),
                "--target" => o.target = Some(v),
                "--build-arg" => {
                    let (k, val) = match v.split_once('=') {
                        Some((k, val)) => (k.to_string(), val.to_string()),
                        None => (v.clone(), std::env::var(&v).unwrap_or_default()),
                    };
                    o.args.push((k, val));
                }
                "--label" => {
                    let (k, val) = v.split_once('=').unwrap_or((&v, ""));
                    o.labels.push((k.to_string(), val.to_string()));
                }
                "--platform" => {
                    for p in v.split(',') {
                        let ok = matches!(
                            p,
                            "linux/amd64"
                                | "linux/x86_64"
                                | "linux/amd64/v2"
                                | "linux/amd64/v3"
                                | "linux/amd64/v4"
                        );
                        if !ok {
                            return Err(format!(
                                "--platform {p}: only linux/amd64 can run here (Elfo runs x86-64 Linux programs)"
                            ));
                        }
                    }
                }
                "--secret" => {
                    let mut id = String::new();
                    let mut src = String::new();
                    for part in v.split(',') {
                        match part.split_once('=') {
                            Some(("id", x)) => id = x.to_string(),
                            Some(("src" | "source", x)) => src = x.to_string(),
                            Some(("env", x)) => src = format!("env:{x}"),
                            _ => {}
                        }
                    }
                    if id.is_empty() {
                        return Err(format!("--secret {v}: needs id=NAME"));
                    }
                    if src.is_empty() {
                        src = id.clone();
                    }
                    o.secrets.push((id, PathBuf::from(src)));
                }
                "--ssh" => {
                    let (id, from) = v.split_once('=').unwrap_or((&v, ""));
                    o.ssh.push((id.to_string(), from.to_string()));
                }
                "--provenance" | "--sbom" | "--attest" => {
                    o.attest.push((key.to_string(), v));
                }
                "--iidfile" => o.iidfile = Some(v),
                "--allow" => {
                    let name = v.split(['=', ',']).next().unwrap_or_default();
                    if !["security.insecure", "network.host", "device"].contains(&name) {
                        return Err(format!("--allow {v}: unknown entitlement"));
                    }
                    o.allow.push(name.to_string());
                }
                "--call" => o.call = Some(v),
                "--network" => match v.as_str() {
                    "default" | "host" => {}
                    _ => o.run_flags.push(format!("--network={v}")),
                },
                "--add-host" | "--shm-size" | "--ulimit" => {
                    o.run_flags.push(format!("{key}={v}"));
                }
                "--no-cache-filter" => {
                    o.no_cache_stages.extend(v.split(',').map(str::to_string));
                }
                "--cache-from" => o.cache_from.push(v),
                "--cache-to" => o.cache_to.push(v),
                "--build-context" => {
                    let (k, val) = v
                        .split_once('=')
                        .ok_or(format!("--build-context {v}: needs name=path"))?;
                    o.contexts.push((k.to_string(), val.to_string()));
                }
                "--progress"
                    if !matches!(v.as_str(), "auto" | "plain" | "tty" | "quiet" | "rawjson") =>
                {
                    return Err(format!("--progress {v}: invalid"));
                }
                _ => {}
            }
            if IGNORED.contains(&key) && !warned.iter().any(|w| w == key) {
                warned.push(key.to_string());
            }
        } else if SWITCHES.contains(&key) {
            match key {
                "--pull" => o.pull = true,
                "--no-cache" => o.no_cache = true,
                "-q" | "--quiet" => o.quiet = true,
                "--push" => o.push = true,
                "--check" => o.call = Some("check".to_string()),
                _ => {}
            }
            if IGNORED.contains(&key) && !warned.iter().any(|w| w == key) {
                warned.push(key.to_string());
            }
        } else if x.starts_with('-') && x != "-" {
            return Err(format!("unknown flag: {x}"));
        } else if o.context.is_none() {
            o.context = Some(x.clone());
        } else {
            return Err(format!("unexpected argument: {x}"));
        }
    }
    if !warned.is_empty() && !o.quiet {
        eprintln!(
            "[loader] warning: {} accepted and ignored: Elfo makes no attestations, has no linter",
            warned.join(", ")
        );
    }
    Ok(o)
}

/// Writes the files of a tar under `dest` (no path may leave it).
fn extract(items: &[tar::Item], dest: &Path) -> Result<(), String> {
    for i in items {
        let rel = i.path.trim_start_matches("./").trim_end_matches('/');
        if rel.is_empty() || rel.split('/').any(|p| p == "..") {
            continue;
        }
        let to = crate::files::host_join(dest, rel)?;
        let chmod = || {
            crate::files::disk::change_mode(&to, i.mode & 0o7777)
                .map_err(|e| format!("{}: {e}", to.display()))
        };
        match i.kind {
            tar::DIR => {
                std::fs::create_dir_all(&to).map_err(|e| format!("{}: {e}", to.display()))?;
                chmod()?;
            }
            tar::FILE => {
                if let Some(p) = to.parent() {
                    std::fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))?;
                }
                std::fs::write(&to, &i.data).map_err(|e| format!("{}: {e}", to.display()))?;
                chmod()?;
            }
            tar::LINK => {
                if let Some(p) = to.parent() {
                    std::fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))?;
                }
                crate::files::disk::create_link(&to, &i.target, dest)
                    .map_err(|e| format!("{}: {e}", to.display()))?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// A scratch folder under the store, removed by the caller.
fn scratch(tag: &str) -> Result<PathBuf, String> {
    let p = store::home()
        .join("tmp")
        .join(format!("{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(p)
}

/// Whether an `ADD` source is a URL (a name that only starts with `http` is a file).
pub fn is_url(s: &str) -> bool {
    s.starts_with("http://") || s.starts_with("https://")
}

/// Whether a context or an `ADD` source is a git repository.
pub fn is_git(s: &str) -> bool {
    let repository = s.split(['#', '?']).next().unwrap_or(s);
    ["git@", "git://", "ssh://", "github.com/"]
        .iter()
        .any(|p| s.starts_with(p))
        || ((s.starts_with("http://") || s.starts_with("https://")) && repository.ends_with(".git"))
}

/// `url#ref:subdir` or `url?ref=..&subdir=..&checksum=..&keep-git-dir=..`.
#[derive(Debug, Default, PartialEq)]
pub struct GitSource {
    url: String,
    reference: String,
    subdir: String,
    checksum: String,
    keep: bool,
}

impl GitSource {
    pub fn parse(text: &str) -> GitSource {
        let (text, fragment) = text.split_once('#').unwrap_or((text, ""));
        let (url, query) = text.split_once('?').unwrap_or((text, ""));
        let (reference, subdir) = fragment.split_once(':').unwrap_or((fragment, ""));
        let mut git = GitSource {
            url: if url.starts_with("github.com/") {
                format!("https://{url}")
            } else {
                url.to_string()
            },
            reference: reference.to_string(),
            subdir: subdir.to_string(),
            ..GitSource::default()
        };
        for (k, v) in query.split('&').filter_map(|p| p.split_once('=')) {
            match k {
                "ref" => git.reference = v.to_string(),
                "branch" => git.reference = format!("refs/heads/{v}"),
                "tag" => git.reference = format!("refs/tags/{v}"),
                "subdir" => git.subdir = v.to_string(),
                "checksum" | "commit" => git.checksum = v.to_string(),
                "keep-git-dir" => git.keep = v != "false",
                _ => {}
            }
        }
        git
    }

    #[must_use]
    pub fn keep(mut self, keep: bool) -> GitSource {
        self.keep |= keep;
        self
    }

    #[must_use]
    pub fn check(mut self, commit: Option<&str>) -> GitSource {
        if let Some(c) = commit {
            self.checksum = c.to_string();
        }
        self
    }

    /// What the build cache of BuildKit names this source: the commit its reference stands
    /// for, asked of the repository, and what changes the files made of it.
    pub fn cache_key(&self, token: Option<&Path>) -> Result<String, String> {
        let auth = git_auth(token)?;
        let git = |args: &[&str]| run_git(&auth, None, args);
        let is_commit =
            |s: &str| matches!(s.len(), 40 | 64) && s.bytes().all(|c| c.is_ascii_hexdigit());
        let (commit, used) = if is_commit(&self.reference) {
            (self.reference.clone(), self.reference.clone())
        } else {
            let mut wanted = self.reference.clone();
            if wanted.is_empty() {
                let head = git(&["ls-remote", "--symref", "--", &self.url, "HEAD"])?;
                wanted = head
                    .lines()
                    .find_map(|l| l.strip_prefix("ref: ")?.split_once('\t'))
                    .map(|x| x.0.to_string())
                    .ok_or("the repository has no default branch")?;
            }
            let peeled = format!("{wanted}^{{}}");
            let out = git(&["ls-remote", "--", &self.url, &wanted, &peeled])?;
            resolve_ref(&out, &wanted, self.keep)
                .ok_or_else(|| format!("repository does not contain ref {wanted}"))?
        };
        let mut key = commit;
        if self.keep {
            key = format!("{key}.git#{used}");
        }
        if !self.subdir.is_empty() {
            key = format!("{key}:{}", self.subdir);
        }
        Ok(key)
    }

    /// Clones into a scratch folder. Returns the folder asked for and the one to remove.
    /// `token` is the file of the `GIT_AUTH_TOKEN` secret.
    pub fn fetch(&self, token: Option<&Path>) -> Result<(PathBuf, PathBuf), String> {
        // What git reads as an option (`--upload-pack=...`) is not a repository or a ref.
        if self.url.starts_with('-') || self.reference.starts_with('-') {
            return Err(format!("not a git repository or ref: {}", self.reference));
        }
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = scratch(&format!("git{n}"))?;
        let auth = git_auth(token)?;
        let git = |args: &[&str]| run_git(&auth, Some(&dir), args);
        // The files keep the line endings of the repository.
        git(&["init", "-q"])?;
        git(&["config", "core.autocrlf", "false"])?;
        git(&["remote", "add", "origin", &self.url])?;
        let reference = if self.reference.is_empty() {
            "HEAD"
        } else {
            &self.reference
        };
        if git(&["fetch", "-q", "--depth", "1", "origin", reference]).is_ok() {
            git(&["checkout", "-q", "FETCH_HEAD"])?;
        } else {
            // A short commit id is not something a server hands out by itself.
            git(&["fetch", "-q", "--tags", "origin"])?;
            git(&["checkout", "-q", reference])?;
        }
        if !self.checksum.is_empty() {
            let head = git(&["rev-parse", "HEAD"])?;
            // The id of an annotated tag is as good as that of its commit.
            let tag = git(&["rev-parse", "FETCH_HEAD"]).unwrap_or_default();
            if !head.starts_with(&self.checksum) && !tag.starts_with(&self.checksum) {
                return Err(format!("expected checksum {}, got {head}", self.checksum));
            }
        }
        git(&[
            "submodule",
            "update",
            "-q",
            "--init",
            "--recursive",
            "--depth",
            "1",
        ])?;
        // Windows has no executable bit: git's index says which files have it.
        let staged = git(&["ls-files", "-s", "-z", "--recurse-submodules"])?;
        for entry in staged.split('\0') {
            if let Some((stage, path)) = entry.split_once('\t')
                && stage.starts_with("100644")
            {
                set_mode(&crate::files::host_join(&dir, path)?, 0o644)?;
            }
        }
        if self.keep {
            git_folder_modes(&dir.join(".git"))?;
        } else {
            let _ = std::fs::remove_dir_all(dir.join(".git"));
        }
        let root = if self.subdir.is_empty() {
            dir.clone()
        } else {
            crate::files::host_join(&dir, &self.subdir)?
        };
        Ok((root, dir))
    }
}

fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    crate::files::disk::change_mode(path, mode).map_err(|e| format!("{}: {e}", path.display()))
}

/// The files of a `.git` folder are 0644, except the hooks, which are scripts.
fn git_folder_modes(folder: &Path) -> Result<(), String> {
    for entry in std::fs::read_dir(folder).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            git_folder_modes(&path)?;
        } else if !std::fs::read(&path)
            .map_err(|e| e.to_string())?
            .starts_with(b"#!")
        {
            set_mode(&path, 0o644)?;
        }
    }
    Ok(())
}

/// The object and the reference `wanted` stands for in the output of `git ls-remote`: a
/// branch before a tag of the same name, and the commit of an annotated tag unless the `.git`
/// folder is kept.
fn resolve_ref(refs: &str, wanted: &str, keep: bool) -> Option<(String, String)> {
    let short = |p: &str| wanted.strip_prefix(p).unwrap_or(wanted);
    let partial = format!("refs/{}", short("refs/"));
    let head = format!("refs/heads/{}", short("refs/heads/"));
    let tag = format!("refs/tags/{}", short("refs/tags/"));
    let find = |name: &str| {
        refs.lines()
            .filter_map(|l| l.split_once('\t'))
            .find(|(_, r)| *r == name)
            .map(|(id, _)| (id.to_string(), name.to_string()))
    };
    if let Some(found) = find(&partial).or_else(|| find(&head)) {
        return Some(found);
    }
    let (object, used) = find(&tag)?;
    match find(&format!("{tag}^{{}}")) {
        Some((commit, _)) if !keep => Some((commit, used)),
        _ => Some((object, used)),
    }
}

/// The `-c` arguments that give git the token of the `GIT_AUTH_TOKEN` secret.
fn git_auth(token: Option<&Path>) -> Result<Vec<String>, String> {
    let Some(file) = token else {
        return Ok(Vec::new());
    };
    let token = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
    let basic = crate::registry::base64(format!("x-access-token:{}", token.trim()).as_bytes());
    Ok(vec![
        "-c".to_string(),
        format!("http.extraheader=Authorization: basic {basic}"),
    ])
}

/// Runs git, in `dir` if given; its output.
fn run_git(auth: &[String], dir: Option<&Path>, args: &[&str]) -> Result<String, String> {
    let mut command = std::process::Command::new("git");
    command.args(auth);
    if let Some(dir) = dir {
        command.arg("-C").arg(dir);
    }
    let out = command
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|e| format!("git is needed for a git context: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(format!(
            "git {}: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// The folder a context stands for: a path, `-` (tar on stdin), an http(s) tarball or a git URL.
/// The second value is a scratch folder to remove afterwards.
pub fn context_dir(ctx: &str) -> Result<(PathBuf, Option<PathBuf>), String> {
    if is_git(ctx) {
        let token = std::env::var_os("ELFO_BUILD_GIT_TOKEN").map(PathBuf::from);
        let (root, dir) = GitSource::parse(ctx).fetch(token.as_deref())?;
        return Ok((root, Some(dir)));
    }
    if ctx == "-" || ctx.starts_with("http://") || ctx.starts_with("https://") {
        let raw = if ctx == "-" {
            let mut b = Vec::new();
            std::io::Read::read_to_end(&mut std::io::stdin(), &mut b).map_err(|e| e.to_string())?;
            b
        } else {
            crate::registry::fetch(ctx)?
        };
        let raw = image::decompress(&raw)?;
        let items =
            tar::read(&raw).map_err(|e| format!("the context is not a tar archive: {e}"))?;
        let dir = scratch("ctx")?;
        extract(&items, &dir)?;
        return Ok((dir.clone(), Some(dir)));
    }
    let p = PathBuf::from(ctx);
    if p.is_file() {
        // A tar file as the context.
        let stored = std::fs::read(&p).map_err(|e| format!("{ctx}: {e}"))?;
        let raw = image::decompress(&stored)?;
        let items =
            tar::read(&raw).map_err(|e| format!("{ctx}: not a folder or a tar archive: {e}"))?;
        let dir = scratch("ctx")?;
        extract(&items, &dir)?;
        return Ok((dir.clone(), Some(dir)));
    }
    if !p.is_dir() {
        return Err(format!(
            "unable to prepare context: path \"{ctx}\" not found"
        ));
    }
    Ok((p, None))
}

/// `local` output: the files of the final image in a folder.
fn write_local(image_tar: &[u8], dest: &Path) -> Result<(), String> {
    let img = image::read_bytes(image_tar)?;
    for n in &img.inputs {
        let to = crate::files::host_join(dest, &n.path)?;
        if to.is_symlink() {
            return Err(format!("{}: will not write through a link", to.display()));
        }
        match n.mode & crate::files::S_IFMT {
            crate::files::S_IFDIR => {
                std::fs::create_dir_all(&to).map_err(|e| format!("{}: {e}", to.display()))?
            }
            crate::files::S_IFREG => {
                if let Some(p) = to.parent() {
                    std::fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))?;
                }
                std::fs::write(&to, &n.data).map_err(|e| format!("{}: {e}", to.display()))?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// The names of the variables of a base image (`pull`: fetched when not in the store).
pub(crate) fn base_env(name: &str, pull: bool) -> Option<Vec<String>> {
    let path = store::find_image(name).or_else(|| {
        pull.then(|| crate::registry::pull(name, crate::registry::Show::Nothing).ok())??;
        store::find_image(name)
    })?;
    let config = image::read_bytes(&std::fs::read(path).ok()?).ok()?.config;
    Some(config.env.into_iter().map(|(k, _)| k).collect())
}

pub fn command(a: &[String]) -> i32 {
    match run(a) {
        Ok(status) => status.into(),
        Err(e) => {
            eprintln!("[loader] {e}");
            1
        }
    }
}

fn run(a: &[String]) -> Result<u8, String> {
    let o = parse(a)?;
    let Some(context) = o.context.clone() else {
        return Err("\"build\" requires exactly 1 argument: PATH | URL | -".into());
    };
    let outputs: Vec<Output> = o.outputs.iter().map(|s| Output::parse(s)).collect();
    if let Some(bad) = outputs.iter().find(|x| !x.known()) {
        return Err(format!("exporter \"{}\" could not be found", bad.kind));
    }
    let to_store = outputs.is_empty() || outputs.iter().any(Output::kept);
    // `name=` of an output is one more tag; `push=true` and `type=registry` push.
    let mut tags = o.tags.clone();
    for x in &outputs {
        for n in &x.names {
            if !tags.contains(n) {
                tags.push(n.clone());
            }
        }
    }
    let pushed = o.push || outputs.iter().any(|x| x.push);
    if pushed && tags.is_empty() {
        return Err("tag is needed when pushing to registry".into());
    }
    let (ctx, temp) = context_dir(&context)?;
    let result = (|| {
        let text = match o.file.as_deref() {
            Some("-") => {
                let mut s = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut s)
                    .map_err(|e| e.to_string())?;
                s
            }
            Some(f) => {
                let p = Path::new(f);
                let p = if p.is_file() || p.is_absolute() {
                    p.to_path_buf()
                } else {
                    ctx.join(f)
                };
                std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?
            }
            None => {
                let p = ["Dockerfile", "dockerfile"]
                    .iter()
                    .map(|n| ctx.join(n))
                    .find(|p| p.is_file())
                    .unwrap_or_else(|| ctx.join("Dockerfile"));
                std::fs::read_to_string(&p)
                    .map_err(|e| format!("failed to read dockerfile: {}: {e}", p.display()))?
            }
        };
        let file = o
            .file
            .as_deref()
            .filter(|f| *f != "-")
            .unwrap_or("Dockerfile");
        // A frontend of its own reads the file its way: its requests are its to answer.
        let frontend = dockerfile::gateway::frontend_of(&text, &o.args);
        let call = o.call.as_deref().filter(|r| *r != "build");
        if let Some(request) = call.filter(|_| frontend.is_none()) {
            let answer = dockerfile::lint::call(
                request,
                &text,
                file,
                &o.args,
                o.target.as_deref(),
                &|name| base_env(name, true),
            )?;
            if request == "outline" || request == "targets" || !o.quiet {
                print!("{}", answer.text);
            }
            return Ok(answer.status);
        }
        // Secrets read from the environment (`env=NAME`) become files for the build.
        let mut secrets = Vec::new();
        for (id, src) in &o.secrets {
            if let Some(var) = src.to_str().and_then(|s| s.strip_prefix("env:")) {
                let v = std::env::var(var)
                    .map_err(|_| format!("--secret {id}: variable {var} is not set"))?;
                let f = scratch("secret")?.join(id);
                std::fs::write(&f, v).map_err(|e| e.to_string())?;
                secrets.push((id.clone(), f));
            } else {
                if !src.is_file() {
                    return Err(format!("--secret {id}: {} is not a file", src.display()));
                }
                secrets.push((id.clone(), src.clone()));
            }
        }
        let mut ssh = Vec::new();
        for (id, from) in &o.ssh {
            ssh.push((id.clone(), agent_pipe(id, from)?));
        }
        // `<Dockerfile>.dockerignore` beside the Dockerfile replaces the context's rules.
        let ignore = [Path::new(file).to_path_buf(), ctx.join(file)]
            .iter()
            .find(|p| p.is_file())
            .map(|p| {
                let mut name = p.clone().into_os_string();
                name.push(".dockerignore");
                PathBuf::from(name)
            })
            .filter(|p| p.is_file());
        let main_name = tags.first().map(|t| store::name_full(t));
        let mut to: Vec<remote::Spec> = o.cache_to.iter().map(|s| remote::Spec::parse(s)).collect();
        if o.args
            .iter()
            .any(|(k, v)| k == "BUILDKIT_INLINE_CACHE" && v != "0")
        {
            to.push(remote::Spec::parse("type=inline"));
        }
        // A cache is shared with BuildKit through the LLB of a Dockerfile frontend.
        let cached = (!o.no_cache && !o.cache_from.is_empty()) || !to.is_empty();
        let pinned = match cached && frontend.is_none() {
            true => dockerfile::cache_frontend(),
            false => None,
        };
        let cache = dockerfile::Cache {
            keyed: cached && (frontend.is_some() || pinned.is_some()),
            frontend: pinned,
            buildkit: Default::default(),
            off: o.no_cache,
            off_stages: o.no_cache_stages.clone(),
            inline: to.iter().any(|s| s.kind == "inline"),
            used: Default::default(),
            shipped: Default::default(),
            materials: Default::default(),
        };
        if !o.no_cache {
            for spec in o.cache_from.iter().map(|s| remote::Spec::parse(s)) {
                import_cache(&spec, &cache);
            }
        }
        // As buildx does, an image that is kept or pushed gets the minimal provenance.
        let mut wanted = attest::Wanted::default();
        let unasked = std::env::var("BUILDX_NO_DEFAULT_ATTESTATIONS").is_ok_and(|v| v != "0");
        if (to_store || pushed) && !unasked {
            wanted.flag("--provenance", "mode=min")?;
        }
        for (flag, value) in &o.attest {
            wanted.flag(flag, value)?;
        }
        let started = now();
        crate::progress::dockerfile(o.file.as_deref().unwrap_or("Dockerfile"));
        let request = dockerfile::Request {
            text: &text,
            context: &ctx,
            args: o.args.clone(),
            target: o.target.clone(),
            labels: o.labels.clone(),
            pull: o.pull,
            secrets,
            ssh,
            contexts: o.contexts.clone(),
            ignore,
            cache: &cache,
            run_flags: o.run_flags.clone(),
            allow: o.allow.clone(),
            quiet: o.quiet,
        };
        if let (Some(wanted), Some(line)) = (call, &frontend) {
            let (text, status) = dockerfile::gateway::call(&request, line, wanted)?;
            print!("{text}");
            return Ok(status);
        }
        let mut tar = dockerfile::build(&request, main_name.as_deref())?;
        // The checks `docker build` runs along the way; `error=true` makes them the end of it.
        let env_of = |name: &str| base_env(name, false);
        let (warnings, fatal) = match frontend {
            Some(_) => (Vec::new(), false),
            None => dockerfile::lint::check(&text, &o.args, &env_of),
        };
        if fatal && !warnings.is_empty() {
            let shown: String = warnings
                .iter()
                .map(|w| dockerfile::lint::show(w, file, &text))
                .collect();
            return Err(format!("lint violation found for rules:\n{shown}"));
        }
        let mut predicates = Vec::new();
        if let Some(generator) = &wanted.sbom {
            predicates.extend(scan(&request, generator)?);
        }
        if let Some(p) = &wanted.provenance {
            let facts = attest::Facts {
                dockerfile: text.clone(),
                source: file.to_string(),
                target: o.target.clone().unwrap_or_default(),
                args: o.args.clone(),
                materials: cache.materials.borrow().clone(),
                started,
                finished: now(),
            };
            let (kind, predicate) = attest::provenance(p, &facts);
            predicates.push((kind.to_string(), predicate));
        }
        let mut statements = Vec::new();
        if !predicates.is_empty() {
            (tar, statements) = attest::attach(&tar, &predicates, main_name.as_deref())?;
        }
        for spec in &to {
            export_cache(spec, &cache)?;
        }
        let id = image::read_bytes(&tar)?.id;
        if to_store {
            if tags.is_empty() {
                store::keep(&store::untagged(&id), &tar)?;
            }
            for t in &tags {
                store::keep(t, &tar)?;
            }
        }
        for x in &outputs {
            let dest = x.dest.as_str();
            let write = |data: &[u8]| {
                if dest.is_empty() || dest == "-" {
                    std::io::Write::write_all(&mut std::io::stdout(), data)
                        .map_err(|e| e.to_string())
                } else {
                    std::fs::write(dest, data).map_err(|e| format!("{dest}: {e}"))
                }
            };
            match x.kind.as_str() {
                "oci" => write(&tar)?,
                "docker" if !dest.is_empty() => write(&tar)?,
                // The files of the image, not the image.
                "tar" => {
                    let mut files = image::read_bytes(&tar)?.inputs;
                    files.extend(statement_nodes(&statements));
                    write(&image::layer_of(&files))?;
                }
                "local" => {
                    let d = if dest.is_empty() { "." } else { dest };
                    std::fs::create_dir_all(d).map_err(|e| format!("{d}: {e}"))?;
                    write_local(&tar, Path::new(d))?;
                    write_statements(&statements, Path::new(d))?;
                }
                _ => {}
            }
        }
        if let Some(f) = &o.iidfile {
            std::fs::write(f, format!("sha256:{id}")).map_err(|e| format!("{f}: {e}"))?;
        }
        if o.quiet {
            println!("sha256:{id}");
        } else {
            eprintln!("[loader] writing image sha256:{id}");
            for t in &tags {
                eprintln!("[loader] naming to {}", store::name_full(t));
            }
        }
        if pushed {
            for t in &tags {
                crate::registry::push(t)?;
            }
        }
        if !o.quiet && !warnings.is_empty() {
            let many = if warnings.len() > 1 { "s" } else { "" };
            eprintln!(
                "\n {} warning{many} found (use --check to expand):",
                warnings.len()
            );
            for w in &warnings {
                eprintln!(" - {}: {} (line {})", w.rule, w.detail, w.start);
            }
        }
        Ok(0)
    })();
    if let Some(t) = temp {
        let _ = std::fs::remove_dir_all(t);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_local_name_that_starts_with_http_is_a_file() {
        assert!(is_url("https://example.com/a.tar"));
        assert!(is_url("http://example.com/a"));
        assert!(!is_url("httpd.conf"));
        assert!(!is_url("http-proxy/cfg"));
    }

    #[test]
    fn a_git_source_that_looks_like_an_option_is_refused() {
        let hostile = GitSource::parse("https://example.com/r.git#--upload-pack=x");
        assert!(hostile.fetch(None).is_err());
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_string()).collect()
    }

    #[test]
    fn flags_are_parsed_like_docker() {
        let o = parse(&s(&[
            "-t",
            "a:1",
            "--tag=b",
            "--build-arg",
            "K=V",
            "--label",
            "x=y",
            "--pull",
            "-q",
            "--no-cache",
            ".",
        ]))
        .unwrap();
        assert_eq!(o.tags, ["a:1", "b"]);
        assert_eq!(o.args, [("K".to_string(), "V".to_string())]);
        assert_eq!(o.labels, [("x".to_string(), "y".to_string())]);
        assert!(o.pull && o.quiet);
        assert_eq!(o.context.as_deref(), Some("."));
        assert!(parse(&s(&["--platform", "linux/arm64", "."])).is_err());
        assert!(parse(&s(&["--nope", "."])).is_err());
        assert!(parse(&s(&["a", "b"])).is_err());
    }
}
