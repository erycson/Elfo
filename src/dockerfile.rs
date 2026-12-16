//! `build` of a Dockerfile. Each stage's file system lives in memory; `RUN` runs Elfo itself on
//! top of it (without AppContainer, as the Docker build runs as root) and whatever the process
//! left in RAM comes back as the new state. The result is a single-layer image.

use crate::files::{S_IFDIR, S_IFMT, S_IFREG};
use crate::image::{self, Config, Node};
use crate::store;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

type Nodes = BTreeMap<String, Node>;

#[derive(Clone)]
struct Stage {
    name: Option<String>,
    nodes: Nodes,
    cfg: Config,
    shell: Vec<String>,
    /// Visible ARG and ENV (ENV wins).
    args: BTreeMap<String, String>,
    /// Stands for everything the stage is made of so far: the build cache is found by it.
    key: String,
}

/// Where the results of `RUN` are looked for and kept.
#[derive(Default)]
pub struct Cache {
    /// `--no-cache`: every `RUN` runs again.
    pub off: bool,
    /// `--no-cache-filter`: stages whose `RUN`s run again.
    pub off_stages: Vec<String>,
    /// `--cache-from type=local` folders.
    pub from: Vec<PathBuf>,
    /// The entries used or made, for `--cache-to`.
    pub used: std::cell::RefCell<Vec<String>>,
}

pub struct Request<'a> {
    pub text: &'a str,
    pub context: &'a Path,
    pub args: Vec<(String, String)>,
    pub target: Option<String>,
    /// `--label` of the build: added to the final image.
    pub labels: Vec<(String, String)>,
    /// `--pull`: ask the registry for the base images even if they are stored.
    pub pull: bool,
    /// `--secret id=..,src=..`: (id, file) for `RUN --mount=type=secret`.
    pub secrets: Vec<(String, PathBuf)>,
    /// `--build-context name=path|docker-image://ref`: extra sources for `COPY --from=name` and `FROM name`.
    pub contexts: Vec<(String, String)>,
    pub cache: &'a Cache,
    /// `run` options of each `RUN`: `--network`, `--add-host`, `--shm-size`, `--ulimit`.
    pub run_flags: Vec<String>,
    pub quiet: bool,
}

/// One here-document of an instruction: `<<EOF`, `<<-EOF`, `<<"EOF"`.
#[derive(Debug, Clone, PartialEq)]
struct Heredoc {
    name: String,
    body: String,
    /// Quoted delimiter: the body is not expanded.
    quoted: bool,
}

/// The markers `<<[-]["']NAME["']` of one line (not `<<<`).
fn heredoc_markers(line: &str) -> Vec<(String, bool, bool)> {
    let c: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 < c.len() {
        if c[i] == '<'
            && c[i + 1] == '<'
            && c.get(i + 2) != Some(&'<')
            && (i == 0 || c[i - 1] != '<')
        {
            let mut j = i + 2;
            let strip = c.get(j) == Some(&'-');
            if strip {
                j += 1;
            }
            let quote = matches!(c.get(j), Some('"' | '\''));
            if quote {
                j += 1;
            }
            let start = j;
            while j < c.len() && (c[j].is_alphanumeric() || c[j] == '_') {
                j += 1;
            }
            if j > start {
                out.push((c[start..j].iter().collect(), strip, quote));
            }
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

/// Splits the text of an instruction with here-documents into its first line and its bodies.
fn heredocs(rest: &str) -> (String, Vec<Heredoc>) {
    let mut lines = rest.split('\n');
    let first = lines.next().unwrap_or("").to_string();
    let rest_lines: Vec<&str> = lines.collect();
    let mut at = 0;
    let mut docs = Vec::new();
    for (name, strip, quoted) in heredoc_markers(&first) {
        let mut body = Vec::new();
        while at < rest_lines.len() {
            let l = rest_lines[at];
            at += 1;
            let check = if strip { l.trim_start_matches('\t') } else { l };
            if check.trim_end() == name {
                break;
            }
            body.push(if strip { l.trim_start_matches('\t') } else { l });
        }
        let mut text = body.join("\n");
        if !body.is_empty() {
            text.push('\n');
        }
        docs.push(Heredoc {
            name,
            body: text,
            quoted,
        });
    }
    (first, docs)
}

/// Joins lines ending in the escape character and discards comments and blank lines. Honors the
/// parser directive `# escape=` and takes the here-documents of RUN, COPY and ADD along.
fn instructions(text: &str) -> Vec<(String, String)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut escape = '\\';
    let mut at = 0;
    while at < lines.len() {
        let Some(d) = lines[at].trim().strip_prefix('#') else {
            break;
        };
        let Some((k, v)) = d.split_once('=') else {
            break;
        };
        let k = k.trim().to_ascii_lowercase();
        if !matches!(k.as_str(), "syntax" | "escape" | "check") {
            break;
        }
        if k == "escape" {
            escape = v.trim().chars().next().unwrap_or('\\');
        }
        at += 1;
    }
    let mut output = Vec::new();
    let mut current = String::new();
    while at < lines.len() {
        let l = lines[at].trim_end();
        at += 1;
        if current.is_empty() && (l.trim().is_empty() || l.trim_start().starts_with('#')) {
            continue;
        }
        if !current.is_empty() && l.trim_start().starts_with('#') {
            continue;
        }
        if let Some(without) = l.strip_suffix(escape) {
            current.push_str(without);
            current.push(' ');
            continue;
        }
        current.push_str(l);
        let t = current.trim().to_string();
        current.clear();
        let (p, r) = t.split_once(char::is_whitespace).unwrap_or((&t, ""));
        let inst = p.to_uppercase();
        let mut rest = r.trim().to_string();
        if matches!(inst.as_str(), "RUN" | "COPY" | "ADD") {
            for (name, strip, _) in heredoc_markers(&rest) {
                rest.push('\n');
                while at < lines.len() {
                    let l = lines[at];
                    at += 1;
                    rest.push_str(l);
                    rest.push('\n');
                    let check = if strip { l.trim_start_matches('\t') } else { l };
                    if check.trim_end() == name {
                        break;
                    }
                }
                // Several markers share the same trailing block: the next one starts after this body.
                rest.pop();
            }
        }
        output.push((inst, rest));
    }
    if !current.trim().is_empty() {
        let t = current.trim().to_string();
        let (p, r) = t.split_once(char::is_whitespace).unwrap_or((&t, ""));
        output.push((p.to_uppercase(), r.trim().to_string()));
    }
    output
}

/// Expande `$VAR`, `${VAR}`, `${VAR:-x}` e `${VAR:+x}`.
fn expand(s: &str, vars: &BTreeMap<String, String>) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut o = String::new();
    let mut i = 0;
    while i < c.len() {
        if c[i] == '\\' && c.get(i + 1) == Some(&'$') {
            o.push('$');
            i += 2;
        } else if c[i] == '$' && c.get(i + 1) == Some(&'{') {
            let Some(f) = c[i..].iter().position(|&x| x == '}') else {
                o.push(c[i]);
                i += 1;
                continue;
            };
            let inside: String = c[i + 2..i + f].iter().collect();
            let (name, mode, alt) = if let Some((n, a)) = inside.split_once(":-") {
                (n, 1, a)
            } else if let Some((n, a)) = inside.split_once(":+") {
                (n, 2, a)
            } else {
                (inside.as_str(), 0, "")
            };
            let v = vars.get(name).filter(|v| !v.is_empty());
            match (mode, v) {
                (1, None) => o.push_str(&expand(alt, vars)),
                (2, Some(_)) => o.push_str(&expand(alt, vars)),
                (2, None) => {}
                (_, Some(v)) => o.push_str(v),
                _ => {}
            }
            i += f + 1;
        } else if c[i] == '$' && c.get(i + 1).is_some_and(|x| x.is_alphabetic() || *x == '_') {
            let mut j = i + 1;
            while j < c.len() && (c[j].is_alphanumeric() || c[j] == '_') {
                j += 1;
            }
            let name: String = c[i + 1..j].iter().collect();
            o.push_str(vars.get(&name).map_or("", String::as_str));
            i = j;
        } else {
            o.push(c[i]);
            i += 1;
        }
    }
    o
}

/// Splits into words honoring single quotes, double quotes and backslash.
fn split_words(s: &str) -> Vec<String> {
    let mut v = Vec::new();
    let mut p = String::new();
    let mut has = false;
    let mut quote: Option<char> = None;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match (quote, c) {
            (None, '\'' | '"') => {
                quote = Some(c);
                has = true;
            }
            (Some(q), x) if x == q => quote = None,
            (Some('\''), x) => p.push(x),
            (_, '\\') => {
                if let Some(n) = it.next() {
                    p.push(n);
                }
                has = true;
            }
            (None, x) if x.is_whitespace() => {
                if has || !p.is_empty() {
                    v.push(std::mem::take(&mut p));
                    has = false;
                }
            }
            (_, x) => p.push(x),
        }
    }
    if has || !p.is_empty() {
        v.push(p);
    }
    v
}

