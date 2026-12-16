//! Frontends named by `# syntax=` (or `BUILDKIT_SYNTAX`): the image runs as a container and
//! calls the gateway API of BuildKit (`moby.buildkit.v1.frontend.LLBBridge`) on its standard
//! input and output. It asks for what is to be built in LLB, which is solved here. The
//! Dockerfile frontend of Docker (`docker/dockerfile`) is one of them.

use super::exec::Containers;
use super::llb::{Out, Solver};
use super::{Request, base_of, load_image};
use crate::api::buildkit::pong;
use crate::api::grpc::{self, Call};
use crate::api::h2::H2;
use crate::api::net::{Conn, Reader, Stream};
use crate::api::proto::{self, Writer};
use crate::image::{self, Node};
use crate::json;
use std::collections::HashMap;
use std::io::{self, BufReader, Read, Write};
use std::process::{ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};

/// The frontend the Dockerfile (or `--build-arg BUILDKIT_SYNTAX`) asks for, with its arguments:
/// as in BuildKit, a named one is pulled and run, the Dockerfile frontend of Docker included.
pub fn frontend_of(text: &str, args: &[(String, String)]) -> Option<String> {
    let given = args
        .iter()
        .find(|(k, _)| k == "BUILDKIT_SYNTAX")
        .map(|(_, v)| v.clone());
    let line = given.or_else(|| directive(text))?;
    (!line.trim().is_empty()).then_some(line)
}

/// `# syntax=…`, in the directives at the top of the file.
fn directive(text: &str) -> Option<String> {
    for line in text.lines() {
        let (key, value) = line.trim().strip_prefix('#')?.split_once('=')?;
        match key.trim().to_ascii_lowercase().as_str() {
            "syntax" => return Some(value.trim().to_string()),
            "escape" | "check" => {}
            _ => return None,
        }
    }
    None
}

/// The standard input and output of the frontend as one connection.
struct Pipes {
    from: Mutex<ChildStdout>,
    to: Mutex<Option<ChildStdin>>,
}

impl Conn for Pipes {
    fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.from.lock().expect("frontend").read(buf)
    }
    fn send(&self, buf: &[u8]) -> io::Result<()> {
        match self.to.lock().expect("frontend").as_mut() {
            Some(to) => to.write_all(buf).and_then(|()| to.flush()),
            None => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }
    fn finish(&self) {
        self.to.lock().expect("frontend").take();
    }
}

/// The answer of a call: the message, or the text of the error.
type Answer = Result<Writer, String>;

struct Job {
    path: String,
    message: Vec<u8>,
    answer: mpsc::Sender<Answer>,
}

/// One result the frontend asked for.
struct Solved {
    out: Out,
    /// `containerimage.config` and the like, of a solve made by another frontend.
    metadata: Vec<(String, Vec<u8>)>,
}

/// What a solve gives: the files, and what comes with them.
type Image = (Out, Vec<(String, Vec<u8>)>);

/// What a frontend ended with.
struct Returned {
    out: Out,
    metadata: HashMap<String, Vec<u8>>,
}

struct Bridge<'a, 'b> {
    p: &'a Request<'b>,
    solver: Solver<'a, 'b>,
    refs: HashMap<String, Solved>,
    returned: Option<Result<Returned, String>>,
    containers: Arc<Containers>,
}

