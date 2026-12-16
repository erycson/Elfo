//! BuildKit, as the Docker daemon carries it: the control service on `/grpc` and the session on
//! `/session`, through which the daemon asks the client for files, secrets and keys.

mod job;
mod records;
mod session;
mod solve;

pub(crate) use solve::pong;

use super::grpc::{self, Call};
use super::h2::H2;
use super::http::{Connection, Request};
use super::net::{Reader, Stream};
use super::proto::{self, Writer};
use session::Session;
use std::collections::HashMap;
use std::io::{self, BufReader};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, SystemTime};

/// What `ListWorkers` and `Info` say this builder is.
pub const VERSION: &str = "v0.25.0";

/// How long a call waits for the other calls of the same build to arrive.
const ARRIVAL: Duration = Duration::from_secs(30);

fn platform() -> Writer {
    let mut p = Writer::new();
    p.string(1, "amd64").string(2, "linux");
    p
}

fn version() -> Writer {
    let mut v = Writer::new();
    v.string(1, "github.com/moby/buildkit").string(2, VERSION);
    v
}

fn labels() -> [(&'static str, &'static [u8]); 2] {
    [
        ("org.mobyproject.buildkit.worker.snapshotter", b"overlayfs"),
        ("org.mobyproject.buildkit.worker.moby.host-gateway-ip", b""),
    ]
}

fn worker() -> Writer {
    let mut w = Writer::new();
    w.string(1, "elfo");
    for (k, v) in labels() {
        w.entry(2, k, v);
    }
    w.message(3, &platform()).message(5, &version());
    w
}

// Sessions, by the id the client gave them.

type Sessions = (Mutex<HashMap<String, Arc<Session>>>, Condvar);

static SESSIONS: LazyLock<Sessions> = LazyLock::new(Default::default);

/// The session with this id; it may still be on its way. The CLI opens more than one session
/// with the same id, one after the other.
fn session_of(id: &str) -> Option<Arc<Session>> {
    let (all, arrived) = &*SESSIONS;
    let guard = all.lock().expect("sessions");
    let (guard, _) = arrived
        .wait_timeout_while(guard, ARRIVAL, |m| m.get(id).is_none_or(|s| s.closed()))
        .expect("sessions");
    guard.get(id).cloned()
}

// Builds, by their reference.

#[derive(Default)]
struct State {
    /// The entitlements the client allowed (`--allow`).
    allow: Vec<String>,
    /// The provenance was added by the client on its own: no files of it in `local` outputs.
    inline_only: bool,
    /// The cache options of `Control/Solve`, known before the client's frontend builds.
    cache: Option<solve::Cache>,
    session: Option<Arc<Session>>,
    /// `StatusResponse` messages, all of them since the start.
    status: Vec<Vec<u8>>,
    /// No more status will come.
    done: bool,
    /// The client gave the build up.
    cancelled: bool,
    /// The images built, by the id of the reference the frontend got.
    results: HashMap<String, solve::Built>,
    /// What the client's frontend returned: a result or an error.
    returned: Option<Result<Vec<u8>, String>>,
    /// The lines of the Dockerfile a step failed at (`errdefs.Source`).
    source: Option<Vec<u8>>,
}

#[derive(Default)]
pub struct Build {
    state: Mutex<State>,
    changed: Condvar,
}

const KEPT_BUILDS: usize = 64;

static BUILDS: LazyLock<Mutex<HashMap<String, Arc<Build>>>> = LazyLock::new(Default::default);

fn build_of(id: &str) -> Arc<Build> {
    let mut all = BUILDS.lock().expect("builds");
    // A finished build stays for the calls about it that come late, up to a bound.
    if all.len() >= KEPT_BUILDS {
        all.retain(|_, b| Arc::strong_count(b) > 1 || !b.state.lock().expect("build").done);
    }
    all.entry(id.to_string()).or_default().clone()
}