/// Exec form (`["a","b"]`) or shell form.
fn command(r: &str, shell: &[String]) -> Vec<String> {
    if r.starts_with('[')
        && let Ok(v) = serde_json::from_str::<Vec<String>>(r)
    {
        return v;
    }
    let mut c = shell.to_vec();
    c.push(r.to_string());
    c
}

/// `HEALTHCHECK [--interval=..] [--timeout=..] [--start-period=..] [--retries=N] CMD ...` or `NONE`.
fn healthcheck(rest: &str, shell: &[String]) -> Result<Option<crate::health::Health>, String> {
    use crate::health::{Health, duration};
    let mut r = rest.trim();
    if r == "NONE" {
        return Ok(None);
    }
    let mut s = Health::new(Vec::new());
    while let Some(f) = r.strip_prefix("--") {
        let (option, after) = f
            .split_once(char::is_whitespace)
            .ok_or("HEALTHCHECK without CMD")?;
        let (k, v) = option
            .split_once('=')
            .ok_or("HEALTHCHECK: option without a value")?;
        match k {
            "interval" => s.interval = duration(v)?,
            "timeout" => s.time = duration(v)?,
            "start-period" => s.start = duration(v)?,
            "start-interval" => s.start_interval = duration(v)?,
            "retries" => s.attempts = v.parse().map_err(|_| "HEALTHCHECK: invalid --retries")?,
            _ => return Err(format!("HEALTHCHECK: unknown option: --{k}")),
        }
        r = after.trim_start();
    }
    let cmd = r
        .strip_prefix("CMD")
        .ok_or("HEALTHCHECK needs CMD or NONE")?
        .trim();
    if cmd.is_empty() {
        return Err("HEALTHCHECK CMD without a command".to_string());
    }
    s.test = command(cmd, shell);
    Ok(Some(s))
}

fn parent(c: &str) -> &str {
    match c.rfind('/') {
        Some(0) | None => "/",
        Some(i) => &c[..i],
    }
}

fn dirs_until(nodes: &mut Nodes, path: &str) {
    let mut acc = String::new();
    for p in path.split('/').filter(|p| !p.is_empty()) {
        acc.push('/');
        acc.push_str(p);
        nodes.entry(acc.clone()).or_insert(Node {
            path: acc.clone(),
            mode: S_IFDIR | 0o755,
            uid: 0,
            gid: 0,
            data: Default::default(),
        });
    }
}

fn put(
    nodes: &mut Nodes,
    path: &str,
    mode: u32,
    uid: u32,
    gid: u32,
    data: std::borrow::Cow<'static, [u8]>,
) {
    dirs_until(nodes, parent(path));
    nodes.insert(
        path.to_string(),
        Node {
            path: path.to_string(),
            mode,
            uid,
            gid,
            data,
        },
    );
}

fn normalize(c: &str) -> String {
    let mut p: Vec<&str> = Vec::new();
    for x in c.split('/') {
        match x {
            "" | "." => {}
            ".." => {
                p.pop();
            }
            x => p.push(x),
        }
    }
    format!("/{}", p.join("/"))
}

/// `*`, `?` and (with `**`) anything; without `**` the `*` does not cross `/`.
fn glob_match(pattern: &[char], s: &[char]) -> bool {
    match pattern.first() {
        None => s.is_empty(),
        Some('*') if pattern.get(1) == Some(&'*') => {
            let rest = if pattern.get(2) == Some(&'/') {
                &pattern[3..]
            } else {
                &pattern[2..]
            };
            (0..=s.len()).any(|i| glob_match(rest, &s[i..]))
        }
        Some('*') => (0..=s.len())
            .take_while(|&i| i == 0 || s[i - 1] != '/')
            .any(|i| glob_match(&pattern[1..], &s[i..])),
        Some('?') => !s.is_empty() && s[0] != '/' && glob_match(&pattern[1..], &s[1..]),
        Some(c) => s.first() == Some(c) && glob_match(&pattern[1..], &s[1..]),
    }
}