impl Bridge<'_, '_> {
    fn call(&mut self, path: &str, message: &[u8]) -> Answer {
        let method = path.rsplit('/').next().unwrap_or(path);
        let mut r = Writer::new();
        match method {
            "Ping" => {
                let mut r = pong();
                for name in ["gateway.exec", "gateway.exec.signals"] {
                    let mut cap = Writer::new();
                    cap.string(1, name).uint(2, 1);
                    r.message(1, &cap);
                }
                return Ok(r);
            }
            "NewContainer" => {
                let mounts: Vec<&[u8]> = proto::all(message, 2).collect();
                let refs = &self.refs;
                let (nodes, forward) = self
                    .solver
                    .container(&mounts, &|id| refs.get(id).map(|s| s.out.clone()))?;
                let mut flags = self.p.run_flags.clone();
                if proto::uint(message, 3) == 2 {
                    flags.push("--network=none".into());
                }
                for host in proto::all(message, 6) {
                    let (name, ip) = (proto::string(host, 1), proto::string(host, 2));
                    flags.push(format!("--add-host={name}:{ip}"));
                }
                let hostname = proto::string(message, 7);
                if !hostname.is_empty() {
                    flags.push(format!("--hostname={hostname}"));
                }
                let id = proto::string(message, 1);
                let secrets = self.p.secrets.clone();
                self.containers
                    .create(&id, nodes, flags, forward, secrets)?;
            }
            "ReleaseContainer" => self.containers.release(&proto::string(message, 1)),
            "ResolveImageConfig" => {
                let name = proto::string(message, 1);
                let (digest, config) = self.config(&name)?;
                r.string(1, &digest).bytes(2, &config).string(3, &name);
            }
            "ResolveSourceMeta" => {
                let source = proto::bytes(message, 1);
                let identifier = proto::string(source, 1);
                r.message(1, &Writer(source.to_vec()));
                if let Some(name) = identifier.strip_prefix("docker-image://") {
                    let (digest, config) = self.config(name)?;
                    let mut m = Writer::new();
                    m.string(1, &digest).bytes(2, &config);
                    r.message(2, &m);
                }
            }
            "Solve" => return self.solve(message),
            "Evaluate" => {
                self.reference(&proto::string(message, 1))?;
            }
            "ReadFile" => {
                let out = self.reference(&proto::string(message, 1))?;
                let node = out.lookup(&proto::string(message, 2))?;
                let mut data: &[u8] = &node.data;
                if let Some(range) = proto::all(message, 3).last() {
                    let from = (proto::uint(range, 1) as usize).min(data.len());
                    let length = proto::uint(range, 2) as usize;
                    data = &data[from..from.saturating_add(length).min(data.len())];
                }
                r.bytes(1, data);
            }
            "ReadDir" => {
                let out = self.reference(&proto::string(message, 1))?;
                let folder = out.lookup(&proto::string(message, 2))?.path.clone();
                let pattern = proto::string(message, 3);
                let below = format!("{}/", folder.trim_end_matches('/'));
                for (path, node) in out.nodes.range(below.clone()..) {
                    let Some(name) = path.strip_prefix(&below) else {
                        break;
                    };
                    let wanted = pattern.is_empty() || super::glob_match_text(&pattern, name);
                    if !name.is_empty() && !name.contains('/') && wanted {
                        r.message(1, &stat(name, node));
                    }
                }
            }
            "StatFile" => {
                let out = self.reference(&proto::string(message, 1))?;
                let node = out.lookup(&proto::string(message, 2))?;
                let name = node.path.rsplit('/').next().unwrap_or_default();
                r.message(1, &stat(name, &node));
            }
            "Warn" => {
                let short = proto::string(message, 3);
                eprintln!("WARNING: {short}");
            }
            "Inputs" => {}
            "Return" => self.ended(message),
            other => return Err(format!("unimplemented: {other}")),
        }
        Ok(r)
    }

    fn config(&mut self, name: &str) -> Result<(String, Vec<u8>), String> {
        load_image(name, self.p.pull)?;
        let file = super::stored(name).ok_or("the pulled image vanished")?;
        let bytes = std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let (config, _) = image::blobs(&bytes)?;
        // The registry's digest of a pulled image; a built one is known by its id.
        let digest = match crate::images::repo_digest(name) {
            Some(digest) => digest,
            None => format!("sha256:{}", image::read_bytes(&bytes)?.id),
        };
        Ok((digest, config))
    }

    fn reference(&self, id: &str) -> Result<Out, String> {
        self.refs
            .get(id)
            .map(|s| s.out.clone())
            .ok_or_else(|| format!("no such ref: {id}"))
    }

