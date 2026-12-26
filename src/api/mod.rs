//! `elfo api`: the Docker Engine API, for the tools that speak it (the `docker` CLI, Compose,
//! Testcontainers, Portainer, IDEs). Actions run the same `elfo` commands the terminal does, so
//! both behave alike; the server only translates.

pub(crate) mod buildkit;
mod containers;
pub(crate) mod grpc;
pub(crate) mod h2;
mod hpack;
mod http;
pub(crate) mod net;
mod objects;
pub(crate) mod proto;

use crate::engine::{fail, split_flags, unknown};
use http::{Connection, Request};
use net::{Listener, Stream};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, OnceLock};

pub const DEFAULT_HOST: &str = "npipe:////./pipe/elfo_engine";

/// The host socket that answers the guest's Docker API, told by the parent to the child.
pub const VAR_SOCKET: &str = "ELFO_API_SOCKET";

static ENVIRONMENT: OnceLock<Vec<(OsString, OsString)>> = OnceLock::new();

/// The environment `elfo` was started with: a server inside the process of a container must
/// not hand that container's internal settings to the commands it runs.
pub fn remember_environment() {
    let _ = ENVIRONMENT.set(std::env::vars_os().collect());
}

/// Serves the API on a UNIX socket for as long as this process lives.
pub fn serve_guest(socket: &std::path::Path) -> Result<(), String> {
    if let Some(folder) = socket.parent() {
        std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    }
    let listener = Listener::open(&format!("unix://{}", socket.display()))?;
    let state = Arc::new(State::default());
    std::thread::spawn(move || listen(&state, listener));
    Ok(())
}

pub struct Failure(pub u16, pub String);

pub type Reply = Result<(), Failure>;

impl From<std::io::Error> for Failure {
    fn from(e: std::io::Error) -> Self {
        Failure(500, e.to_string())
    }
}

/// What the messages of the commands mean in HTTP.
impl From<String> for Failure {
    fn from(message: String) -> Self {
        let message = message
            .lines()
            .filter(|l| !l.starts_with("[loader] warning"))
            .map(|l| {
                let l = l.strip_prefix("[loader] ").unwrap_or(l);
                l.strip_prefix(crate::engine::DAEMON).unwrap_or(l)
            })
            .collect::<Vec<_>>()
            .join("\n");
        let low = message.to_lowercase();
        // A program that is not in the image is the container's failure, not a missing object.
        let status = if low.contains("executable file not found") {
            400
        } else if low.contains("no such")
            || low.contains("not found")
            || low.contains("no running container")
        {
            404
        } else if low.contains("already")
            || low.contains("is not running")
            || low.contains("is running")
            || low.contains("is restarting")
            || low.contains("cannot join network of")
            || low.contains("is in use")
            || low.contains("being used")
        {
            409
        } else if ["invalid", "unsupported", "may be empty", "same name as"]
            .iter()
            .any(|w| low.contains(w))
        {
            400
        } else {
            500
        };
        Failure(status, message)
    }
}

/// What the server remembers between requests.
#[derive(Default)]
pub struct State {
    pub containers: Mutex<HashMap<String, Arc<containers::Started>>>,
    pub execs: Mutex<HashMap<String, Arc<containers::Exec>>>,
}

/// An `elfo` command of its own process.
pub fn command<S: AsRef<str>>(args: &[S]) -> Command {
    let mut c = Command::new(std::env::current_exe().unwrap_or_else(|_| "elfo".into()));
    if let Some(saved) = ENVIRONMENT.get() {
        c.env_clear()
            .envs(saved.iter().map(|(k, v)| (k.as_os_str(), v.as_os_str())));
    }
    c.args(args.iter().map(AsRef::as_ref))
        .stdin(Stdio::null())
        .env_remove("ELFO_NAME")
        .env_remove("ELFO_SERVICE")
        .env_remove("ELFO_PROJECT");
    c
}

/// Runs it and returns what it printed; its message becomes the failure.
pub fn run<S: AsRef<str>>(args: &[S]) -> Result<String, Failure> {
    let out = command(args).output()?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let mut text = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if text.is_empty() {
        text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    }
    Err(Failure::from(text))
}

/// Runs it, handing each line of its output over as it comes. The message on failure is what it
/// wrote to stderr.
pub fn run_lines(
    mut cmd: Command,
    mut line: impl FnMut(&str) -> std::io::Result<()>,
) -> Result<(), Failure> {
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let (tx, rx) = std::sync::mpsc::channel::<(bool, String)>();
    let pipes: [Option<Box<dyn std::io::Read + Send>>; 2] = [
        child.stdout.take().map(|p| Box::new(p) as _),
        child.stderr.take().map(|p| Box::new(p) as _),
    ];
    for (i, pipe) in pipes.into_iter().enumerate() {
        let tx = tx.clone();
        if let Some(pipe) = pipe {
            std::thread::spawn(move || {
                for l in BufReader::new(pipe).split(b'\n').map_while(Result::ok) {
                    let l = String::from_utf8_lossy(&l)
                        .trim_end_matches('\r')
                        .to_string();
                    if tx.send((i == 1, l)).is_err() {
                        break;
                    }
                }
            });
        }
    }
    drop(tx);
    let mut errors = Vec::new();
    for (is_error, l) in rx {
        if is_error {
            errors.push(l.clone());
        }
        if line(&l).is_err() {
            // The client went away.
            let _ = child.kill();
            break;
        }
    }
    if child.wait()?.success() {
        Ok(())
    } else {
        Err(Failure::from(errors.join("\n")))
    }
}

