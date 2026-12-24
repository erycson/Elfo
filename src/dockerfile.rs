//! `build` of a Dockerfile. Each stage's file system lives in memory; `RUN` runs Elfo itself on
//! top of it (without AppContainer, as the Docker build runs as root) and whatever the process
//! left in RAM comes back as the new state. Each instruction that changes files is a layer.

mod exec;
pub mod gateway;
pub mod lint;
mod llb;
mod mounts;
pub(crate) mod patterns;

use crate::files::{S_IFDIR, S_IFMT, S_IFREG};
use crate::image::{self, Config, Node};
use crate::job::Job;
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
    /// The layers of the image so far: the base image's, then one per instruction.
    layers: Vec<std::rc::Rc<Vec<u8>>>,
    /// Stands for everything the stage is made of so far: the build cache is found by it.
    key: String,
    /// When the layer of the instruction just done was made.
    made: Option<u64>,
}

/// Where the results of `RUN` are looked for and kept.
#[derive(Default)]
pub struct Cache {
    /// `--no-cache`: every `RUN` runs again.
    pub off: bool,
    /// `--no-cache-filter`: stages whose `RUN`s run again.
    pub off_stages: Vec<String>,
    /// `--cache-to type=inline`.
    pub inline: bool,
    pub used: std::cell::RefCell<Vec<String>>,
    /// The base images: (name, image id), for the provenance.
    pub materials: std::cell::RefCell<Vec<(String, String)>>,
    /// Those of `used` whose layer is in the image.
    pub shipped: std::cell::RefCell<Vec<String>>,
    /// The frontend that makes the LLB of this build, for a cache shared with BuildKit.
    pub frontend: Option<String>,
    /// The build has a cache and is solved from LLB: its keys are BuildKit's.
    pub keyed: bool,
    pub buildkit: std::cell::RefCell<crate::build_cache::records::Session>,
}

/// The Dockerfile frontend whose LLB gives the cache keys of BuildKit.
const CACHE_FRONTEND: &str = "docker/dockerfile:1.29.0";

/// The frontend for a build with a cache: the pinned one, or the one `ELFO_CACHE_FRONTEND`
/// names (`off`: none). Without it, the interpreter and the cache format of Elfo are used.
pub fn cache_frontend() -> Option<String> {
    let name = std::env::var("ELFO_CACHE_FRONTEND").unwrap_or_else(|_| CACHE_FRONTEND.to_string());
    if name.is_empty() || name == "off" {
        return None;
    }
    match load_image(&name, false) {
        Ok(_) => Some(name),
        Err(e) => {
            eprintln!(
                "[loader] warning: {name}: {e}; the cache is in Elfo's format, which BuildKit does not read"
            );
            None
        }
    }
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
    /// `--ssh id`: (id, named pipe of an agent) for `RUN --mount=type=ssh`.
    pub ssh: Vec<(String, String)>,
    /// `--build-context name=path|docker-image://ref`: extra sources for `COPY --from=name` and `FROM name`.
    pub contexts: Vec<(String, String)>,
    /// `<Dockerfile>.dockerignore`, when there is one beside the Dockerfile.
    pub ignore: Option<PathBuf>,
    pub cache: &'a Cache,
    /// `run` options of each `RUN`: `--network`, `--add-host`, `--shm-size`, `--ulimit`.
    pub run_flags: Vec<String>,
    /// `--allow`: `security.insecure`, `network.host`, `device`.
    pub allow: Vec<String>,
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
    located(text)
        .into_iter()
        .map(|i| (i.name, i.rest))
        .collect()
}

/// One instruction and where it stands: its keyword as written and its first and last lines,
/// from 1.
struct Located {
    name: String,
    rest: String,
    keyword: String,
    start: usize,
    end: usize,
    /// The first empty line inside its continuations.
    blank: Option<usize>,
}