    fn solve(&mut self, message: &[u8]) -> Answer {
        let frontend = proto::string(message, 2);
        let definition = proto::bytes(message, 1);
        let (out, metadata) = if frontend.is_empty() {
            (self.solver.definition(definition)?, Vec::new())
        } else {
            self.other(&frontend, &proto::map(message, 3))?
        };
        let id = format!("ref-{}", self.refs.len() + 1);
        let mut reference = Writer::new();
        reference.string(1, &id);
        if !definition.is_empty() {
            reference.message(2, &Writer(definition.to_vec()));
        }
        let mut result = Writer::new();
        result.message(3, &reference);
        for (k, v) in &metadata {
            result.entry(10, k, v);
        }
        self.refs.insert(id.clone(), Solved { out, metadata });
        let mut r = Writer::new();
        // `ref` is what clients older than inline results read.
        r.string(1, &id).message(3, &result);
        Ok(r)
    }

    /// A solve that asks for a frontend: the Dockerfile one, or another image.
    fn other(&mut self, frontend: &str, options: &[(String, String)]) -> Result<Image, String> {
        let option = |name: &str| {
            options
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        };
        let mut args = Vec::new();
        let mut labels = Vec::new();
        for (k, v) in options {
            if let Some(k) = k.strip_prefix("build-arg:") {
                if k != "BUILDKIT_SYNTAX" {
                    args.push((k.to_string(), v.clone()));
                }
            } else if let Some(k) = k.strip_prefix("label:") {
                labels.push((k.to_string(), v.clone()));
            }
        }
        let folder = self.p.context;
        let filename = option("filename").unwrap_or("Dockerfile");
        let dockerfile = self.solver.local("dockerfile")?;
        let text = dockerfile.lookup(&format!("/{filename}"))?;
        let text = String::from_utf8_lossy(&text.data).into_owned();
        let request = Request {
            text: &text,
            context: folder,
            args,
            target: option("target").map(str::to_string),
            labels,
            pull: self.p.pull,
            secrets: self.p.secrets.clone(),
            ssh: self.p.ssh.clone(),
            contexts: self.p.contexts.clone(),
            ignore: self.p.ignore.clone(),
            cache: self.p.cache,
            run_flags: self.p.run_flags.clone(),
            allow: self.p.allow.clone(),
            quiet: self.p.quiet,
        };
        let tar = if frontend == "gateway.v0" {
            let source = option("source").ok_or("gateway.v0 needs source=")?;
            build(&request, source, None)?
        } else if frontend.starts_with("dockerfile") {
            super::stages(&request, None)?
        } else {
            return Err(format!("frontend {frontend} is not known"));
        };
        let (config, _) = image::blobs(&tar)?;
        let base = base_of(&tar)?;
        let time = serde_json::from_slice::<serde_json::Value>(&config)
            .ok()
            .and_then(|c| crate::images::parse_time(c["created"].as_str()?));
        let out = Out {
            time,
            nodes: Arc::new(base.nodes),
            layers: base.layers.iter().map(|l| Arc::new(l.to_vec())).collect(),
            key: base.key,
            cache: None,
        };
        Ok((out, vec![("containerimage.config".to_string(), config)]))
    }