impl Build {
    fn update<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        let r = f(&mut self.state.lock().expect("build"));
        self.changed.notify_all();
        r
    }

    /// Waits until `f` has an answer; `None` when the client gave up or `limit` passed.
    fn wait<T>(&self, limit: Option<Duration>, f: impl Fn(&State) -> Option<T>) -> Option<T> {
        let started = std::time::Instant::now();
        let mut s = self.state.lock().expect("build");
        loop {
            if let Some(v) = f(&s) {
                return Some(v);
            }
            if s.cancelled || limit.is_some_and(|l| started.elapsed() > l) {
                return None;
            }
            s = self
                .changed
                .wait_timeout(s, Duration::from_millis(100))
                .expect("build")
                .0;
        }
    }

    fn session(&self) -> Result<Arc<Session>, String> {
        self.wait(Some(ARRIVAL), |s| s.session.clone())
            .ok_or_else(|| "the build has no session".to_string())
    }

    fn status(&self) -> Vec<Vec<u8>> {
        self.state.lock().expect("build").status.clone()
    }

    fn cancelled(&self) -> bool {
        self.state.lock().expect("build").cancelled
    }

    fn report(&self, message: Writer) {
        self.update(|s| s.status.push(message.0));
    }
}

// Progress, as `StatusResponse` carries it.

/// A step of a build, being reported.
#[derive(Clone)]
pub struct Vertex {
    build: Arc<Build>,
    digest: String,
    name: String,
    started: SystemTime,
    cached: bool,
}

impl Vertex {
    pub fn new(build: &Arc<Build>, name: &str) -> Vertex {
        let v = Vertex {
            build: build.clone(),
            digest: format!(
                "sha256:{}",
                crate::sha256::hex(format!("{:p}\0{name}", Arc::as_ptr(build)).as_bytes())
            ),
            name: name.to_string(),
            started: SystemTime::now(),
            cached: false,
        };
        v.send(None);
        v
    }

    fn send(&self, end: Option<Option<&str>>) {
        let mut v = Writer::new();
        v.string(1, &self.digest)
            .string(3, &self.name)
            .uint(4, u64::from(self.cached))
            .time(5, self.started);
        if let Some(error) = end {
            v.time(6, SystemTime::now());
            if let Some(e) = error {
                v.string(7, e);
            }
        }
        let mut r = Writer::new();
        r.message(1, &v);
        self.build.report(r);
    }

    /// A `VertexWarning` on this step.
    pub fn warning(&self, w: &crate::dockerfile::lint::Warning, file: &str, text: &str) {
        let mut source = Writer::new();
        source
            .string(1, file)
            .bytes(2, text.as_bytes())
            .string(4, "Dockerfile");
        let line = |n: usize| {
            let mut p = Writer::new();
            p.uint(1, n as u64);
            p
        };
        let mut range = Writer::new();
        range.message(1, &line(w.start)).message(2, &line(w.end));
        let mut v = Writer::new();
        v.string(1, &self.digest)
            .uint(2, 1)
            .string(3, &format!("{}: {}", w.rule, w.detail))
            .string(4, w.description())
            .string(5, &w.url())
            .message(6, &source)
            .message(7, &range);
        let mut r = Writer::new();
        r.message(4, &v);
        self.build.report(r);
    }

    pub fn cached(&mut self) {
        self.cached = true;
    }

    pub fn done(self) {
        self.send(Some(None));
    }

    pub fn failed(self, error: &str) {
        self.send(Some(Some(error)));
    }

    /// Output of the step (1 stdout, 2 stderr).
    pub fn log(&self, stream: u64, data: &[u8]) {
        let mut l = Writer::new();
        l.string(1, &self.digest)
            .time(2, SystemTime::now())
            .uint(3, stream)
            .bytes(4, data);
        let mut r = Writer::new();
        r.message(3, &l);
        self.build.report(r);
    }

    /// A finished part of the step ("naming to ..."), with how many bytes it moved.
    pub fn status(&self, id: &str, bytes: u64) {
        let mut s = Writer::new();
        s.string(1, id)
            .string(2, &self.digest)
            .uint(4, bytes)
            .time(6, SystemTime::now())
            .time(7, self.started)
            .time(8, SystemTime::now());
        let mut r = Writer::new();
        r.message(2, &s);
        self.build.report(r);
    }
}

fn take(c: &mut Connection, s: &Stream) -> io::Result<BufReader<Reader>> {
    s.send(b"HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: h2c\r\n\r\n")?;
    Ok(std::mem::replace(
        &mut c.input,
        BufReader::new(Reader(s.clone())),
    ))
}