fn located(text: &str) -> Vec<Located> {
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
    let (mut start, mut blank) = (0, None);
    while at < lines.len() {
        let l = lines[at].trim_end();
        at += 1;
        if current.is_empty() && (l.trim().is_empty() || l.trim_start().starts_with('#')) {
            continue;
        }
        if !current.is_empty() && l.trim_start().starts_with('#') {
            continue;
        }
        if current.is_empty() {
            start = at;
        } else if l.trim().is_empty() {
            blank = blank.or(Some(at));
        }
        if !current.is_empty() && l.trim().is_empty() {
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
        output.push(Located {
            name: inst,
            rest,
            keyword: p.to_string(),
            start,
            end: at,
            blank: blank.take(),
        });
    }
    if !current.trim().is_empty() {
        let t = current.trim().to_string();
        let (p, r) = t.split_once(char::is_whitespace).unwrap_or((&t, ""));
        output.push(Located {
            name: p.to_uppercase(),
            rest: r.trim().to_string(),
            keyword: p.to_string(),
            start,
            end: at,
            blank,
        });
    }
    output
}

/// Expands `$VAR` and the `${VAR...}` forms of the Dockerfile. With `quotes`, nothing is
/// expanded between single quotes.
fn expand_with(s: &str, vars: &BTreeMap<String, String>, quotes: bool) -> Result<String, String> {
    let c: Vec<char> = s.chars().collect();
    let mut o = String::new();
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < c.len() {
        let x = c[i];
        if x == '\\' && c.get(i + 1) == Some(&'$') {
            o.push('$');
            i += 2;
            continue;
        }
        if quotes && matches!(x, '\'' | '"') {
            match quote {
                None => quote = Some(x),
                Some(q) if q == x => quote = None,
                _ => {}
            }
        }
        if x != '$' || quote == Some('\'') {
            o.push(x);
            i += 1;
        } else if c.get(i + 1) == Some(&'{') {
            let mut depth = 0;
            let end = c[i + 1..].iter().position(|&x| {
                depth += i32::from(x == '{') - i32::from(x == '}');
                depth == 0
            });
            let Some(end) = end else {
                return Err(format!("unterminated variable in \"{s}\""));
            };
            let inside: String = c[i + 2..i + 1 + end].iter().collect();
            o.push_str(&variable(&inside, vars)?);
            i += end + 2;
        } else if c.get(i + 1).is_some_and(|x| x.is_alphabetic() || *x == '_') {
            let mut j = i + 1;
            while j < c.len() && (c[j].is_alphanumeric() || c[j] == '_') {
                j += 1;
            }
            let name: String = c[i + 1..j].iter().collect();
            o.push_str(vars.get(&name).map_or("", String::as_str));
            i = j;
        } else {
            o.push(x);
            i += 1;
        }
    }
    Ok(o)
}

/// Whether a `${...}` pattern matches: unlike a path pattern, `*` and `?` take any character.
fn shell_match(pattern: &str, s: &str) -> bool {
    let (p, s): (Vec<char>, Vec<char>) = (pattern.chars().collect(), s.chars().collect());
    let (mut i, mut j) = (0, 0);
    // Where to start over after the last `*`: in the pattern and in the text.
    let mut star = None;
    while j < s.len() {
        match p.get(i) {
            Some('*') => {
                star = Some((i + 1, j));
                i += 1;
            }
            Some(&c) if c == '?' || c == s[j] => (i, j) = (i + 1, j + 1),
            _ => match star {
                Some((after, from)) => {
                    (i, j) = (after, from + 1);
                    star = Some((after, from + 1));
                }
                None => return false,
            },
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

/// The inside of `${...}`.
fn variable(inside: &str, vars: &BTreeMap<String, String>) -> Result<String, String> {
    let end = inside
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .unwrap_or(inside.len());
    let (name, rest) = inside.split_at(end);
    let value = vars.get(name);
    let text = value.cloned().unwrap_or_default();
    if rest.is_empty() {
        return Ok(text);
    }
    // With `:`, an empty value counts as unset.
    let colon = rest.starts_with(':');
    let op = &rest[usize::from(colon)..];
    let set = value.is_some_and(|v| !colon || !v.is_empty());
    let word = |w: &str| expand_with(w, vars, false);
    if let Some(w) = op.strip_prefix('-') {
        return if set { Ok(text) } else { word(w) };
    }
    if let Some(w) = op.strip_prefix('+') {
        return if set { word(w) } else { Ok(String::new()) };
    }
    if let Some(w) = op.strip_prefix('?') {
        return if set {
            Ok(text)
        } else if w.is_empty() {
            Err(format!("{name}: is not allowed to be unset"))
        } else {
            Err(format!("{name}: {}", word(w)?))
        };
    }
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let part = |from: usize, to: usize| chars[from..to].iter().collect::<String>();
    if let Some(p) = op.strip_prefix('#') {
        let longest = p.starts_with('#');
        let p = word(p.strip_prefix('#').unwrap_or(p))?;
        let matches = |i: &usize| shell_match(&p, &part(0, *i));
        let cut = if longest {
            (0..=len).rev().find(matches)
        } else {
            (0..=len).find(matches)
        };
        return Ok(part(cut.unwrap_or(0), len));
    }
    if let Some(p) = op.strip_prefix('%') {
        let longest = p.starts_with('%');
        let p = word(p.strip_prefix('%').unwrap_or(p))?;
        let matches = |i: &usize| shell_match(&p, &part(*i, len));
        let cut = if longest {
            (0..=len).find(matches)
        } else {
            (0..=len).rev().find(matches)
        };
        return Ok(part(0, cut.unwrap_or(len)));
    }
    if let Some(p) = op.strip_prefix('/') {
        let all = p.starts_with('/');
        let p = p.strip_prefix('/').unwrap_or(p);
        // The first `/` that is not escaped ends the pattern.
        let mut escaped = false;
        let cut = p.find(|c| {
            let ends = c == '/' && !escaped;
            escaped = c == '\\' && !escaped;
            ends
        });
        let (from, to) = cut.map_or((p, ""), |i| (&p[..i], &p[i + 1..]));
        let (from, to) = (word(&from.replace("\\/", "/"))?, word(to)?);
        let mut out = String::new();
        let mut i = 0;
        let mut done = false;
        while i < len {
            let hit = (!done && !from.is_empty())
                .then(|| {
                    (i + 1..=len)
                        .rev()
                        .find(|j| shell_match(&from, &part(i, *j)))
                })
                .flatten();
            if let Some(j) = hit {
                out.push_str(&to);
                i = j;
                done = !all;
            } else {
                out.push(chars[i]);
                i += 1;
            }
        }
        return Ok(out);
    }
    Err(format!("unsupported variable substitution: ${{{inside}}}"))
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
fn healthcheck(rest: &str, shell: &[String]) -> Result<crate::health::Health, String> {
    use crate::health::{Health, duration};
    let mut r = rest.trim();
    if r == "NONE" {
        let mut s = Health::new(Vec::new());
        s.off = true;
        return Ok(s);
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
    Ok(s)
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

pub(crate) fn normalize(c: &str) -> String {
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

pub(crate) fn glob_match_text(pattern: &str, s: &str) -> bool {
    glob_match(
        &pattern.chars().collect::<Vec<_>>(),
        &s.chars().collect::<Vec<_>>(),
    )
}

struct Ignore(Vec<(bool, String)>);

impl Ignore {
    /// The rules of the context; `own` is the `<Dockerfile>.dockerignore` that replaces them.
    fn read(context: &Path, own: Option<&Path>) -> Ignore {
        let file = own.map_or_else(|| context.join(".dockerignore"), Path::to_path_buf);
        let t = std::fs::read_to_string(file).unwrap_or_default();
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
        let (mode, _) = crate::files::host_info(origin).map_err(|e| e.to_string())?;
        if let Some(n) = nodes.get_mut(dest) {
            n.mode = S_IFDIR | (mode & 0o7777);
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
            let at = format!(
                "{}/{}",
                dest.trim_end_matches('/'),
                crate::files::name_in_guest(&name)
            );
            if let Ok((mode, Some(target))) = crate::files::host_info(&f.path()) {
                put(
                    nodes,
                    &at,
                    mode,
                    owner.0,
                    owner.1,
                    target.into_bytes().into(),
                );
                continue;
            }
            host_copy(nodes, &f.path(), &r, &at, owner, ign)?;
        }
    } else {
        let data = std::fs::read(origin).map_err(|e| format!("{}: {e}", origin.display()))?;
        // As a `docker` client on Windows: 0755, unless the file has a mode recorded on it.
        let (mode, _) = crate::files::host_info(origin).map_err(|e| e.to_string())?;
        put(nodes, dest, mode, owner.0, owner.1, data.into());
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

/// What a stage starts from.
struct Base {
    nodes: Nodes,
    cfg: Config,
    layers: Vec<std::rc::Rc<Vec<u8>>>,
    /// Stands for its content in the build cache.
    key: String,
}

/// A base image: its files, configuration, layers and id.
/// The stored image `name` stands for: also `name@digest` for one kept without the digest, when
/// it is the image of that digest (a frontend pins what it has resolved).
fn stored(name: &str) -> Option<std::path::PathBuf> {
    store::find_image(name).or_else(|| {
        let (tagged, digest) = name.split_once('@')?;
        let file = store::find_image(tagged)?;
        let id = || {
            let bytes = std::fs::read(&file).ok()?;
            Some(format!("sha256:{}", image::read_bytes(&bytes).ok()?.id))
        };
        let same = crate::images::repo_digest(tagged).as_deref() == Some(digest)
            || id().as_deref() == Some(digest);
        same.then_some(file)
    })
}

fn load_image(name: &str, pull: bool) -> Result<Base, String> {
    if name == "scratch" {
        return Ok(Base {
            nodes: Nodes::new(),
            cfg: Config::default(),
            layers: Vec::new(),
            key: "scratch".into(),
        });
    }
    if pull {
        eprintln!("[loader] {name}: pulling");
        // A failed pull is not fatal when the image is stored.
        if let Err(e) = crate::registry::pull(name, crate::registry::Show::Nothing)
            && stored(name).is_none()
        {
            return Err(e);
        }
    }
    let path = match stored(name) {
        Some(p) => p,
        None => {
            eprintln!("[loader] {name} is not in the store: pulling");
            crate::registry::pull(name, crate::registry::Show::Nothing)?;
            stored(name).ok_or("the pulled image vanished from the store")?
        }
    };
    let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    base_of(&bytes)
}

/// `oci-layout://folder[:tag][@digest]`: an image of an OCI image layout.
fn layout_image(reference: &str) -> Result<Base, String> {
    let (rest, digest) = match reference.split_once('@') {
        Some((r, d)) => (r, Some(d)),
        None => (reference, None),
    };
    // A colon of the drive letter is not the one of a tag.
    let (folder, tag) = match rest.rsplit_once(':') {
        Some((f, t)) if f.len() > 1 && !t.contains(['/', '\\']) => (f, Some(t)),
        _ => (rest, None),
    };
    let root = Path::new(folder);
    let index = root.join("index.json");
    let text = std::fs::read(&index).map_err(|e| format!("{}: {e}", index.display()))?;
    let mut index: serde_json::Value =
        serde_json::from_slice(&text).map_err(|e| format!("oci-layout index.json: {e}"))?;
    let entry = index["manifests"]
        .as_array()
        .and_then(|list| {
            list.iter().find(|m| match (digest, tag) {
                (Some(d), _) => m["digest"] == d,
                (None, Some(t)) => m["annotations"]["org.opencontainers.image.ref.name"] == t,
                (None, None) => true,
            })
        })
        .cloned()
        .or_else(|| digest.map(|d| serde_json::json!({"digest": d})))
        .ok_or(format!(
            "oci-layout://{reference}: no such image in index.json"
        ))?;
    index["manifests"] = serde_json::json!([entry]);
    let mut tar = crate::tar::Writer::default();
    let mut add = |path: &str, data: Vec<u8>| {
        tar.write(&crate::tar::Item {
            path: path.to_string(),
            kind: crate::tar::FILE,
            mode: 0o644,
            data,
            ..crate::tar::Item::default()
        });
    };
    add("index.json", index.to_string().into_bytes());
    let blobs = root.join("blobs").join("sha256");
    for file in std::fs::read_dir(&blobs).map_err(|e| format!("{}: {e}", blobs.display()))? {
        let file = file.map_err(|e| e.to_string())?;
        let name = file.file_name().to_string_lossy().into_owned();
        let data = std::fs::read(file.path()).map_err(|e| format!("{name}: {e}"))?;
        add(&format!("blobs/sha256/{name}"), data);
    }
    base_of(&tar.close())
}

fn base_of(bytes: &[u8]) -> Result<Base, String> {
    let img = image::read_bytes(bytes)?;
    let (_, layers) = image::blobs(bytes)?;
    Ok(Base {
        nodes: img
            .inputs
            .into_iter()
            .map(|n| (n.path.clone(), n))
            .collect(),
        cfg: img.config,
        layers: layers.into_iter().map(std::rc::Rc::new).collect(),
        key: img.id,
    })
}

/// What `--build-context name=value` stands for: an image (`docker-image://ref`) or a folder.
fn named_context(value: &str, pull: bool) -> Result<Base, String> {
    if let Some(r) = value.strip_prefix("docker-image://") {
        return load_image(r, pull);
    }
    if let Some(layout) = value.strip_prefix("oci-layout://") {
        return layout_image(layout);
    }
    let folder = if crate::builder::is_git(value) || crate::builder::is_url(value) {
        Some(crate::builder::context_dir(value)?)
    } else {
        None
    };
    let dir = folder
        .as_ref()
        .map_or_else(|| PathBuf::from(value), |f| f.0.clone());
    let mut nodes = Nodes::new();
    let copied = host_copy(&mut nodes, &dir, "", "/", (0, 0), &Ignore::read(&dir, None));
    if let Some((_, Some(scratch))) = folder {
        let _ = std::fs::remove_dir_all(scratch);
    }
    copied?;
    nodes.remove("/");
    let all: Vec<Node> = nodes.values().cloned().collect();
    let key = crate::build_cache::digest(&all);
    Ok(Base {
        layers: vec![std::rc::Rc::new(image::layer_of(&all))],
        nodes,
        cfg: Config::default(),
        key,
    })
}

/// `owner` is `--chown`: it owns what the archive unpacks, whoever owned it in the archive.
fn extract_tar(
    nodes: &mut Nodes,
    data: &[u8],
    dest: &str,
    owner: Option<(u32, u32)>,
) -> Result<(), String> {
    let raw = image::decompress(data)?;
    let items = crate::tar::read(&raw)?;
    let mut map = Nodes::new();
    image::apply_layer(&items, &mut map)?;
    dirs_until(nodes, dest);
    for (c, n) in map {
        let new = format!("{}{}", dest.trim_end_matches('/'), c);
        let (uid, gid) = owner.unwrap_or((n.uid, n.gid));
        put(nodes, &new, n.mode, uid, gid, n.data);
    }
    Ok(())
}

static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// `RUN`: Elfo runs the command on the stage and what was left in RAM becomes the new state.
fn run(
    e: &mut Stage,
    args: Vec<String>,
    flags: &[String],
    env: &[(String, String)],
    forward: &[(String, String)],
    valid_codes: &[i32],
) -> Result<(), String> {
    let shown = args.join(" ");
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
    for (k, v) in env {
        cfg.env.retain(|(c, _)| c != k);
        cfg.env.push((k.clone(), v.clone()));
    }
    let nodes: Vec<Node> = e.nodes.values().cloned().collect();
    let img = dir.join("img.tar");
    let output = dir.join("layer.tar");
    std::fs::write(&img, image::pack(&image::layer_of(&nodes), &cfg, None))
        .map_err(|er| er.to_string())?;
    let exe = std::env::current_exe().map_err(|er| er.to_string())?;
    let mut command = std::process::Command::new(exe);
    command
        .arg("run")
        // With run options a container is recorded; a build keeps none.
        .arg("--rm")
        .args(flags)
        .arg(&img)
        .env("ELFO_SANDBOX", "0")
        .env("ELFO_DUMP", &output)
        .env_remove(crate::progress::VAR);
    let lines: String = forward
        .iter()
        .map(|(guest, host)| format!("{host}\t{guest}\n"))
        .collect();
    command.env(crate::forward::VAR, lines);
    let status = run_status(command).map_err(|er| format!("RUN: {er}"))?;
    let result = (|| {
        let code = status.code().unwrap_or(-1);
        let valid = match valid_codes {
            [] => status.success(),
            codes => codes.contains(&code),
        };
        if !valid {
            return Err(format!(
                "process \"{shown}\" did not complete successfully: exit code: {code}"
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
        // Docker mounts these over the image for the command: what it sees or writes there
        // does not become part of the layer.
        for c in ["/etc/hostname", "/etc/hosts", "/etc/resolv.conf"] {
            match e.nodes.get(c) {
                Some(n) => new.insert(c.to_string(), n.clone()),
                None => new.remove(c),
            };
        }
        e.nodes = new;
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// Waits for a `RUN`; its output is part of the progress when somebody follows it.
fn run_status(mut command: std::process::Command) -> std::io::Result<std::process::ExitStatus> {
    use std::process::Stdio;
    // The command ends with its first process, as a container does: nothing that it left running
    // holds the build, not even when that process died without a word.
    if !crate::progress::enabled() {
        let (mut child, job) = Job::spawn(&mut command)?;
        let status = child.wait();
        job.end();
        return status;
    }
    let (mut child, job) = Job::spawn(command.stdout(Stdio::piped()).stderr(Stdio::piped()))?;
    fn follow(stream: u8, mut from: impl std::io::Read) {
        let mut buf = [0u8; 8192];
        while let Ok(n @ 1..) = from.read(&mut buf) {
            crate::progress::log(stream, &buf[..n]);
        }
    }
    let out = child.stdout.take().expect("piped");
    let err = child.stderr.take().expect("piped");
    std::thread::scope(|s| {
        s.spawn(move || follow(1, out));
        s.spawn(move || follow(2, err));
        let status = child.wait();
        job.end();
        status
    })
}

/// What a `FROM` line says.
fn from_of(
    rest: &str,
    globals: &BTreeMap<String, String>,
) -> Result<(String, Option<String>), String> {
    let ex = expand_with(rest, globals, true)?;
    let mut words = split_words(&ex);
    words.retain(|x| !x.starts_with("--platform"));
    match words.as_slice() {
        [b] => Ok((b.clone(), None)),
        [b, a, n] if a.eq_ignore_ascii_case("as") => Ok((b.clone(), Some(n.to_lowercase()))),
        _ => Err("invalid FROM".into()),
    }
}

/// The stages of a Dockerfile: which ones the target needs, and how many steps each shows.
struct Plan {
    names: Vec<Option<String>>,
    needed: Vec<bool>,
    steps: Vec<usize>,
    target: usize,
}

/// Whether the instruction is a step of its stage in the progress.
fn is_step(inst: &str) -> bool {
    matches!(inst, "FROM" | "RUN" | "COPY" | "ADD" | "WORKDIR")
}

impl Plan {
    fn stage(names: &[Option<String>], reference: &str) -> Option<usize> {
        if let Ok(i) = reference.parse::<usize>() {
            return (i < names.len()).then_some(i);
        }
        let wanted = reference.to_lowercase();
        names.iter().position(|n| n.as_deref() == Some(&wanted))
    }

    fn of(
        ins: &[(String, String)],
        globals: &BTreeMap<String, String>,
        target: Option<&str>,
    ) -> Result<Plan, String> {
        let mut names: Vec<Option<String>> = Vec::new();
        let mut deps: Vec<Vec<usize>> = Vec::new();
        let mut steps = Vec::new();
        for (inst, rest) in ins {
            if inst == "FROM" {
                let (base, name) = from_of(rest, globals)?;
                deps.push(Plan::stage(&names, &base).into_iter().collect());
                names.push(name);
                steps.push(1);
                continue;
            }
            if names.is_empty() {
                continue;
            }
            let last = names.len() - 1;
            steps[last] += usize::from(is_step(inst));
            if !matches!(inst.as_str(), "COPY" | "RUN") {
                continue;
            }
            let first = rest.split('\n').next().unwrap_or("");
            for word in first.split_whitespace() {
                let from = word.strip_prefix("--from=").or_else(|| {
                    word.strip_prefix("--mount=")?
                        .split(',')
                        .find_map(|kv| kv.strip_prefix("from="))
                });
                if let Some(from) = from {
                    let from = expand_with(from, globals, true)?;
                    let found = Plan::stage(&names[..last], &from);
                    deps[last].extend(found);
                }
            }
        }
        if names.is_empty() {
            return Err("the Dockerfile has no FROM".into());
        }
        let target = match target {
            Some(t) => Plan::stage(&names, t)
                .ok_or_else(|| format!("target stage \"{t}\" could not be found"))?,
            None => names.len() - 1,
        };
        let mut needed = vec![false; names.len()];
        needed[target] = true;
        for i in (0..=target).rev() {
            if needed[i] {
                for &d in &deps[i] {
                    needed[d] = true;
                }
            }
        }
        Ok(Plan {
            names,
            needed,
            steps,
            target,
        })
    }

    /// `[build 2/5]`, as BuildKit names a step.
    fn label(&self, stage: usize, step: usize) -> String {
        let steps = self.steps[stage];
        match &self.names[stage] {
            Some(n) => format!("[{n} {step}/{steps}]"),
            None if self.names.len() == 1 => format!("[{step}/{steps}]"),
            None => format!("[stage-{stage} {step}/{steps}]"),
        }
    }
}

/// The variables a build may use without declaring them; they stay out of the image and its history.
const PROXIES: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "FTP_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
];

struct Builder<'a> {
    p: &'a Request<'a>,
    globals: BTreeMap<String, String>,
    plan: Plan,
    stages: Vec<Option<Stage>>,
    ignore: Ignore,
}

impl Builder<'_> {
    /// The files a `from=` names: an earlier stage, a named context or an image.
    fn tree(&self, reference: &str) -> Result<Nodes, String> {
        if let Some(i) = Plan::stage(&self.plan.names[..self.stages.len()], reference) {
            return self.stages[i]
                .as_ref()
                .map(|s| s.nodes.clone())
                .ok_or_else(|| format!("stage {reference} was not built"));
        }
        match self.p.contexts.iter().find(|(k, _)| k == reference) {
            Some((_, v)) => Ok(named_context(v, self.p.pull)?.nodes),
            None => Ok(load_image(reference, self.p.pull)?.nodes),
        }
    }

    /// The files a mount takes: from a `from=`, or else from the context.
    fn source(&self, from: &str, source: &str) -> Result<Nodes, String> {
        if !from.is_empty() {
            return self.tree(from);
        }
        let mut nodes = Nodes::new();
        let rel = normalize(source);
        let rel = &rel[1..];
        let origin = self.p.context.join(rel);
        let at = if rel.is_empty() {
            "/".to_string()
        } else {
            format!("/{rel}")
        };
        host_copy(&mut nodes, &origin, rel, &at, (0, 0), &self.ignore)?;
        Ok(nodes)
    }

    fn base(&self, name: &str) -> Result<Base, String> {
        if let Some(i) = Plan::stage(&self.plan.names[..self.stages.len()], name) {
            let s = self.stages[i]
                .as_ref()
                .ok_or_else(|| format!("stage {name} was not built"))?;
            return Ok(Base {
                nodes: s.nodes.clone(),
                cfg: s.cfg.clone(),
                layers: s.layers.clone(),
                key: s.key.clone(),
            });
        }
        match self.p.contexts.iter().find(|(k, _)| k == name) {
            Some((_, v)) => named_context(v, self.p.pull),
            None => load_image(name, self.p.pull),
        }
        .inspect(|b| {
            let mut all = self.p.cache.materials.borrow_mut();
            if name != "scratch" && all.iter().all(|(n, _)| n != name) {
                all.push((name.to_string(), b.key.clone()));
            }
        })
    }

    fn run(&self, e: &mut Stage, rest: &str, parent: &str) -> Result<(), String> {
        let p = self.p;
        let mut text = rest;
        let mut mounts = Vec::new();
        let mut flags = p.run_flags.clone();
        while let Some(f) = text.strip_prefix("--") {
            let (flag, after) = f.split_once(char::is_whitespace).unwrap_or((f, ""));
            match flag.split_once('=') {
                Some(("mount", v)) => {
                    let v = expand_with(v, &e.args, true)?;
                    mounts.push(mounts::Mount::parse(&v)?);
                }
                Some(("network", "none")) => flags.push("--network=none".into()),
                Some(("network", "default" | "host")) => {}
                Some(("security", "sandbox")) => {}
                Some(("security", "insecure")) => {
                    if !p.allow.iter().any(|a| a == "security.insecure") {
                        return Err(
                            "RUN --security=insecure needs the security.insecure entitlement"
                                .into(),
                        );
                    }
                    flags.push("--privileged".into());
                }
                Some(("device", v)) => {
                    let mut parts = v.split(',');
                    let device = parts.next().unwrap_or_default();
                    let required = parts.any(|x| x == "required" || x == "required=true");
                    if !build_device(device, required, &p.allow, &mut flags)? {
                        return Err("RUN --device needs the device entitlement".into());
                    }
                }
                _ => return Err(format!("unknown flag: --{flag}")),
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
        let mut mounted = mounts::Mounted::default();
        let workdir = if e.cfg.workdir.is_empty() {
            "/".to_string()
        } else {
            e.cfg.workdir.clone()
        };
        for m in &mounts {
            mounted.add(&mut e.nodes, m, &workdir, p, &mut |from, source| {
                self.source(from, source)
            })?;
        }
        // The command, its environment and what is mounted on it. Secrets and cache folders are
        // left out, as in Docker: a new value does not run it again.
        let seen: Vec<_> = crate::build_cache::diff(&before, &e.nodes)
            .into_iter()
            .filter(|n| {
                !mounted.unkeyed.iter().any(|t| {
                    n.path == *t || n.path.strip_prefix(t).is_some_and(|r| r.starts_with('/'))
                })
            })
            .collect();
        let key = crate::build_cache::key(&[
            parent,
            rest,
            &format!("{args:?} {:?} {:?} {flags:?}", e.args, e.cfg.env),
            &format!("{} {}", e.cfg.user, e.cfg.workdir),
            &crate::build_cache::digest(&seen),
        ]);
        let fresh = p.fresh(e);
        let cached = (!fresh)
            .then(|| crate::build_cache::get(&key))
            .flatten()
            .and_then(|layer| crate::tar::read(&layer).ok().map(|items| (items, layer)));
        let layer = if let Some((items, layer)) = cached {
            crate::progress::cached();
            if !p.quiet && !crate::progress::enabled() {
                eprintln!("[loader] CACHED RUN {rest}");
            }
            e.nodes = before.clone();
            image::apply_layer(&items, &mut e.nodes)?;
            layer
        } else {
            // The proxies given to the build reach the command without being declared.
            let mut env: Vec<(String, String)> = p
                .args
                .iter()
                .filter(|(k, _)| PROXIES.iter().any(|x| x.eq_ignore_ascii_case(k)))
                .cloned()
                .collect();
            env.extend(mounted.env.iter().cloned());
            if let Some((guest, _)) = mounted.forward.first()
                && !e.cfg.env.iter().any(|(k, _)| k == "SSH_AUTH_SOCK")
            {
                let path = guest.split('\t').next().unwrap_or_default();
                env.push(("SSH_AUTH_SOCK".to_string(), path.to_string()));
            }
            run(e, args, &flags, &env, &mounted.forward, &[])?;
            mounted.save_caches(&e.nodes);
            mounted.remove(&mut e.nodes, &before);
            let layer = crate::build_cache::layer(&crate::build_cache::diff(&before, &e.nodes));
            if let Err(er) = crate::build_cache::put(&key, &layer) {
                eprintln!("[loader] warning: build cache: {er}");
            }
            layer
        };
        // What it left decides whether the next steps can be reused.
        e.key = crate::build_cache::key(&[&key, &crate::sha256::hex(&layer)]);
        e.made = crate::build_cache::created(&key);
        p.cache.used.borrow_mut().push(key);
        Ok(())
    }

    fn copy(&self, e: &mut Stage, inst: &str, rest: &str) -> Result<(), String> {
        let p = self.p;
        let (first, docs) = heredocs(rest);
        let ex = expand_with(&first, &e.args, true)?;
        let mut words = split_words(&ex);
        let (mut from, mut owner, mut chmod, mut checksum) = (None, None, None, None);
        let mut exclude: Vec<String> = Vec::new();
        let (mut parents, mut keep_git, mut unpack) = (false, false, None);
        let mut flag_error = None;
        words.retain(|x| {
            let Some(flag) = x.strip_prefix("--") else {
                return true;
            };
            if flag.is_empty() {
                return true;
            }
            let (k, v) = flag.split_once('=').unwrap_or((flag, "true"));
            match k {
                "parents" => parents = v != "false",
                "from" => from = Some(v.to_string()),
                "chown" => owner = Some(v.to_string()),
                "chmod" => chmod = Some(v.to_string()),
                "checksum" => checksum = Some(v.to_string()),
                "keep-git-dir" => keep_git = v != "false",
                "unpack" => unpack = Some(v != "false"),
                "exclude" => exclude.push(v.trim_matches('/').to_string()),
                // A layer of its own either way: nothing else to do.
                "link" => {}
                _ => flag_error = Some(format!("unknown flag: {x}")),
            }
            false
        });
        if let Some(er) = flag_error {
            return Err(er);
        }
        if let Some(m) = &chmod {
            chmod_of(m, 0)?;
        }
        let start = e.nodes.clone();
        let ign = {
            let mut v = self.ignore.0.clone();
            for x in exclude {
                v.push((false, format!("**/{x}")));
                v.push((false, x));
            }
            Ignore(v)
        };
        if words.len() < 2 {
            return Err("missing source and destination".into());
        }
        let dest_txt = words.pop().expect("has a destination");
        let owner = owner.map(|d| resolve_owner(&e.nodes, &d)).transpose()?;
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
            || dest_txt == "."
            || e.nodes
                .get(&dest)
                .is_some_and(|n| n.mode & S_IFMT == S_IFDIR)
            || words.len() > 1
            || words.iter().any(|s| s.contains(['*', '?']));
        let below = |name: &str| format!("{}/{name}", dest.trim_end_matches('/'));
        if !docs.is_empty() {
            for s in words.iter().filter(|w| w.starts_with("<<")) {
                let key = s
                    .trim_start_matches('<')
                    .trim_start_matches('-')
                    .trim_matches(['"', '\'']);
                let d = docs
                    .iter()
                    .find(|d| d.name == key)
                    .ok_or_else(|| format!("{s}: here-document not found"))?;
                let text = if d.quoted {
                    d.body.clone()
                } else {
                    expand_with(&d.body, &e.args, false)?
                };
                let target = if dest_dir {
                    below(&d.name)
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
        if let Some(reference) = from {
            let source = self.tree(&reference)?;
            for s in &words {
                let (s, skip) = parents_split(s);
                let hits = if s.contains(['*', '?']) {
                    let pattern = normalize(&s);
                    source
                        .keys()
                        .filter(|c| glob_match_text(&pattern, c))
                        .cloned()
                        .collect()
                } else {
                    vec![s.clone()]
                };
                if hits.is_empty() {
                    return Err(format!("{s}: not found"));
                }
                for s in hits {
                    // The content of a folder goes into the destination; a file keeps its name.
                    let is_folder = source
                        .get(&normalize(&s))
                        .is_none_or(|n| n.mode & S_IFMT == S_IFDIR);
                    let target = if parents {
                        below(&parents_tail(&s, skip))
                    } else if dest_dir && !is_folder {
                        below(s.rsplit('/').next().unwrap_or(&s))
                    } else {
                        dest.clone()
                    };
                    copy_of_nodes(&mut e.nodes, &source, &s, &target, owner)?;
                }
            }
        } else {
            for s in &words {
                if inst == "ADD" && (crate::builder::is_git(s) || crate::builder::is_url(s)) {
                    let (u, g) = owner.unwrap_or((0, 0));
                    if crate::builder::is_git(s) {
                        let git = crate::builder::GitSource::parse(s)
                            .keep(keep_git)
                            .check(checksum.as_deref());
                        let token = p.secrets.iter().find(|(k, _)| k == "GIT_AUTH_TOKEN");
                        let (dir, scratch) = git.fetch(token.map(|t| t.1.as_path()))?;
                        let copied =
                            host_copy(&mut e.nodes, &dir, "", &dest, (u, g), &Ignore(Vec::new()));
                        let _ = std::fs::remove_dir_all(scratch);
                        copied?;
                        continue;
                    }
                    let data = crate::registry::fetch(s)?;
                    if let Some(want) = &checksum {
                        let got = format!("sha256:{}", crate::sha256::hex(&data));
                        if *want != got {
                            return Err(format!("digest mismatch {got}: {want}"));
                        }
                    }
                    let name = s
                        .split(['?', '#'])
                        .next()
                        .unwrap_or(s)
                        .rsplit('/')
                        .next()
                        .filter(|n| !n.is_empty())
                        .unwrap_or("index.html");
                    let target = if dest_dir { below(name) } else { dest.clone() };
                    // A download is only unpacked when asked to.
                    if unpack == Some(true) && is_tar(&data) {
                        extract_tar(&mut e.nodes, &data, &dest, owner)?;
                    } else {
                        put(&mut e.nodes, &target, S_IFREG | 0o600, u, g, data.into());
                    }
                    continue;
                }
                let (clean, skip) = parents_split(s);
                let hits = list_with_glob(p.context, &clean);
                let missing = |path: &str| {
                    format!(
                        "failed to compute cache key: \"/{}\": not found",
                        normalize(path).trim_start_matches('/')
                    )
                };
                if hits.is_empty() {
                    return Err(missing(&clean));
                }
                for rel in hits {
                    let rel = normalize(&rel)[1..].to_string();
                    if !rel.is_empty() && ign.is_ignored(&rel) {
                        return Err(format!("{rel}: excluded by .dockerignore"));
                    }
                    let origin: PathBuf = p.context.join(&rel);
                    if origin.symlink_metadata().is_err() {
                        return Err(missing(&rel));
                    }
                    let name = rel.rsplit('/').next().unwrap_or(&rel);
                    let is_folder = origin.is_dir();
                    let target = if parents {
                        below(&parents_tail(&rel, skip))
                    } else if dest_dir && !is_folder {
                        below(name)
                    } else {
                        dest.clone()
                    };
                    // A local archive is unpacked by `ADD`, whatever it is called.
                    if inst == "ADD" && !is_folder && unpack != Some(false) {
                        let data = std::fs::read(&origin).map_err(|er| er.to_string())?;
                        if is_tar(&data) {
                            extract_tar(&mut e.nodes, &data, &dest, owner)?;
                            continue;
                        }
                    }
                    host_copy(
                        &mut e.nodes,
                        &origin,
                        &rel,
                        &target,
                        owner.unwrap_or((0, 0)),
                        &ign,
                    )?;
                }
            }
        }
        if let Some(mode) = chmod {
            for (c, n) in e.nodes.iter_mut() {
                let changed = start
                    .get(c)
                    .is_none_or(|o| o.data != n.data || o.mode != n.mode);
                if changed {
                    n.mode = (n.mode & S_IFMT) | chmod_of(&mode, n.mode)?;
                }
            }
        }
        // By content, so that a changed file runs the steps after it again.
        let copied = crate::build_cache::diff(&start, &e.nodes);
        e.key = crate::build_cache::key(&[&e.key, &crate::build_cache::digest(&copied)]);
        Ok(())
    }

    /// Every instruction but `FROM`.
    fn instruction(
        &self,
        e: &mut Stage,
        inst: &str,
        rest: &str,
        parent: &str,
    ) -> Result<(), String> {
        let expand = |s: &str, vars: &BTreeMap<String, String>| expand_with(s, vars, true);
        match inst {
            "ARG" => {
                for w in split_words(rest) {
                    let (k, d) = w.split_once('=').unwrap_or((&w, ""));
                    let value = match self.p.args.iter().find(|(a, _)| a == k) {
                        Some((_, v)) => Some(v.clone()),
                        None if w.contains('=') => Some(expand(d, &e.args)?),
                        None => self.globals.get(k).cloned(),
                    };
                    if let Some(value) = value
                        && !e.cfg.env.iter().any(|(c, _)| c == k)
                    {
                        e.args.insert(k.to_string(), value);
                    }
                }
            }
            "ENV" => {
                let ex = expand(rest, &e.args)?;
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
                        .ok_or("ENV without a value")?;
                    vec![(k.to_string(), v.trim().to_string())]
                };
                for (k, v) in pairs {
                    e.cfg.env.retain(|(c, _)| *c != k);
                    e.cfg.env.push((k.clone(), v.clone()));
                    e.args.insert(k, v);
                }
            }
            "WORKDIR" => {
                let d = expand(rest, &e.args)?;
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
            "USER" => e.cfg.user = expand(rest, &e.args)?,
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
            "RUN" => self.run(e, rest, parent)?,
            "COPY" | "ADD" => self.copy(e, inst, rest)?,
            // Metadata that only describes the image to whoever runs it.
            "HEALTHCHECK" => {
                e.cfg.health = Some(healthcheck(&expand(rest, &e.args)?, &e.shell)?);
            }
            "EXPOSE" => {
                for w in split_words(&expand(rest, &e.args)?) {
                    let (port, proto) = w.split_once('/').unwrap_or((&w, "tcp"));
                    let ok = !port.is_empty()
                        && port.split('-').all(|n| n.parse::<u16>().is_ok())
                        && ["tcp", "udp", "sctp"].contains(&proto);
                    if !ok {
                        return Err(format!("invalid EXPOSE: {w}"));
                    }
                    let entry = format!("{port}/{proto}");
                    if !e.cfg.exposed.contains(&entry) {
                        e.cfg.exposed.push(entry);
                    }
                }
            }
            "LABEL" => {
                let ex = expand(rest, &e.args)?;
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
                        .ok_or("LABEL without a value")?;
                    vec![(k.to_string(), v.trim().to_string())]
                };
                for (k, v) in pairs {
                    e.cfg.labels.retain(|(c, _)| *c != k);
                    e.cfg.labels.push((k, v));
                }
            }
            "VOLUME" => {
                let ex = expand(rest, &e.args)?;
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
                let s = expand(rest, &e.args)?;
                crate::compose::signal_number(&s)?;
                e.cfg.stop_signal = s;
            }
            "MAINTAINER" => e.cfg.author = expand(rest, &e.args)?,
            "ONBUILD" => {
                let (i, _) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                if matches!(
                    i.to_ascii_uppercase().as_str(),
                    "FROM" | "ONBUILD" | "MAINTAINER"
                ) {
                    return Err(format!("ONBUILD {i} is not allowed"));
                }
                e.cfg.onbuild.push(rest.to_string());
            }
            other => return Err(format!("unknown instruction: {other}")),
        }
        Ok(())
    }
}

/// Whether `ADD` unpacks this: a tar archive, compressed or not.
fn is_tar(data: &[u8]) -> bool {
    image::decompress(data)
        .is_ok_and(|raw| raw.len() >= 512 && crate::tar::read(&raw).is_ok_and(|e| !e.is_empty()))
}

/// `--chmod`: octal (`755`) or symbolic (`u+x,go=r`) over the mode the entry has.
fn chmod_of(text: &str, mode: u32) -> Result<u32, String> {
    let invalid = || format!("invalid chmod parameter: '{text}'");
    if let Ok(m) = u32::from_str_radix(text, 8) {
        return Ok(m & 0o7777);
    }
    let mut out = mode & 0o7777;
    for clause in text.split(',') {
        let at = clause.find(['+', '-', '=']).ok_or_else(invalid)?;
        let (who, rest) = clause.split_at(at);
        let mut mask = 0;
        for w in who.chars() {
            mask |= match w {
                'u' => 0o4700,
                'g' => 0o2070,
                'o' => 0o1007,
                'a' => 0o7777,
                _ => return Err(invalid()),
            };
        }
        if mask == 0 {
            mask = 0o7777;
        }
        let mut bits = 0;
        for p in rest[1..].chars() {
            bits |= match p {
                'r' => 0o444,
                'w' => 0o222,
                'x' => 0o111,
                'X' if mode & S_IFMT == S_IFDIR || mode & 0o111 != 0 => 0o111,
                'X' => 0,
                's' => 0o6000,
                't' => 0o1000,
                _ => return Err(invalid()),
            };
        }
        match &rest[..1] {
            "+" => out |= bits & mask,
            "-" => out &= !(bits & mask),
            _ => out = (out & !mask) | (bits & mask),
        }
    }
    Ok(out)
}

/// A device of `RUN --device`, as BuildKit resolves it: the flags of the CDI devices the
/// request names. A GPU no spec names is the one `--gpus` gives; any other device nobody has
/// is left out unless required. False: using it needs the `device` entitlement.
pub fn build_device(
    request: &str,
    required: bool,
    allow: &[String],
    flags: &mut Vec<String>,
) -> Result<bool, String> {
    let allowed = allow.iter().any(|a| a == "device");
    let found = crate::cdi::matching(crate::cdi::devices(), request);
    if found.is_empty() {
        if request.starts_with("nvidia.com/gpu") {
            flags.push("--gpus=all".into());
            return Ok(allowed);
        }
        return match required {
            true => Err(format!("unresolvable CDI devices {request}")),
            false => Ok(true),
        };
    }
    for device in found {
        if !allowed && !device.auto_allow {
            return Ok(false);
        }
        flags.push(format!("--device={}", device.name));
    }
    Ok(true)
}

/// The stage a build ends in, by name, and the text with that name: a frontend takes a number
/// after `--mount`'s `from=` for an image, so a last stage without a name is given one.
pub fn named_target(p: &Request) -> Result<(String, String), String> {
    if let Some(t) = &p.target {
        return Ok((t.clone(), p.text.to_string()));
    }
    let last = located(p.text)
        .into_iter()
        .rfind(|i| i.name == "FROM")
        .ok_or("the Dockerfile has no FROM")?;
    let words = split_words(&last.rest);
    if let Some(at) = words.iter().position(|w| w.eq_ignore_ascii_case("as"))
        && let Some(name) = words.get(at + 1)
    {
        return Ok((name.clone(), p.text.to_string()));
    }
    let mut text = String::new();
    for (n, line) in p.text.lines().enumerate() {
        text.push_str(line);
        if n + 1 == last.end {
            text.push_str(" AS elfo-target");
        }
        text.push('\n');
    }
    Ok(("elfo-target".to_string(), text))
}

/// Records the steps whose layer is among `layers`, those of the image: what `inline` and
/// `mode=min` caches carry. An `inline` one goes into the configuration.
fn ship(p: &Request, layers: &[&[u8]], config: &mut image::Config) {
    let in_image: Vec<String> = p
        .cache
        .used
        .borrow()
        .iter()
        .filter(|k| {
            crate::build_cache::get(k).is_some_and(|layer| layers.iter().any(|l| *l == &layer[..]))
        })
        .cloned()
        .collect();
    if p.cache.inline && p.cache.keyed {
        config.inline_cache = p.cache.buildkit.borrow().inline_field(layers);
    } else if p.cache.inline {
        let entries: Vec<(String, Vec<u8>)> = in_image
            .iter()
            .filter_map(|k| Some((k.clone(), crate::build_cache::get(k)?)))
            .collect();
        config.inline_cache = crate::build_cache::remote::inline_field(&entries);
    }
    *p.cache.shipped.borrow_mut() = in_image;
}

impl Request<'_> {
    /// Whether the steps of this stage are done again.
    fn fresh(&self, e: &Stage) -> bool {
        self.cache.off
            || e.name
                .as_ref()
                .is_some_and(|n| self.cache.off_stages.contains(n))
    }
}

/// Executes the Dockerfile and returns the target stage's image (tar).
pub fn build(p: &Request, name: Option<&str>) -> Result<Vec<u8>, String> {
    match gateway::frontend_of(p.text, &p.args).or_else(|| p.cache.frontend.clone()) {
        Some(frontend) => gateway::build(p, &frontend, name),
        None => stages(p, name),
    }
    .inspect_err(|e| crate::progress::done(Some(e)))
}

fn stages(p: &Request, name: Option<&str>) -> Result<Vec<u8>, String> {
    let ins = instructions(p.text);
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
    // `ARG` before the first `FROM`.
    let given = |k: &str| p.args.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
    let first = ins
        .iter()
        .position(|(i, _)| i == "FROM")
        .unwrap_or(ins.len());
    for (inst, rest) in &ins[..first] {
        if inst != "ARG" {
            return Err(format!(
                "{inst}: the instruction comes before the first FROM"
            ));
        }
        for w in split_words(rest) {
            let (k, d) = w.split_once('=').unwrap_or((&w, ""));
            let value = match given(k) {
                Some(v) => v,
                None if w.contains('=') => expand_with(d, &globals, true)?,
                None => continue,
            };
            globals.insert(k.to_string(), value);
        }
    }
    let plan = Plan::of(&ins[first..], &globals, p.target.as_deref())?;
    let mut b = Builder {
        p,
        globals,
        plan,
        stages: Vec::new(),
        ignore: Ignore::read(p.context, p.ignore.as_deref()),
    };
    let mut current: Option<Stage> = None;
    let mut queue: std::collections::VecDeque<(usize, String, String)> = ins[first..]
        .iter()
        .enumerate()
        .map(|(n, (i, r))| (first + n + 1, i.clone(), r.clone()))
        .collect();
    let (mut stage, mut step, mut seen) = (0, 0, 0);
    let lines = located(p.text);
    while let Some((num, inst, rest)) = queue.pop_front() {
        let context = |e: String| {
            if let Some(i) = lines.get(num - 1) {
                crate::progress::failed_at(None, p.text, i.start, i.end);
            }
            if e.starts_with("process \"") {
                e
            } else {
                format!("Dockerfile, instruction {num} ({inst}): {e}")
            }
        };
        if inst == "FROM" {
            if let Some(s) = current.take() {
                b.stages.push(Some(s));
            }
            stage = seen;
            seen += 1;
            step = 0;
            if stage > b.plan.target {
                break;
            }
            if !b.plan.needed[stage] {
                // Nothing the target uses comes from this stage: skip it.
                b.stages.push(None);
                while queue.front().is_some_and(|(_, i, _)| i != "FROM") {
                    queue.pop_front();
                }
                continue;
            }
        }
        if is_step(&inst) {
            step += 1;
            crate::progress::start(&format!("{} {inst} {rest}", b.plan.label(stage, step)));
        }
        if inst == "FROM" {
            let (base, stage_name) = from_of(&rest, &b.globals).map_err(context)?;
            let base = b.base(&base).map_err(context)?;
            // Only what the base put in its environment passes on: an ARG belongs to its stage.
            let mut args: BTreeMap<String, String> = BTreeMap::new();
            for (k, v) in &base.cfg.env {
                args.insert(k.clone(), v.clone());
            }
            let mut s = Stage {
                name: stage_name,
                nodes: base.nodes,
                cfg: base.cfg,
                layers: base.layers,
                shell: vec!["/bin/sh".into(), "-c".into()],
                args,
                key: base.key,
                made: None,
            };
            // What the base says without a time is as old as the base.
            for h in s.cfg.history.iter_mut().filter(|h| h.created.is_empty()) {
                h.created = s.cfg.created.clone();
            }
            // What the base image asked to run when something is built on it (ONBUILD).
            let triggers = std::mem::take(&mut s.cfg.onbuild);
            for t in triggers.iter().rev() {
                let (i, r) = t.split_once(char::is_whitespace).unwrap_or((t, ""));
                queue.push_front((num, i.to_ascii_uppercase(), r.trim().to_string()));
            }
            current = Some(s);
            continue;
        }
        let e = current.as_mut().expect("a stage after FROM");
        // Every instruction is part of what comes after it.
        let parent = e.key.clone();
        e.key = crate::build_cache::key(&[&parent, &inst, &rest]);
        let before = matches!(inst.as_str(), "RUN" | "COPY" | "ADD" | "WORKDIR" | "VOLUME")
            .then(|| e.nodes.clone());
        b.instruction(e, &inst, &rest, &parent).map_err(context)?;
        // What it changed is a layer of its own.
        let mut empty = true;
        if let Some(before) = before {
            let changed = crate::build_cache::diff(&before, &e.nodes);
            let layer = image::layer_of(&changed);
            // A `RUN` asked the cache before running; the others are cheap to do again, and
            // the cache tells that they are what they were, and since when.
            if inst != "RUN" {
                let key = crate::build_cache::key(&["layer", &e.key]);
                if !b.p.fresh(e) && crate::build_cache::get(&key).is_some_and(|old| old == layer) {
                    crate::progress::cached();
                    if !p.quiet && !crate::progress::enabled() {
                        eprintln!("[loader] CACHED {inst} {rest}");
                    }
                } else if let Err(er) = crate::build_cache::put(&key, &layer) {
                    eprintln!("[loader] warning: build cache: {er}");
                }
                e.made = crate::build_cache::created(&key);
                p.cache.used.borrow_mut().push(key);
            }
            if !changed.is_empty() {
                empty = false;
                e.layers.push(std::rc::Rc::new(layer));
            }
        }
        // Steps have the time of their layer; the rest, that of what is before them.
        if let Some(at) = e.made.take() {
            e.cfg.created = crate::engine::iso8601(at);
        }
        e.cfg.history.push(image::History {
            created_by: format!("{inst} {rest}"),
            empty_layer: empty,
            created: e.cfg.created.clone(),
            ..image::History::default()
        });
    }
    crate::progress::done(None);
    if let Some(s) = current.take() {
        b.stages.push(Some(s));
    }
    let target = b.plan.target;
    let last = b
        .stages
        .get_mut(target)
        .and_then(Option::take)
        .ok_or("the target stage was not built")?;
    let mut cfg = last.cfg;
    for (k, v) in &p.labels {
        cfg.labels.retain(|(c, _)| c != k);
        cfg.labels.push((k.clone(), v.clone()));
    }
    let layers: Vec<&[u8]> = last.layers.iter().map(|l| l.as_slice()).collect();
    ship(p, &layers, &mut cfg);
    // An image needs a layer, if only an empty one.
    let mut layers = layers;
    let nothing = image::layer_of(&[]);
    if layers.is_empty() {
        layers.push(&nothing);
    }
    Ok(image::pack_layers(&layers, &cfg, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chown_owns_what_an_archive_unpacks() {
        let mut w = crate::tar::Writer::default();
        w.write(&crate::tar::Item {
            path: "f".into(),
            kind: crate::tar::FILE,
            mode: 0o644,
            uid: 7,
            gid: 8,
            data: b"x".to_vec(),
            ..Default::default()
        });
        let tar = w.close();
        let mut kept = Nodes::new();
        extract_tar(&mut kept, &tar, "/d", None).unwrap();
        assert_eq!((kept["/d/f"].uid, kept["/d/f"].gid), (7, 8));
        let mut owned = Nodes::new();
        extract_tar(&mut owned, &tar, "/d", Some((1000, 1001))).unwrap();
        assert_eq!((owned["/d/f"].uid, owned["/d/f"].gid), (1000, 1001));
    }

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
        let e = |s, v| expand_with(s, v, true).unwrap();
        assert_eq!(e("$A-${A}-${B:-d}-${A:+s}-\\$A", &v), "1-1-d-s-$A");
        assert_eq!(e("'$A' \"it's $A\"", &v), "'$A' \"it's 1\"");
        let v: BTreeMap<String, String> = [("P".to_string(), "a/b/c.tar.gz".to_string())].into();
        assert_eq!(
            e("${P##*/} ${P#*/} ${P%.*} ${P%%.*}", &v),
            "c.tar.gz b/c.tar.gz a/b/c.tar a/b/c"
        );
        assert_eq!(
            e("${P/b/x} ${P//\\//-} ${N-d}${P+s}", &v),
            "a/x/c.tar.gz a-b-c.tar.gz ds"
        );
        assert!(expand_with("${N?missing}", &v, true).is_err());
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
            ignore: None,
            cache: &Cache::default(),
            ssh: vec![],
            run_flags: vec![],
            allow: vec![],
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
            ignore: None,
            cache: &Cache::default(),
            ssh: vec![],
            run_flags: vec![],
            allow: vec![],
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