    fn ended(&mut self, message: &[u8]) {
        if let Some(status) = proto::all(message, 2).last() {
            self.returned = Some(Err(proto::string(status, 2)));
            return;
        }
        let result = proto::bytes(message, 1);
        let mut metadata: HashMap<String, Vec<u8>> = proto::all(result, 10)
            .map(|e| (proto::string(e, 1), proto::bytes(e, 2).to_vec()))
            .collect();
        // One ref, or one for each platform.
        let mut id = proto::all(result, 3).last().map(|r| proto::string(r, 1));
        if id.is_none()
            && let Some(map) = proto::all(result, 4).last()
        {
            let refs: Vec<(String, String)> = proto::all(map, 1)
                .map(|e| (proto::string(e, 1), proto::string(proto::bytes(e, 2), 1)))
                .collect();
            let chosen = refs
                .iter()
                .find(|(platform, _)| platform == "linux/amd64")
                .or_else(|| refs.first());
            if let Some((platform, chosen)) = chosen {
                id = Some(chosen.clone());
                let key = "containerimage.config";
                if let Some(v) = metadata.get(&format!("{key}/{platform}")) {
                    metadata.insert(key.to_string(), v.clone());
                }
            }
        }
        let out = match id.filter(|i| !i.is_empty()) {
            Some(id) => match self.refs.get(&id) {
                Some(solved) => {
                    for (k, v) in &solved.metadata {
                        metadata.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                    solved.out.clone()
                }
                None => {
                    self.returned = Some(Err(format!("no such ref: {id}")));
                    return;
                }
            },
            None => Out::default(),
        };
        self.returned = Some(Ok(Returned { out, metadata }));
    }
}

/// `fsutil.types.Stat`, whose mode is that of Go's `os.FileMode`.
fn stat(name: &str, node: &Node) -> Writer {
    use crate::files::{S_IFDIR, S_IFLNK, S_IFMT};
    let kind = match node.mode & S_IFMT {
        S_IFDIR => 1u64 << 31,
        S_IFLNK => 1 << 27,
        _ => 0,
    };
    let mut s = Writer::new();
    s.string(1, name)
        .uint(2, kind | u64::from(node.mode & 0o777))
        .uint(3, u64::from(node.uid))
        .uint(4, u64::from(node.gid));
    if node.mode & S_IFMT == S_IFLNK {
        s.string(7, &String::from_utf8_lossy(&node.data));
    } else if node.mode & S_IFMT != S_IFDIR {
        s.uint(5, node.data.len() as u64);
    }
    s
}

/// The environment BuildKit gives a frontend.
fn environment(line: &str, p: &Request, call: Option<&str>) -> Vec<(String, String)> {
    let mut options = vec![
        ("source".to_string(), first_word(line).to_string()),
        ("cmdline".to_string(), line.to_string()),
        ("filename".to_string(), "Dockerfile".to_string()),
    ];
    if let Some(target) = &p.target {
        options.push(("target".to_string(), target.clone()));
    }
    for (k, v) in &p.args {
        options.push((format!("build-arg:{k}"), v.clone()));
    }
    for (k, v) in &p.labels {
        options.push((format!("label:{k}"), v.clone()));
    }
    for (name, value) in &p.contexts {
        let value = if value.contains("://") {
            value.clone()
        } else {
            format!("local:{name}")
        };
        options.push((format!("context:{name}"), value));
    }
    if p.cache.off {
        options.push(("no-cache".to_string(), String::new()));
    }
    if p.pull {
        options.push(("image-resolve-mode".to_string(), "pull".to_string()));
    }
    if let Some(call) = call {
        options.push(("requestid".to_string(), format!("frontend.{call}")));
    }
    let mut env: Vec<(String, String)> = options
        .iter()
        .enumerate()
        .map(|(n, (k, v))| (format!("BUILDKIT_FRONTEND_OPT_{n}"), format!("{k}={v}")))
        .collect();
    let workers = serde_json::json!([{
        "ID": "elfo",
        "Labels": {"org.mobyproject.buildkit.worker.snapshotter": "overlayfs"},
        "Platforms": [{"architecture": "amd64", "os": "linux"}],
    }]);
    let id = format!("elfo-{}", std::process::id());
    env.push(("BUILDKIT_SESSION_ID".to_string(), id.clone()));
    env.push(("BUILDKIT_BUILD_REF".to_string(), id));
    env.push(("BUILDKIT_WORKERS".to_string(), workers.to_string()));
    env.push(("BUILDKIT_EXPORTEDPRODUCT".to_string(), "moby".to_string()));
    env
}

fn first_word(line: &str) -> &str {
    line.split_whitespace().next().unwrap_or(line)
}

/// Runs the frontend and answers it until it ends.
fn serve(p: &Request, line: &str, call: Option<&str>) -> Result<Returned, String> {
    let source = first_word(line);
    load_image(source, p.pull)?;
    let file = crate::store::find_image(source).ok_or("the pulled image vanished")?;
    let mut command = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    command.args(["run", "--rm", "-i", "--network=none"]);
    for (k, v) in environment(line, p, call) {
        command.arg("-e").arg(format!("{k}={v}"));
    }
    let mut child = command
        .arg(&file)
        .env_remove(crate::progress::VAR)
        .env_remove("ELFO_DUMP")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("frontend {source}: {e}"))?;
    // What it logs is not the client's to see (in BuildKit it goes to the daemon's log): its end
    // is kept for a frontend that dies without saying why.
    let mut errors = child.stderr.take().expect("piped");
    let log = std::thread::spawn(move || {
        let mut tail = Vec::new();
        let mut chunk = [0u8; 4096];
        while let Ok(n @ 1..) = errors.read(&mut chunk) {
            tail.extend_from_slice(&chunk[..n]);
            if tail.len() > 8192 {
                tail.drain(..tail.len() - 4096);
            }
        }
        String::from_utf8_lossy(&tail).trim().to_string()
    });
    let stream: Stream = Arc::new(Pipes {
        from: Mutex::new(child.stdout.take().expect("piped")),
        to: Mutex::new(child.stdin.take()),
    });
    let (jobs, calls) = mpsc::channel::<Job>();
    let jobs = Mutex::new(jobs);
    let connection = stream.clone();
    let containers = Arc::new(Containers::default());
    let executing = containers.clone();
    std::thread::spawn(move || {
        let input = BufReader::new(Reader(connection.clone()));
        let _ = H2::serve(connection, input, move |exchange, headers| {
            let mut call = Call::answer(exchange, headers);
            let path = call.path().to_string();
            // A process lasts as long as it likes: it does not hold the other calls up.
            if path.ends_with("/ExecProcess") {
                executing.exec(call);
                return;
            }
            let Ok(message) = call.recv() else { return };
            let (answer, answered) = mpsc::channel();
            let job = Job {
                path,
                message: message.unwrap_or_default(),
                answer,
            };
            if jobs.lock().expect("frontend").send(job).is_err() {
                return;
            }
            let _ = match answered.recv() {
                Ok(Ok(reply)) => call.send(&reply.0).and_then(|()| call.end(0, "")),
                Ok(Err(e)) => {
                    let code = if e.starts_with("unimplemented") {
                        grpc::UNIMPLEMENTED
                    } else {
                        grpc::UNKNOWN
                    };
                    call.end(code, &e)
                }
                Err(_) => Ok(()),
            };
        });
    });
    let scratch = Scratch::new(p)?;
    let mut bridge = Bridge {
        p,
        solver: Solver::new(p, &scratch.0),
        refs: HashMap::new(),
        returned: None,
        containers,
    };
    // The calls are answered one at a time, in the order they arrive.
    let status = loop {
        match calls.recv_timeout(std::time::Duration::from_millis(100)) {
            Ok(job) => {
                let answer = bridge.call(&job.path, &job.message);
                let _ = job.answer.send(answer);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break child.wait(),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                    break Ok(status);
                }
            }
        }
    };
    let status = status.map_err(|e| format!("frontend {source}: {e}"))?;
    match bridge.returned.take() {
        Some(result) => result,
        None => Err(format!(
            "frontend {source} ended without a result: {status}\n{}",
            log.join().unwrap_or_default()
        )),
    }
}