fn route(
    state: &Arc<State>,
    req: &Request,
    c: &mut Connection,
    s: &Stream,
) -> Result<bool, Failure> {
    let parts: Vec<&str> = req.path.split('/').filter(|p| !p.is_empty()).collect();
    let method = req.method.as_str();
    let done = |r: Reply| r.map(|()| true);
    match parts.as_slice() {
        ["_ping"] => {
            let body: &[u8] = if method == "HEAD" { b"" } else { b"OK" };
            http::respond(
                s,
                200,
                "text/plain",
                "Cache-Control: no-cache, no-store\r\n",
                body,
            )?;
            Ok(true)
        }
        ["grpc"] if upgrades(req) => {
            buildkit::control(c, s)?;
            Ok(true)
        }
        ["session"] if upgrades(req) => {
            buildkit::session(req, c, s)?;
            Ok(true)
        }
        ["containers", rest @ ..] => done(containers::route(state, req, c, s, rest)),
        ["exec", id, what] => done(containers::exec_route(state, req, c, s, id, what)),
        _ => done(objects::route(req, c, s, &parts)),
    }
}

fn upgrades(req: &Request) -> bool {
    req.method == "POST" && req.header("upgrade").is_some_and(|u| u == "h2c")
}

fn serve(state: Arc<State>, stream: Stream) {
    let mut c = Connection::new(stream.clone());
    while let Some(req) = c.next() {
        let upgrade = req.header("upgrade").is_some();
        let mut failed = false;
        match route(&state, &req, &mut c, &stream) {
            Ok(_) => {}
            Err(Failure(status, message)) => {
                // What it left unread of the body would be taken for the next request.
                failed = req.header("content-length").is_some_and(|v| v != "0")
                    || req.header("transfer-encoding").is_some();
                let _ = if req.method == "HEAD" {
                    // An answer to HEAD has no body.
                    http::respond(&stream, status, "application/json", "", b"")
                } else {
                    http::respond_error(&stream, status, &message)
                };
            }
        }
        // A watcher reads what the client sends until it leaves: the next request would be its
        // own, so a connection that was watched ends with its answer.
        let watched = WATCHED.with(|w| w.replace(false)) || failed;
        // A hijacked connection is over with its command.
        if upgrade
            || watched
            || req
                .header("connection")
                .is_some_and(|v| v.eq_ignore_ascii_case("close"))
        {
            break;
        }
    }
    stream.finish();
}

fn listen(state: &Arc<State>, mut listener: Listener) {
    loop {
        match listener.accept() {
            Ok(stream) => {
                let state = state.clone();
                std::thread::spawn(move || serve(state, stream));
            }
            Err(e) => {
                eprintln!("[loader] api: {e}");
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }
}

/// `api [-H address]...`: serves until interrupted.
pub fn main(args: &[String]) -> i32 {
    let (flags, rest) = split_flags(args, &["-H", "--host"]);
    if let Err(e) = unknown(&flags, &["-H", "--host"]) {
        return fail(e);
    }
    if !rest.is_empty() {
        return fail("usage: elfo api [-H npipe:////./pipe/elfo_engine] [-H tcp://127.0.0.1:2375]");
    }
    let mut hosts: Vec<String> = flags.into_iter().filter_map(|(_, v)| v).collect();
    if hosts.is_empty() {
        hosts.push(DEFAULT_HOST.to_string());
    }
    // The commands it runs must not hand the listening handles down.
    let mut listeners = Vec::new();
    for h in &hosts {
        match Listener::open(h) {
            Ok(l) => listeners.push(l),
            Err(e) => return fail(e),
        }
        if h.starts_with("tcp://") {
            eprintln!(
                "[loader] warning: {h} has no authentication: whoever reaches it controls your containers and files"
            );
        }
        println!("API listening on {h}");
    }
    let _ = std::io::stdout().flush();
    crate::containers::not_inheritable();
    let state = Arc::new(State::default());
    let last = listeners.pop();
    for l in listeners {
        let state = state.clone();
        std::thread::spawn(move || listen(&state, l));
    }
    if let Some(l) = last {
        listen(&state, l);
    }
    0
}

thread_local! {
    /// Set by `watch` on the thread that serves the connection.
    static WATCHED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Raised when the client of an endless answer goes away (it sends nothing meanwhile).
pub fn watch(s: &Stream) -> Arc<AtomicBool> {
    WATCHED.with(|w| w.set(true));
    let gone = Arc::new(AtomicBool::new(false));
    let (stream, flag) = (s.clone(), gone.clone());
    std::thread::spawn(move || {
        let mut buf = [0u8; 256];
        while stream.recv(&mut buf).is_ok_and(|n| n > 0) {}
        flag.store(true, SeqCst);
    });
    gone
}

/// Lists of strings of JSON bodies.
pub fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// The JSON body of a request (`{}` when there is none).
pub fn json_body(c: &mut Connection, req: &Request) -> Result<Value, Failure> {
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut c.body(req), &mut bytes)?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(json!({}));
    }
    serde_json::from_slice(&bytes).map_err(|e| Failure(400, format!("invalid JSON: {e}")))
}