fn glob_match_text(pattern: &str, s: &str) -> bool {
    glob_match(
        &pattern.chars().collect::<Vec<_>>(),
        &s.chars().collect::<Vec<_>>(),
    )
}

struct Ignore(Vec<(bool, String)>);

impl Ignore {
    fn read(context: &Path) -> Ignore {
        let t = std::fs::read_to_string(context.join(".dockerignore")).unwrap_or_default();
        Ignore(
            t.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(|l| match l.strip_prefix('!') {
                    Some(r) => (true, r.trim_matches('/').to_string()),
                    None => (false, l.trim_matches('/').to_string()),
                })
                .collect(),
        )
    }

    /// The last pattern that matches the path (or one of its parents) decides.
    fn is_ignored(&self, rel: &str) -> bool {
        let mut ignored = false;
        for (deny, pattern) in &self.0 {
            let mut p = rel;
            loop {
                if glob_match_text(pattern, p) {
                    ignored = !deny;
                    break;
                }
                match p.rfind('/') {
                    Some(i) => p = &p[..i],
                    None => break,
                }
            }
        }
        ignored
    }
}

/// `COPY --parents` pivot: `a/./b/c` copies `b/c` below the destination. Returns the source without
/// the marker and how many leading path segments are dropped (0 without a marker).
fn parents_split(src: &str) -> (String, usize) {
    match src.split_once("/./") {
        Some((a, b)) => (
            format!("{a}/{b}"),
            a.split('/').filter(|x| !x.is_empty()).count(),
        ),
        None => (src.to_string(), 0),
    }
}

/// The path below the destination for `--parents`: the hit without its dropped leading segments.
fn parents_tail(rel: &str, skip: usize) -> String {
    rel.split('/')
        .filter(|x| !x.is_empty())
        .skip(skip)
        .collect::<Vec<_>>()
        .join("/")
}

fn is_executable(data: &[u8]) -> bool {
    data.starts_with(b"#!") || data.starts_with(b"\x7fELF")
}

/// Copies the host folder or file into the stage. `dest_dir`: the destination is a folder.
fn host_copy(
    nodes: &mut Nodes,
    origin: &Path,
    rel: &str,
    dest: &str,
    owner: (u32, u32),
    ign: &Ignore,
) -> Result<(), String> {
    let meta = std::fs::metadata(origin).map_err(|e| format!("{}: {e}", origin.display()))?;
    if meta.is_dir() {
        dirs_until(nodes, dest);
        if let Some(n) = nodes.get_mut(dest) {
            n.uid = owner.0;
            n.gid = owner.1;
        }
        let mut children: Vec<_> = std::fs::read_dir(origin)
            .map_err(|e| format!("{}: {e}", origin.display()))?
            .filter_map(Result::ok)
            .collect();
        children.sort_by_key(std::fs::DirEntry::file_name);
        for f in children {
            let name = f.file_name().to_string_lossy().into_owned();
            let r = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            if ign.is_ignored(&r) {
                continue;
            }
            host_copy(
                nodes,
                &f.path(),
                &r,
                &format!("{}/{name}", dest.trim_end_matches('/')),
                owner,
                ign,
            )?;
        }
    } else {
        let data = std::fs::read(origin).map_err(|e| format!("{}: {e}", origin.display()))?;
        let mode = if is_executable(&data) { 0o755 } else { 0o644 };
        put(nodes, dest, S_IFREG | mode, owner.0, owner.1, data.into());
    }
    Ok(())
}

/// Copies from another stage or image: the node and everything under it.
fn copy_of_nodes(
    destination: &mut Nodes,
    from: &Nodes,
    src: &str,
    dest: &str,
    owner: Option<(u32, u32)>,
) -> Result<(), String> {
    let src = normalize(src);
    let root = from.get(&src);
    if root.is_none() && src != "/" {
        return Err(format!("COPY --from: {src} does not exist"));
    }
    let is_dir = src == "/" || root.is_some_and(|n| n.mode & S_IFMT == S_IFDIR);
    if !is_dir {
        let n = root.expect("exists");
        put(
            destination,
            dest,
            n.mode,
            owner.map_or(n.uid, |d| d.0),
            owner.map_or(n.gid, |d| d.1),
            n.data.clone(),
        );
        return Ok(());
    }
    dirs_until(destination, dest);
    let prefix = if src == "/" {
        "/".to_string()
    } else {
        format!("{src}/")
    };
    for (c, n) in from.range(prefix.clone()..) {
        let Some(rest) = c.strip_prefix(&prefix) else {
            break;
        };
        let new = format!("{}/{rest}", dest.trim_end_matches('/'));
        put(
            destination,
            &new,
            n.mode,
            owner.map_or(n.uid, |d| d.0),
            owner.map_or(n.gid, |d| d.1),
            n.data.clone(),
        );
    }
    Ok(())
}

/// Resolves `--chown=user:group` (number or name from the stage's /etc/passwd and /etc/group).
fn resolve_owner(nodes: &Nodes, s: &str) -> Result<(u32, u32), String> {
    let (u, g) = s.split_once(':').unwrap_or((s, s));
    let search = |file: &str, name: &str| -> Result<u32, String> {
        if let Ok(n) = name.parse() {
            return Ok(n);
        }
        let t = nodes
            .get(file)
            .map(|n| String::from_utf8_lossy(&n.data).into_owned())
            .unwrap_or_default();
        t.lines()
            .filter_map(|l| {
                let c: Vec<&str> = l.split(':').collect();
                (c.first() == Some(&name)).then(|| c.get(2)?.parse().ok())?
            })
            .next()
            .ok_or_else(|| format!("{name}: does not exist in {file}"))
    };
    let uid = search("/etc/passwd", u)?;
    let gid = if s.contains(':') || u.parse::<u32>().is_err() {
        search("/etc/group", g).or(Ok::<u32, String>(uid))?
    } else {
        uid
    };
    Ok((uid, gid))
}

fn list_with_glob(context: &Path, default: &str) -> Vec<String> {
    let comps: Vec<&str> = default
        .trim_start_matches("./")
        .split('/')
        .filter(|c| !c.is_empty())
        .collect();
    let mut current = vec![String::new()];
    for c in comps {
        let mut next = Vec::new();
        for base in &current {
            if c.contains(['*', '?']) {
                if let Ok(rd) = std::fs::read_dir(context.join(base)) {
                    let mut names: Vec<String> = rd
                        .filter_map(Result::ok)
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .collect();
                    names.sort();
                    for n in names {
                        if glob_match_text(c, &n) {
                            next.push(if base.is_empty() {
                                n
                            } else {
                                format!("{base}/{n}")
                            });
                        }
                    }
                }
            } else {
                next.push(if base.is_empty() {
                    c.to_string()
                } else {
                    format!("{base}/{c}")
                });
            }
        }
        current = next;
    }
    current
}