/// The client's `dockerfile` folder, as the frontend sees it.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(p: &Request) -> Result<Scratch, String> {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = crate::store::home()
            .join("tmp")
            .join(format!("frontend-{}-{n}", std::process::id()));
        let failed = |e: io::Error| format!("{}: {e}", dir.display());
        std::fs::create_dir_all(&dir).map_err(failed)?;
        std::fs::write(dir.join("Dockerfile"), p.text).map_err(failed)?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.0.join("Dockerfile"));
        let _ = std::fs::remove_dir(&self.0);
    }
}

/// The image the frontend `line` makes of this build.
pub fn build(p: &Request, line: &str, name: Option<&str>) -> Result<Vec<u8>, String> {
    let returned = serve(p, line, None)?;
    let mut config = match returned.metadata.get("containerimage.config") {
        Some(json) => {
            let text = std::str::from_utf8(json).map_err(|_| "image config: not UTF-8")?;
            image::config_of(&json::parse(text)?)
        }
        None => image::Config::default(),
    };
    // A frontend leaves the time to the builder: that of the last step, which the cache keeps,
    // so that a build made from it is the same image; else the last one the history knows.
    if config.created.is_empty()
        && let Some(at) = returned.out.time
    {
        config.created = crate::engine::iso8601(at);
    }
    if config.created.is_empty() {
        let known = config.history.iter().rev().find(|h| !h.created.is_empty());
        config.created = known.map(|h| h.created.clone()).unwrap_or_default();
    }
    for (k, v) in &p.labels {
        config.labels.retain(|(c, _)| c != k);
        config.labels.push((k.clone(), v.clone()));
    }
    p.cache.buildkit.borrow_mut().target = returned.out.cache;
    let mut layers: Vec<&[u8]> = returned.out.layers.iter().map(|l| l.as_slice()).collect();
    super::ship(p, &layers, &mut config);
    // An image needs a layer, if only an empty one.
    let nothing = image::layer_of(&[]);
    if layers.is_empty() {
        layers.push(&nothing);
    }
    Ok(image::pack_layers(&layers, &config, name))
}