/// `POST /grpc`: the control service, until the client goes away.
pub fn control(c: &mut Connection, s: &Stream) -> io::Result<()> {
    let input = take(c, s)?;
    H2::serve(s.clone(), input, |exchange, headers| {
        let call = Call::answer(exchange, headers);
        let _ = answer(call);
    })
}

fn reply(mut call: Call, message: &Writer) -> io::Result<()> {
    call.send(&message.0)?;
    call.end(0, "")
}

fn answer(mut call: Call) -> io::Result<()> {
    let path = call.path().to_string();
    let request = call.recv()?.unwrap_or_default();
    let id = grpc::value(&call.headers, "buildkit-controlapi-buildid")
        .unwrap_or("")
        .to_string();
    if std::env::var_os("ELFO_API_TRACE").is_some() {
        eprintln!(
            "[buildkit] {path} {id} {}",
            String::from_utf8_lossy(&request).escape_debug()
        );
    }
    match path.as_str() {
        "/moby.buildkit.v1.Control/ListWorkers" => {
            let mut r = Writer::new();
            r.message(1, &worker());
            reply(call, &r)
        }
        "/moby.buildkit.v1.Control/Info" => {
            let mut r = Writer::new();
            r.message(1, &version());
            reply(call, &r)
        }
        "/moby.buildkit.v1.Control/Status" => status(call, &proto::string(&request, 1)),
        "/moby.buildkit.v1.Control/Solve" => solve::control(call, &request),
        "/moby.buildkit.v1.frontend.LLBBridge/Ping" => reply(call, &solve::pong()),
        "/moby.buildkit.v1.frontend.LLBBridge/Solve" => solve::frontend(call, &id, &request),
        "/moby.buildkit.v1.frontend.LLBBridge/Return" => {
            solve::returned(&build_of(&id), &request);
            reply(call, &Writer::new())
        }
        "/moby.buildkit.v1.Control/DiskUsage" => records::disk_usage(call, &request),
        "/moby.buildkit.v1.Control/Prune" => records::prune(call, &request),
        "/moby.buildkit.v1.Control/ListenBuildHistory" => records::listen(call, &request),
        "/moby.buildkit.v1.Control/UpdateBuildHistory" => records::update(call, &request),
        "/opentelemetry.proto.collector.trace.v1.TraceService/Export" => {
            reply(call, &Writer::new())
        }
        _ => call.end(grpc::UNIMPLEMENTED, &format!("unknown method {path}")),
    }
}

/// `Control/Status`: the progress of a build, from its start to its end.
fn status(mut call: Call, id: &str) -> io::Result<()> {
    // A build of the history: what it said then.
    let live = BUILDS.lock().expect("builds").contains_key(id);
    if !live && let Some(messages) = records::progress(id) {
        for m in messages {
            call.send(&m)?;
        }
        return call.end(0, "");
    }
    let build = build_of(id);
    let mut sent = 0;
    loop {
        let next = build.wait(None, |s| {
            if s.status.len() > sent {
                Some(Some(s.status[sent..].to_vec()))
            } else {
                s.done.then_some(None)
            }
        });
        let Some(Some(messages)) = next else {
            break;
        };
        for m in messages {
            call.send(&m)?;
            sent += 1;
        }
    }
    call.end(0, "")
}

/// `POST /session`: the daemon becomes the HTTP/2 client of what the CLI serves.
pub fn session(req: &Request, c: &mut Connection, s: &Stream) -> io::Result<()> {
    let id = req
        .header("x-docker-expose-session-uuid")
        .unwrap_or("")
        .to_string();
    let methods = req
        .headers_all("x-docker-expose-session-grpc-method")
        .map(str::to_string)
        .collect();
    let input = take(c, s)?;
    let h2 = H2::client(s.clone(), input)?;
    let (all, arrived) = &*SESSIONS;
    let session = Arc::new(Session::new(h2.clone(), methods));
    all.lock()
        .expect("sessions")
        .insert(id.clone(), session.clone());
    arrived.notify_all();
    h2.wait_closed();
    let mut open = all.lock().expect("sessions");
    if open.get(&id).is_some_and(|s| Arc::ptr_eq(s, &session)) {
        open.remove(&id);
    }
    Ok(())
}