/// A base image: its files, configuration and id.
fn load_image(name: &str, pull: bool) -> Result<(Nodes, Config, String), String> {
    if pull && name != "scratch" {
        eprintln!("[loader] {name}: pulling");
        // A failed pull is not fatal when the image is stored.
        if let Err(e) = crate::registry::pull(name, crate::registry::Show::Nothing)
            && store::find_image(name).is_none()
        {
            return Err(e);
        }
    }
    let path = match store::find_image(name) {
        Some(p) => p,
        None => {
            eprintln!("[loader] {name} is not in the store: pulling");
            crate::registry::pull(name, crate::registry::Show::Nothing)?;
            store::find_image(name).ok_or("the pulled image vanished from the store")?
        }
    };
    let img = image::read(&path)?;
    Ok((
        img.inputs
            .into_iter()
            .map(|n| (n.path.clone(), n))
            .collect(),
        img.config,
        img.id,
    ))
}

/// What `--build-context name=value` stands for: an image (`docker-image://ref`) or a folder.
fn named_context(value: &str, pull: bool) -> Result<(Nodes, Config, String), String> {
    if let Some(r) = value.strip_prefix("docker-image://") {
        return load_image(r, pull);
    }
    fn walk(nodes: &mut Nodes, dir: &Path, guest: &str) -> Result<(), String> {
        for e in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
            let e = e.map_err(|e| e.to_string())?;
            let name = e.file_name().to_string_lossy().to_string();
            let at = format!("{}/{name}", guest.trim_end_matches('/'));
            let ft = e.file_type().map_err(|e| e.to_string())?;
            if ft.is_dir() {
                put(nodes, &at, S_IFDIR | 0o755, 0, 0, Default::default());
                walk(nodes, &e.path(), &at)?;
            } else if ft.is_file() {
                let data = std::fs::read(e.path()).map_err(|er| format!("{at}: {er}"))?;
                put(nodes, &at, S_IFREG | 0o644, 0, 0, data.into());
            }
        }
        Ok(())
    }
    let mut nodes = Nodes::new();
    walk(&mut nodes, Path::new(value), "")?;
    let all: Vec<Node> = nodes.values().cloned().collect();
    let id = crate::build_cache::digest(&all);
    Ok((nodes, Config::default(), id))
}

fn extract_tar(nodes: &mut Nodes, data: &[u8], dest: &str) -> Result<(), String> {
    let raw = image::decompress(data)?;
    let items = crate::tar::read(&raw)?;
    let mut map = Nodes::new();
    image::apply_layer(&items, &mut map)?;
    dirs_until(nodes, dest);
    for (c, n) in map {
        let new = format!("{}{}", dest.trim_end_matches('/'), c);
        put(nodes, &new, n.mode, n.uid, n.gid, n.data);
    }
    Ok(())
}