/// `--call` of a custom frontend: what `docker build` prints of its answer, and the exit status.
pub fn call(p: &Request, line: &str, request: &str) -> Result<(String, u8), String> {
    let request = match request {
        "check" => "lint",
        other => other,
    };
    let returned = serve(p, line, Some(request))?;
    let meta = |key: &str| returned.metadata.get(key);
    let mut text = meta("result.txt")
        .map(|t| String::from_utf8_lossy(t).into_owned())
        .ok_or("the frontend does not answer this request")?;
    let mut status = meta("result.statuscode")
        .and_then(|s| String::from_utf8_lossy(s).trim().parse().ok())
        .unwrap_or(0);
    if request == "lint" {
        // The count and the status are the client's, from the list of warnings.
        let json: serde_json::Value = meta("result.json")
            .and_then(|j| serde_json::from_slice(j).ok())
            .unwrap_or_default();
        let found = json["warnings"].as_array().map_or(0, Vec::len);
        let count = match found {
            0 => "Check complete, no warnings found.\n".to_string(),
            1 => "Check complete, 1 warning has been found!\n".to_string(),
            n => format!("Check complete, {n} warnings have been found!\n"),
        };
        text.insert_str(0, &count);
        if found > 0 || !json["buildError"].is_null() {
            status = 1;
        }
    }
    Ok((text, status))
}

/// The environment variable naming the pipe that gives secrets and agents on demand: a frontend
/// decides which ones it mounts only as it runs.
pub const ASK: &str = "ELFO_BUILD_ASK";

/// Asks the pipe of [`ASK`] for `what id`; `None` when nobody has it.
pub fn ask(what: &str, id: &str) -> Option<Vec<u8>> {
    let pipe = std::env::var(ASK).ok()?;
    let mut file = std::fs::File::options()
        .read(true)
        .write(true)
        .open(pipe)
        .ok()?;
    file.write_all(format!("{what} {id}\n").as_bytes()).ok()?;
    let mut head = [0u8; 5];
    file.read_exact(&mut head).ok()?;
    let mut value = vec![0; u32::from_le_bytes(head[1..].try_into().ok()?) as usize];
    file.read_exact(&mut value).ok()?;
    (head[0] == 1).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_syntax_line_names_the_frontend() {
        let none: [(String, String); 0] = [];
        assert_eq!(
            frontend_of("# syntax=docker/dockerfile:1\nFROM a", &none).as_deref(),
            Some("docker/dockerfile:1")
        );
        assert_eq!(
            frontend_of("#escape=`\n# syntax = tool/front:v2 --x\nFROM a", &none).as_deref(),
            Some("tool/front:v2 --x")
        );
        assert_eq!(frontend_of("FROM a\n# syntax=tool/front", &none), None);
        let args = [("BUILDKIT_SYNTAX".to_string(), "host:5000/f".to_string())];
        assert_eq!(frontend_of("FROM a", &args).as_deref(), Some("host:5000/f"));
    }
}