static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// `RUN`: Elfo runs the command on the stage and what was left in RAM becomes the new state.
fn run(e: &mut Stage, args: Vec<String>, flags: &[String]) -> Result<(), String> {
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = store::home()
        .join("tmp")
        .join(format!("build-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|er| format!("{}: {er}", dir.display()))?;
    let mut cfg = e.cfg.clone();
    cfg.entrypoint = args;
    cfg.cmd = Vec::new();
    for (k, v) in &e.args {
        if !cfg.env.iter().any(|(c, _)| c == k) {
            cfg.env.push((k.clone(), v.clone()));
        }
    }
    let nodes: Vec<Node> = e.nodes.values().cloned().collect();
    let img = dir.join("img.tar");
    let output = dir.join("layer.tar");
    std::fs::write(&img, image::pack(&image::layer_of(&nodes), &cfg, None))
        .map_err(|er| er.to_string())?;
    let exe = std::env::current_exe().map_err(|er| er.to_string())?;
    let status = std::process::Command::new(exe)
        .arg("run")
        // With run options a container is recorded; a build keeps none.
        .arg("--rm")
        .args(flags)
        .arg(&img)
        .env("ELFO_SANDBOX", "0")
        .env("ELFO_DUMP", &output)
        .status()
        .map_err(|er| format!("RUN: {er}"))?;
    let result = (|| {
        if !status.success() {
            return Err(format!(
                "RUN: the command exited with {}",
                status.code().unwrap_or(-1)
            ));
        }
        let layer = std::fs::read(&output).map_err(|er| format!("RUN: no result ({er})"))?;
        let items = crate::tar::read(&layer)?;
        let mut new = Nodes::new();
        image::apply_layer(&items, &mut new)?;
        for (c, n) in &e.nodes {
            if c == "/dev" || c == "/proc" || c.starts_with("/dev/") || c.starts_with("/proc/") {
                new.insert(c.clone(), n.clone());
            }
        }
        e.nodes = new;
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// Executes the Dockerfile and returns the final stage's image (tar).
pub fn build(p: &Request, name: Option<&str>) -> Result<Vec<u8>, String> {
    let ins = instructions(p.text);
    let ign = Ignore::read(p.context);
    let mut globals: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in [
        ("TARGETPLATFORM", "linux/amd64"),
        ("TARGETOS", "linux"),
        ("TARGETARCH", "amd64"),
        ("TARGETVARIANT", ""),
        ("BUILDPLATFORM", "linux/amd64"),
        ("BUILDOS", "linux"),
        ("BUILDARCH", "amd64"),
        ("BUILDVARIANT", ""),
    ] {
        globals.insert(k.to_string(), v.to_string());
    }
    for (k, v) in &p.args {
        globals.insert(k.clone(), v.clone());
    }
    let mut stages: Vec<Stage> = Vec::new();
    let mut current: Option<Stage> = None;
    let mut stopped = false;
    let found = |stages: &[Stage], current: &Option<Stage>, ref_: &str| -> Option<Nodes> {
        if let Ok(i) = ref_.parse::<usize>() {
            return stages.get(i).map(|s| s.nodes.clone());
        }
        stages
            .iter()
            .chain(current.iter())
            .find(|s| s.name.as_deref() == Some(ref_))
            .map(|s| s.nodes.clone())
    };
    let mut queue: std::collections::VecDeque<(String, String)> = ins.into();
    let mut num = 0usize;
    while let Some((inst, rest)) = queue.pop_front() {
        let (inst, rest) = (&inst, &rest);
        num += 1;
        let num = num - 1;
        let ctx = |e: String| format!("Dockerfile, instruction {} ({inst}): {e}", num + 1);
        if inst == "ARG" && current.is_none() {
            for w in split_words(rest) {
                let (k, d) = w.split_once('=').unwrap_or((&w, ""));
                if !w.contains('=') && globals.contains_key(k) {
                    continue;
                }
                globals
                    .entry(k.to_string())
                    .or_insert_with(|| d.to_string());
                if w.contains('=') && !p.args.iter().any(|(a, _)| a == k) {
                    globals.insert(k.to_string(), d.to_string());
                }
            }
            continue;
        }
        if inst == "FROM" {
            if let Some(s) = current.take() {
                let target_ok = p
                    .target
                    .as_deref()
                    .is_some_and(|a| s.name.as_deref() == Some(a));
                stages.push(s);
                if target_ok {
                    stopped = true;
                    break;
                }
            }
            let ex = expand(rest, &globals);
            let mut words = split_words(&ex);
            words.retain(|x| !x.starts_with("--platform"));
            let (base, name_state) = match words.as_slice() {
                [b] => (b.clone(), None),
                [b, a, n] if a.eq_ignore_ascii_case("as") => (b.clone(), Some(n.clone())),
                _ => return Err(ctx("invalid FROM".into())),
            };
            let (nodes, cfg, key) = if base == "scratch" {
                (Nodes::new(), Config::default(), "scratch".to_string())
            } else if let Some(n) = found(&stages, &None, &base) {
                let of = base.parse::<usize>().ok();
                let s = stages
                    .iter()
                    .enumerate()
                    .find(|(i, s)| of == Some(*i) || s.name.as_deref() == Some(&base))
                    .map(|(_, s)| s);
                let c = s.map(|s| s.cfg.clone()).unwrap_or_default();
                (n, c, s.map(|s| s.key.clone()).unwrap_or_default())
            } else if let Some((_, v)) = p.contexts.iter().find(|(k, _)| *k == base) {
                named_context(v, p.pull).map_err(&ctx)?
            } else {
                load_image(&base, p.pull).map_err(&ctx)?
            };
            let mut args = globals.clone();
            for (k, v) in &cfg.env {
                args.insert(k.clone(), v.clone());
            }
            current = Some(Stage {
                name: name_state,
                nodes,
                cfg,
                shell: vec!["/bin/sh".into(), "-c".into()],
                args,
                key,
            });
            // What the base image asked to run when something is built on it (ONBUILD).
            if let Some(s) = current.as_mut() {
                let triggers = std::mem::take(&mut s.cfg.onbuild);
                for t in triggers.iter().rev() {
                    let (i, r) = t.split_once(char::is_whitespace).unwrap_or((t, ""));
                    queue.push_front((i.to_ascii_uppercase(), r.trim().to_string()));
                }
            }
            continue;
        }
        let Some(e) = current.as_mut() else {
            return Err(ctx("the instruction comes before the first FROM".into()));
        };
        e.cfg.history.push(image::History {
            created_by: format!("{inst} {rest}"),
            empty_layer: !matches!(inst.as_str(), "RUN" | "COPY" | "ADD"),
            ..image::History::default()
        });
        // Every instruction is part of what comes after it.
        let parent = e.key.clone();
        e.key = crate::build_cache::key(&[&parent, inst, rest]);
        match inst.as_str() {
            "ARG" => {
                for w in split_words(rest) {
                    let (k, d) = w.split_once('=').unwrap_or((&w, ""));
                    let k = k.to_string();
                    let v = globals
                        .get(&k)
                        .cloned()
                        .unwrap_or_else(|| expand(d, &e.args));
                    e.args.insert(k, v);
                }
            }
            "ENV" => {
                let ex = expand(rest, &e.args);
                let pairs: Vec<(String, String)> = if ex.contains('=')
                    && !ex
                        .split_whitespace()
                        .next()
                        .is_some_and(|p| !p.contains('='))
                {
                    split_words(&ex)
                        .iter()
                        .filter_map(|x| {
                            x.split_once('=')
                                .map(|(k, v)| (k.to_string(), v.to_string()))
                        })
                        .collect()
                } else {
                    let (k, v) = ex
                        .split_once(char::is_whitespace)
                        .ok_or_else(|| ctx("ENV without a value".into()))?;
                    vec![(k.to_string(), v.trim().to_string())]
                };
                for (k, v) in pairs {
                    e.cfg.env.retain(|(c, _)| *c != k);
                    e.cfg.env.push((k.clone(), v.clone()));
                    e.args.insert(k, v);
                }
            }
            "WORKDIR" => {
                let d = expand(rest, &e.args);
                let abs = if d.starts_with('/') {
                    normalize(&d)
                } else {
                    normalize(&format!(
                        "{}/{d}",
                        if e.cfg.workdir.is_empty() {
                            "/"
                        } else {
                            &e.cfg.workdir
                        }
                    ))
                };
                dirs_until(&mut e.nodes, &abs);
                e.cfg.workdir = abs;
            }
            "USER" => e.cfg.user = expand(rest, &e.args),
            "CMD" => e.cfg.cmd = command(rest, &e.shell),
            "ENTRYPOINT" => {
                e.cfg.entrypoint = command(rest, &e.shell);
                e.cfg.cmd = Vec::new();
            }
            "SHELL" => {
                if let Ok(v) = serde_json::from_str::<Vec<String>>(rest) {
                    e.shell = v;
                }
            }
            "RUN" => {
                let mut text = rest.as_str();
                let mut mounts: Vec<String> = Vec::new();
                let mut flags = p.run_flags.clone();
                while let Some(f) = text.strip_prefix("--") {
                    let (flag, after) = f.split_once(char::is_whitespace).unwrap_or((f, ""));
                    match flag.split_once('=') {
                        Some(("mount", v)) => mounts.push(v.to_string()),
                        Some(("network", v)) => {
                            if v == "none" {
                                flags.push("--network=none".into());
                            }
                        }
                        Some(("security", _)) => {}
                        _ => return Err(ctx(format!("RUN: unknown flag: --{flag}"))),
                    }
                    text = after.trim_start();
                }
                let (first, docs) = heredocs(text);
                let args = if let (true, [d]) = (first.trim().starts_with("<<"), docs.as_slice()) {
                    // `RUN <<EOF`: the body is the script.
                    let mut a = e.shell.clone();
                    a.push(d.body.clone());
                    a
                } else if text.starts_with('[') {
                    command(text, &e.shell)
                } else {
                    let mut a = e.shell.clone();
                    a.push(text.to_string());
                    a
                };
                let before = e.nodes.clone();
                let mut targets: Vec<String> = Vec::new();
                for m in &mounts {
                    let mut kind = "bind".to_string();
                    let (mut id, mut target, mut source, mut required) =
                        (String::new(), String::new(), String::new(), false);
                    for kv in m.split(',') {
                        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
                        match k {
                            "type" => kind = v.to_string(),
                            "id" => id = v.to_string(),
                            "target" | "dst" | "destination" => target = v.to_string(),
                            "source" | "src" | "from" => source = v.to_string(),
                            "required" => required = v != "false",
                            _ => {}
                        }
                    }
                    match kind.as_str() {
                        "secret" => {
                            if target.is_empty() {
                                target = format!("/run/secrets/{id}");
                            }
                            let target = normalize(&target);
                            match p.secrets.iter().find(|(k, _)| *k == id) {
                                Some((_, f)) => {
                                    let data = std::fs::read(f)
                                        .map_err(|er| ctx(format!("{}: {er}", f.display())))?;
                                    put(&mut e.nodes, &target, S_IFREG | 0o400, 0, 0, data.into());
                                    targets.push(target);
                                }
                                None if required => {
                                    return Err(ctx(format!("secret {id} not found")));
                                }
                                None => {}
                            }
                        }
                        "cache" | "tmpfs" => {
                            let target = normalize(&target);
                            dirs_until(&mut e.nodes, &target);
                            targets.push(target);
                        }
                        "bind" => {
                            let target = normalize(&target);
                            let src = p.context.join(source.trim_start_matches('/'));
                            host_copy(&mut e.nodes, &src, "", &target, (0, 0), &Ignore(Vec::new()))
                                .map_err(&ctx)?;
                            targets.push(target);
                        }
                        "ssh" => {
                            eprintln!("[loader] RUN --mount=type=ssh: no ssh agent here, ignored")
                        }
                        other => return Err(ctx(format!("unknown mount type: {other}"))),
                    }
                }
                // The command, its environment and what is mounted on it. Secrets are left out,
                // as in Docker: a new value does not run it again.
                let mounted: Vec<_> = crate::build_cache::diff(&before, &e.nodes)
                    .into_iter()
                    .filter(|n| !n.path.starts_with("/run/secrets/"))
                    .collect();
                let key = crate::build_cache::key(&[
                    &parent,
                    rest,
                    &format!("{args:?} {:?} {:?} {flags:?}", e.args, e.cfg.env),
                    &format!("{} {}", e.cfg.user, e.cfg.workdir),
                    &crate::build_cache::digest(&mounted),
                ]);
                let fresh = p.cache.off
                    || e.name
                        .as_ref()
                        .is_some_and(|n| p.cache.off_stages.contains(n));
                let cached = (!fresh)
                    .then(|| crate::build_cache::get(&key, &p.cache.from))
                    .flatten()
                    .and_then(|layer| crate::tar::read(&layer).ok().map(|items| (items, layer)));
                let layer = if let Some((items, layer)) = cached {
                    if !p.quiet {
                        eprintln!("[loader] CACHED RUN {rest}");
                    }
                    e.nodes = before.clone();
                    image::apply_layer(&items, &mut e.nodes).map_err(&ctx)?;
                    Ok(layer)
                } else {
                    run(e, args, &flags).map_err(&ctx).map(|()| Vec::new())
                };
                for t in &targets {
                    let sub = format!("{t}/");
                    e.nodes.retain(|c, _| c != t && !c.starts_with(&sub));
                    for (c, n) in &before {
                        if c == t || c.starts_with(&sub) {
                            e.nodes.insert(c.clone(), n.clone());
                        }
                    }
                }
                let mut layer = layer?;
                if layer.is_empty() {
                    layer = crate::build_cache::layer(&crate::build_cache::diff(&before, &e.nodes));
                    if let Err(er) = crate::build_cache::put(&key, &layer) {
                        eprintln!("[loader] warning: build cache: {er}");
                    }
                }
                // What it left decides whether the next steps can be reused.
                e.key = crate::build_cache::key(&[&key, &crate::sha256::hex(&layer)]);
                p.cache.used.borrow_mut().push(key);
            }
            "COPY" | "ADD" => {
                let (first, docs) = heredocs(rest);
                let ex = expand(&first, &e.args);
                let mut words = split_words(&ex);
                let (mut from, mut owner, mut chmod) = (None, None, None);
                let mut exclude: Vec<String> = Vec::new();
                let mut parents = false;
                let mut flag_error = None;
                words.retain(|x| {
                    if x == "--parents" || x == "--parents=true" {
                        parents = true;
                        false
                    } else if let Some(v) = x.strip_prefix("--from=") {
                        from = Some(v.to_string());
                        false
                    } else if let Some(v) = x.strip_prefix("--chown=") {
                        owner = Some(v.to_string());
                        false
                    } else if let Some(v) = x.strip_prefix("--chmod=") {
                        match u32::from_str_radix(v, 8) {
                            Ok(m) => chmod = Some(m & 0o7777),
                            Err(_) => flag_error = Some(format!("invalid --chmod: {v}")),
                        }
                        false
                    } else if let Some(v) = x.strip_prefix("--exclude=") {
                        exclude.push(v.trim_matches('/').to_string());
                        false
                    } else if x == "--link"
                        || x.starts_with("--link=")
                        || x.starts_with("--checksum=")
                        || x == "--keep-git-dir"
                        || x.starts_with("--keep-git-dir=")
                    {
                        false
                    } else if x.starts_with("--") && x.len() > 2 {
                        flag_error = Some(format!("unknown flag: {x}"));
                        false
                    } else {
                        true
                    }
                });
                if let Some(er) = flag_error {
                    return Err(ctx(er));
                }
                let start = e.nodes.clone();
                let before = chmod.map(|_| e.nodes.clone());
                let ign = {
                    let mut v = ign.0.clone();
                    for x in exclude {
                        v.push((false, format!("**/{x}")));
                        v.push((false, x));
                    }
                    Ignore(v)
                };
                if words.len() < 2 {
                    return Err(ctx("missing source and destination".into()));
                }
                let dest_txt = words.pop().expect("has a destination");
                let owner = owner
                    .map(|d| resolve_owner(&e.nodes, &d))
                    .transpose()
                    .map_err(&ctx)?;
                let base = if e.cfg.workdir.is_empty() {
                    "/"
                } else {
                    &e.cfg.workdir
                };
                let dest = if dest_txt.starts_with('/') {
                    normalize(&dest_txt)
                } else {
                    normalize(&format!("{base}/{dest_txt}"))
                };
                let dest_dir = dest_txt.ends_with('/')
                    || e.nodes
                        .get(&dest)
                        .is_some_and(|n| n.mode & S_IFMT == S_IFDIR)
                    || words.len() > 1
                    || words.iter().any(|s| s.contains(['*', '?']));
                if !docs.is_empty() {
                    let sources: Vec<String> = words
                        .iter()
                        .filter(|w| w.starts_with("<<"))
                        .cloned()
                        .collect();
                    for s in &sources {
                        let key = s
                            .trim_start_matches('<')
                            .trim_start_matches('-')
                            .trim_matches(['"', '\'']);
                        let Some(d) = docs.iter().find(|d| d.name == key) else {
                            return Err(ctx(format!("{s}: here-document not found")));
                        };
                        let text = if d.quoted {
                            d.body.clone()
                        } else {
                            expand(&d.body, &e.args)
                        };
                        let target = if dest_dir {
                            format!("{}/{}", dest.trim_end_matches('/'), d.name)
                        } else {
                            dest.clone()
                        };
                        let (u, g) = owner.unwrap_or((0, 0));
                        put(
                            &mut e.nodes,
                            &target,
                            S_IFREG | 0o644,
                            u,
                            g,
                            text.into_bytes().into(),
                        );
                    }
                    words.retain(|w| !w.starts_with("<<"));
                }
                if let Some(ref_) = from {
                    let source = match found(&stages, &current_clone_nodes(e), &ref_) {
                        Some(n) => n,
                        None => match p.contexts.iter().find(|(k, _)| *k == ref_) {
                            Some((_, v)) => named_context(v, p.pull).map_err(&ctx)?.0,
                            None => load_image(&ref_, p.pull).map_err(&ctx)?.0,
                        },
                    };
                    for s in &words {
                        let (s, skip) = parents_split(s);
                        let s = &s;
                        let name = if parents {
                            parents_tail(s, skip)
                        } else {
                            s.rsplit('/').next().unwrap_or(s).to_string()
                        };
                        let target = if dest_dir || parents {
                            format!("{}/{name}", dest.trim_end_matches('/'))
                        } else {
                            dest.clone()
                        };
                        copy_of_nodes(&mut e.nodes, &source, s, &target, owner).map_err(&ctx)?;
                    }
                } else {
                    for s in &words {
                        if inst == "ADD" && (s.starts_with("http://") || s.starts_with("https://"))
                        {
                            let (u, g) = owner.unwrap_or((0, 0));
                            if s.contains(".git") {
                                let (dir, scratch) =
                                    crate::builder::context_dir(s).map_err(&ctx)?;
                                let r = host_copy(
                                    &mut e.nodes,
                                    &dir,
                                    "",
                                    &dest,
                                    (u, g),
                                    &Ignore(vec![(false, ".git".to_string())]),
                                );
                                if let Some(d) = scratch {
                                    let _ = std::fs::remove_dir_all(d);
                                }
                                r.map_err(&ctx)?;
                                continue;
                            }
                            let data = crate::registry::fetch(s).map_err(&ctx)?;
                            let name = s
                                .split(['?', '#'])
                                .next()
                                .unwrap_or(s)
                                .rsplit('/')
                                .next()
                                .filter(|n| !n.is_empty())
                                .unwrap_or("index.html");
                            let target = if dest_dir {
                                format!("{}/{name}", dest.trim_end_matches('/'))
                            } else {
                                dest.clone()
                            };
                            put(&mut e.nodes, &target, S_IFREG | 0o600, u, g, data.into());
                            continue;
                        }
                        let (clean, skip) = parents_split(s);
                        let hits = list_with_glob(p.context, &clean);
                        if hits.is_empty() {
                            return Err(ctx(format!("{s}: does not exist in the context")));
                        }
                        for rel in hits {
                            if ign.is_ignored(&rel) {
                                return Err(ctx(format!("{rel}: ignored by .dockerignore")));
                            }
                            let origin: PathBuf = p.context.join(&rel);
                            let name = rel.rsplit('/').next().unwrap_or(&rel);
                            let is_folder = origin.is_dir();
                            let target = if parents {
                                format!(
                                    "{}/{}",
                                    dest.trim_end_matches('/'),
                                    parents_tail(&rel, skip)
                                )
                            } else if dest_dir && !is_folder {
                                format!("{}/{name}", dest.trim_end_matches('/'))
                            } else {
                                dest.clone()
                            };
                            let tar_local = inst == "ADD"
                                && !is_folder
                                && [".tar", ".tar.gz", ".tgz"]
                                    .iter()
                                    .any(|x| name.ends_with(x));
                            if tar_local {
                                let data =
                                    std::fs::read(&origin).map_err(|er| ctx(er.to_string()))?;
                                extract_tar(&mut e.nodes, &data, &dest).map_err(&ctx)?;
                            } else {
                                host_copy(
                                    &mut e.nodes,
                                    &origin,
                                    &rel,
                                    &target,
                                    owner.unwrap_or((0, 0)),
                                    &ign,
                                )
                                .map_err(&ctx)?;
                            }
                        }
                    }
                }
                if let (Some(m), Some(prev)) = (chmod, before) {
                    for (c, n) in e.nodes.iter_mut() {
                        let changed = prev
                            .get(c)
                            .is_none_or(|o| o.data != n.data || o.mode != n.mode);
                        if changed {
                            n.mode = (n.mode & S_IFMT) | m;
                        }
                    }
                }
                // By content, so that a changed file runs the steps after it again.
                let copied = crate::build_cache::diff(&start, &e.nodes);
                e.key = crate::build_cache::key(&[&e.key, &crate::build_cache::digest(&copied)]);
            }
            // Metadata that only describes the image to whoever runs it: accepted, no effect here.
            "HEALTHCHECK" => {
                e.cfg.health = healthcheck(&expand(rest, &e.args), &e.shell).map_err(&ctx)?
            }
            "EXPOSE" => {
                for w in split_words(&expand(rest, &e.args)) {
                    let (port, proto) = w.split_once('/').unwrap_or((&w, "tcp"));
                    let ok = !port.is_empty()
                        && port.split('-').all(|n| n.parse::<u16>().is_ok())
                        && ["tcp", "udp", "sctp"].contains(&proto);
                    if !ok {
                        return Err(ctx(format!("invalid EXPOSE: {w}")));
                    }
                    let entry = format!("{port}/{proto}");
                    if !e.cfg.exposed.contains(&entry) {
                        e.cfg.exposed.push(entry);
                    }
                }
            }
            "LABEL" => {
                let ex = expand(rest, &e.args);
                let words = split_words(&ex);
                let pairs: Vec<(String, String)> = if words.iter().all(|w| w.contains('=')) {
                    words
                        .iter()
                        .filter_map(|w| {
                            w.split_once('=')
                                .map(|(k, v)| (k.to_string(), v.to_string()))
                        })
                        .collect()
                } else {
                    // Old form: `LABEL key value with spaces`.
                    let (k, v) = ex
                        .split_once(char::is_whitespace)
                        .ok_or_else(|| ctx("LABEL without a value".into()))?;
                    vec![(k.to_string(), v.trim().to_string())]
                };
                for (k, v) in pairs {
                    e.cfg.labels.retain(|(c, _)| *c != k);
                    e.cfg.labels.push((k, v));
                }
            }
            "VOLUME" => {
                let ex = expand(rest, &e.args);
                let list =
                    serde_json::from_str::<Vec<String>>(&ex).unwrap_or_else(|_| split_words(&ex));
                for v in list {
                    let abs = normalize(&if v.starts_with('/') {
                        v
                    } else {
                        format!("{}/{v}", e.cfg.workdir)
                    });
                    dirs_until(&mut e.nodes, &abs);
                    if !e.cfg.volumes.contains(&abs) {
                        e.cfg.volumes.push(abs);
                    }
                }
            }
            "STOPSIGNAL" => {
                let s = expand(rest, &e.args);
                crate::compose::signal_number(&s).map_err(&ctx)?;
                e.cfg.stop_signal = s;
            }
            "MAINTAINER" => e.cfg.author = expand(rest, &e.args),
            "ONBUILD" => {
                let (i, _) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                if matches!(
                    i.to_ascii_uppercase().as_str(),
                    "FROM" | "ONBUILD" | "MAINTAINER"
                ) {
                    return Err(ctx(format!("ONBUILD {i} is not allowed")));
                }
                e.cfg.onbuild.push(rest.clone());
            }
            other => return Err(ctx(format!("unknown instruction: {other}"))),
        }
    }
    let final_ = if stopped {
        stages.pop()
    } else {
        current.or_else(|| stages.pop())
    }
    .ok_or("the Dockerfile has no FROM")?;
    if let Some(a) = &p.target
        && !stopped
        && final_.name.as_deref() != Some(a)
    {
        return Err(format!("--target {a}: no such stage"));
    }
    let nodes: Vec<Node> = final_.nodes.into_values().collect();
    let mut cfg = final_.cfg;
    for (k, v) in &p.labels {
        cfg.labels.retain(|(c, _)| c != k);
        cfg.labels.push((k.clone(), v.clone()));
    }
    Ok(image::pack(&image::layer_of(&nodes), &cfg, name))
}

fn current_clone_nodes(e: &Stage) -> Option<Stage> {
    Some(e.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_lines_and_ignores_comments() {
        let i = instructions("# c\nFROM a\nRUN x \\\n  # in the middle\n  y\n\nCMD [\"z\"]\n");
        assert_eq!(
            i,
            vec![
                ("FROM".into(), "a".into()),
                ("RUN".into(), "x    y".into()),
                ("CMD".into(), "[\"z\"]".into())
            ]
        );
    }

    #[test]
    fn variable_expansion() {
        let v: BTreeMap<String, String> = [("A".to_string(), "1".to_string())].into();
        assert_eq!(expand("$A-${A}-${B:-d}-${A:+s}-\\$A", &v), "1-1-d-s-$A");
    }

    #[test]
    fn words_with_quotes() {
        assert_eq!(
            split_words("a \"b c\" d\\ e 'f g'"),
            vec!["a", "b c", "d e", "f g"]
        );
    }

    #[test]
    fn dockerignore() {
        let i = Ignore(vec![
            (false, "*.log".into()),
            (false, "node_modules".into()),
            (true, "keep.log".into()),
        ]);
        assert!(
            i.is_ignored("a.log")
                && i.is_ignored("node_modules/x/y")
                && !i.is_ignored("keep.log")
                && !i.is_ignored("src/a.rs")
        );
    }

    #[test]
    fn build_from_scratch_with_copy() {
        let dir = std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/target/tmp"))
            .join(format!("elfo-df-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), "hi").unwrap();
        std::fs::write(dir.join("sub/b.txt"), "b").unwrap();
        let p = Request {
            text: "FROM scratch\nARG V=7\nENV X=$V\nWORKDIR /app\nCOPY a.txt .\nCOPY sub/ /data/\nENTRYPOINT [\"/bin/x\"]\nCMD [\"-v\"]\n",
            context: &dir,
            args: vec![],
            target: None,
            labels: vec![],
            pull: false,
            secrets: vec![],
            contexts: vec![],
            cache: &Cache::default(),
            run_flags: vec![],
            quiet: true,
        };
        let tar = build(&p, Some("t:1")).unwrap();
        let img = image::read_bytes(&tar).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(img.config.entrypoint, vec!["/bin/x"]);
        assert_eq!(img.config.cmd, vec!["-v"]);
        assert_eq!(img.config.workdir, "/app");
        assert_eq!(img.config.env, vec![("X".to_string(), "7".to_string())]);
        let found = |c: &str| {
            img.inputs
                .iter()
                .find(|n| n.path == c)
                .map(|n| n.data.clone())
        };
        assert_eq!(found("/app/a.txt").unwrap().as_ref(), b"hi");
        assert_eq!(found("/data/b.txt").unwrap().as_ref(), b"b");
    }

    #[test]
    fn copy_parents_keeps_the_path() {
        let dir = std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/target/tmp"))
            .join(format!("elfo-par-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        std::fs::write(dir.join("a/b/c.txt"), "c").unwrap();
        let text = "FROM scratch
COPY --parents a/b/c.txt /x/
COPY --parents a/./b/c.txt /y/
STOPSIGNAL SIGINT
";
        let p = Request {
            text,
            context: &dir,
            args: vec![],
            target: None,
            labels: vec![],
            pull: false,
            secrets: vec![],
            contexts: vec![],
            cache: &Cache::default(),
            run_flags: vec![],
            quiet: true,
        };
        let tar = build(&p, Some("t:2")).unwrap();
        let img = image::read_bytes(&tar).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let has = |c: &str| img.inputs.iter().any(|n| n.path == c);
        assert!(
            has("/x/a/b/c.txt"),
            "{:?}",
            img.inputs.iter().map(|n| &n.path).collect::<Vec<_>>()
        );
        assert!(has("/y/b/c.txt"));
        let m = image::effective(&img.config, None);
        assert_eq!(m.stop_signal, Some(2));
    }
}
