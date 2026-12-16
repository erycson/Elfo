//! Docker's logging drivers that send the log elsewhere: syslog, gelf, fluentd, splunk and
//! awslogs. The process that copies the container's output hands each line to a thread that
//! delivers it; `docker logs` reads the local copy it keeps (dual logging).

use crate::tls::{Options, Tls};
use serde_json::{Map, Value, json};
use std::io::{Read, Write};
use std::net::{TcpStream, UdpSocket};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The drivers this module delivers.
pub const REMOTE: [&str; 5] = ["syslog", "gelf", "fluentd", "splunk", "awslogs"];

/// A line longer than this is sent in pieces.
const LINE_LIMIT: usize = 16 * 1024;

const TIMEOUT: Duration = Duration::from_secs(10);

/// Options every driver takes.
const COMMON: [&str; 6] = [
    "mode",
    "max-buffer-size",
    "cache-disabled",
    "cache-max-size",
    "cache-max-file",
    "cache-compress",
];

/// The options of one driver besides the common ones.
fn options_of(driver: &str) -> &'static str {
    match driver {
        "syslog" => {
            "env env-regex labels labels-regex tag syslog-address syslog-facility syslog-format \
             syslog-tls-ca-cert syslog-tls-cert syslog-tls-key syslog-tls-skip-verify"
        }
        "gelf" => {
            "env env-regex labels labels-regex tag gelf-address gelf-compression-level \
             gelf-compression-type gelf-tcp-max-reconnect gelf-tcp-reconnect-delay"
        }
        "fluentd" => {
            "env env-regex labels labels-regex tag fluentd-address fluentd-async \
             fluentd-async-reconnect-interval fluentd-buffer-limit fluentd-max-retries \
             fluentd-request-ack fluentd-retry-wait fluentd-sub-second-precision \
             fluentd-write-timeout"
        }
        "splunk" => {
            "env env-regex labels labels-regex tag splunk-caname splunk-capath splunk-format \
             splunk-gzip splunk-gzip-level splunk-index splunk-insecureskipverify splunk-source \
             splunk-sourcetype splunk-token splunk-url splunk-verify-connection"
        }
        "awslogs" => {
            "tag awslogs-region awslogs-endpoint awslogs-group awslogs-stream \
             awslogs-create-group awslogs-create-stream awslogs-datetime-format \
             awslogs-multiline-pattern awslogs-force-flush-interval-seconds \
             awslogs-max-buffered-events awslogs-format awslogs-credentials-endpoint"
        }
        _ => "",
    }
}

fn get<'a>(options: &'a [(String, String)], key: &str) -> Option<&'a str> {
    options
        .iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

/// What the daemon refuses when the container is created.
pub fn validate(driver: &str, options: &[(String, String)]) -> Result<(), String> {
    for (k, _) in options {
        if !COMMON.contains(&k.as_str()) && !options_of(driver).split_whitespace().any(|o| o == k) {
            return Err(format!("unknown log opt '{k}' for {driver} log driver"));
        }
    }
    let need = |key: &str, message: &str| match get(options, key) {
        Some(v) if !v.is_empty() => Ok(()),
        _ => Err(message.to_string()),
    };
    match driver {
        "syslog" => {
            facility(get(options, "syslog-facility").unwrap_or(""))?;
            if let Some(a) = get(options, "syslog-address").filter(|a| !a.is_empty()) {
                let scheme = a.split_once("://").map_or("", |(s, _)| s);
                if !["udp", "tcp", "tcp+tls", "unix", "unixgram"].contains(&scheme) {
                    return Err(format!("unsupported scheme: '{scheme}'"));
                }
            }
            let format = get(options, "syslog-format").unwrap_or("");
            if !["", "rfc3164", "rfc5424", "rfc5424micro"].contains(&format) {
                return Err("Invalid syslog format".to_string());
            }
        }
        "gelf" => {
            need("gelf-address", "gelf-address is a required parameter")?;
            let kind = get(options, "gelf-compression-type").unwrap_or("");
            if !["", "gzip", "zlib", "none"].contains(&kind) {
                return Err(format!("gelf: invalid compression type '{kind}'"));
            }
            let a = get(options, "gelf-address").unwrap_or("");
            if !a.starts_with("udp://") && !a.starts_with("tcp://") {
                return Err("gelf: endpoint needs to be TCP or UDP".to_string());
            }
        }
        "splunk" => {
            need("splunk-url", "splunk: splunk-url is expected")?;
            need("splunk-token", "splunk: splunk-token is expected")?;
        }
        "awslogs" => {
            need(
                "awslogs-group",
                "must specify a value for log opt 'awslogs-group'",
            )?;
            if get(options, "awslogs-datetime-format").is_some()
                && get(options, "awslogs-multiline-pattern").is_some()
            {
                return Err(
                    "you cannot configure log opt 'awslogs-datetime-format' and log opt \
                     'awslogs-multiline-pattern' at the same time"
                        .to_string(),
                );
            }
        }
        _ => {}
    }
    Ok(())
}

fn facility(name: &str) -> Result<u8, String> {
    const NAMES: [&str; 24] = [
        "kern", "user", "mail", "daemon", "auth", "syslog", "lpr", "news", "uucp", "cron",
        "authpriv", "ftp", "", "", "", "", "local0", "local1", "local2", "local3", "local4",
        "local5", "local6", "local7",
    ];
    if name.is_empty() {
        return Ok(3);
    }
    NAMES
        .iter()
        .position(|n| *n == name)
        .map(|i| i as u8)
        .or_else(|| name.parse().ok().filter(|n| *n <= 23))
        .ok_or_else(|| "invalid syslog facility".to_string())
}

/// What the drivers say about the container.
struct Info {
    id: String,
    name: String,
    image: String,
    image_id: String,
    command: String,
    created: u64,
    hostname: String,
    tag: String,
    /// `labels`, `env` and their `-regex` options.
    attributes: Vec<(String, String)>,
}

/// `tag`, a Go template over the container.
fn expand(template: &str, c: &Value) -> String {
    let text = |k: &str| c[k].as_str().unwrap_or("").to_string();
    let short = |s: String| {
        s.trim_start_matches("sha256:")
            .chars()
            .take(12)
            .collect::<String>()
    };
    let mut out = template.to_string();
    for (field, value) in [
        ("ID", short(text("id"))),
        ("FullID", text("id")),
        ("Name", text("name")),
        ("ImageID", short(text("image_id"))),
        ("ImageFullID", text("image_id")),
        ("ImageName", text("image")),
        ("DaemonName", "docker".to_string()),
    ] {
        out = out
            .replace(&format!("{{{{.{field}}}}}"), &value)
            .replace(&format!("{{{{ .{field} }}}}"), &value);
    }
    out
}

/// The labels and environment variables that `labels`, `env` and their regexes choose.
fn attributes(options: &[(String, String)], c: &Value) -> Vec<(String, String)> {
    let labels: Vec<(String, String)> = c["labels"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string()))
        .collect();
    let env: Vec<(String, String)> = c["env"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|e| e.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let mut out = Vec::new();
    for (names, pattern, all) in [
        ("labels", "labels-regex", &labels),
        ("env", "env-regex", &env),
    ] {
        let wanted: Vec<&str> = get(options, names)
            .map(|v| v.split(',').collect())
            .unwrap_or_default();
        let pattern = get(options, pattern)
            .filter(|p| !p.is_empty())
            .and_then(Pattern::new);
        for (k, v) in all {
            if wanted.contains(&k.as_str()) || pattern.as_ref().is_some_and(|p| p.is_match(k)) {
                out.push((k.clone(), v.clone()));
            }
        }
    }
    out
}

/// The regular expressions of `labels-regex` and `env-regex`: literals, `.`, classes, groups,
/// alternation, anchors and repetition.
struct Pattern(Vec<Vec<Piece>>);

struct Piece {
    atom: Atom,
    min: usize,
    max: usize,
}

enum Atom {
    Any,
    Start,
    End,
    Class(bool, Vec<(char, char)>),
    Group(Pattern),
}

/// The ranges of `\d`, `\w` and `\s`, or the character itself.
fn escaped(c: char) -> Vec<(char, char)> {
    match c {
        'd' => vec![('0', '9')],
        'w' => vec![('0', '9'), ('a', 'z'), ('A', 'Z'), ('_', '_')],
        's' => vec![(' ', ' '), ('\t', '\r')],
        c => vec![(c, c)],
    }
}

impl Pattern {
    fn new(text: &str) -> Option<Pattern> {
        let mut chars = text.chars().peekable();
        let p = Pattern::parse(&mut chars)?;
        chars.next().is_none().then_some(p)
    }

    fn parse(chars: &mut std::iter::Peekable<std::str::Chars>) -> Option<Pattern> {
        let mut all = vec![Vec::new()];
        while let Some(&c) = chars.peek() {
            if c == ')' {
                break;
            }
            chars.next();
            let atom = match c {
                '|' => {
                    all.push(Vec::new());
                    continue;
                }
                '.' => Atom::Any,
                '^' => Atom::Start,
                '$' => Atom::End,
                '(' => {
                    if chars.peek() == Some(&'?') {
                        chars.next();
                        chars.next_if_eq(&':')?;
                    }
                    let inner = Pattern::parse(chars)?;
                    chars.next_if_eq(&')')?;
                    Atom::Group(inner)
                }
                '[' => {
                    let negated = chars.next_if_eq(&'^').is_some();
                    let mut ranges = Vec::new();
                    let mut first = true;
                    loop {
                        let c = chars.next()?;
                        if c == ']' && !first {
                            break;
                        }
                        first = false;
                        if c == '\\' {
                            ranges.extend(escaped(chars.next()?));
                        } else if chars.next_if_eq(&'-').is_some() {
                            match chars.next()? {
                                ']' => {
                                    ranges.extend([(c, c), ('-', '-')]);
                                    break;
                                }
                                to => ranges.push((c, to)),
                            }
                        } else {
                            ranges.push((c, c));
                        }
                    }
                    Atom::Class(negated, ranges)
                }
                '\\' => Atom::Class(false, escaped(chars.next()?)),
                '*' | '+' | '?' => return None,
                c => Atom::Class(false, vec![(c, c)]),
            };
            if chars.next_if_eq(&'{').is_some() {
                let body: String = std::iter::from_fn(|| chars.next_if(|&c| c != '}')).collect();
                chars.next_if_eq(&'}')?;
                let (min, max) = match body.split_once(',') {
                    None => (body.parse().ok()?, body.parse().ok()?),
                    Some((a, "")) => (a.parse().ok()?, usize::MAX),
                    Some((a, b)) => (a.parse().ok()?, b.parse().ok()?),
                };
                all.last_mut()?.push(Piece { atom, min, max });
                continue;
            }
            let (min, max) = match chars.peek() {
                Some('*') => (0, usize::MAX),
                Some('+') => (1, usize::MAX),
                Some('?') => (0, 1),
                _ => (1, 1),
            };
            if (min, max) != (1, 1) {
                chars.next();
            }
            all.last_mut()?.push(Piece { atom, min, max });
        }
        Some(Pattern(all))
    }

    /// Whether some part of `text` matches.
    fn is_match(&self, text: &str) -> bool {
        let t: Vec<char> = text.chars().collect();
        (0..=t.len()).any(|at| self.at(&t, at, &|_| true))
    }

    fn at(&self, t: &[char], at: usize, then: &dyn Fn(usize) -> bool) -> bool {
        self.0.iter().any(|seq| sequence(seq, t, at, 0, then))
    }
}

/// Matches the pieces of `seq` from position `at`, the first of them already `done` times.
fn sequence(
    seq: &[Piece],
    t: &[char],
    at: usize,
    done: usize,
    then: &dyn Fn(usize) -> bool,
) -> bool {
    let Some(piece) = seq.first() else {
        return then(at);
    };
    // One more repetition first: they are greedy.
    let again = |next: usize| next > at && sequence(seq, t, next, done + 1, then);
    let more = done < piece.max
        && match &piece.atom {
            Atom::Any => at < t.len() && again(at + 1),
            Atom::Class(negated, ranges) => {
                t.get(at)
                    .is_some_and(|c| ranges.iter().any(|(a, b)| (a..=b).contains(&c)) != *negated)
                    && again(at + 1)
            }
            Atom::Group(p) => p.at(t, at, &again),
            Atom::Start => at == 0 && sequence(&seq[1..], t, at, 0, then),
            Atom::End => at == t.len() && sequence(&seq[1..], t, at, 0, then),
        };
    more || done >= piece.min
        && !matches!(piece.atom, Atom::Start | Atom::End)
        && sequence(&seq[1..], t, at, 0, then)
}

/// One line of output.
struct Record {
    stderr: bool,
    line: Vec<u8>,
    time: Duration,
}

/// Splits the output of one stream into the lines that are delivered.
pub struct Stream {
    stderr: bool,
    partial: Vec<u8>,
    sender: SyncSender<Record>,
    /// `mode=non-blocking`: a full queue drops the line instead of holding the container.
    drop_when_full: bool,
}

impl Stream {
    pub fn write(&mut self, data: &[u8]) {
        for piece in data.split_inclusive(|&b| b == b'\n') {
            let ended = piece.ends_with(b"\n");
            self.partial
                .extend_from_slice(&piece[..piece.len() - usize::from(ended)]);
            if ended || self.partial.len() >= LINE_LIMIT {
                self.flush();
            }
        }
    }

    fn flush(&mut self) {
        let record = Record {
            stderr: self.stderr,
            line: std::mem::take(&mut self.partial),
            time: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default(),
        };
        if self.drop_when_full {
            let _ = self.sender.try_send(record);
        } else {
            let _ = self.sender.send(record);
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if !self.partial.is_empty() {
            self.flush();
        }
    }
}

/// A running driver: the streams of stdout and stderr, and the thread that delivers them.
pub struct Driver {
    pub streams: [Stream; 2],
    pub thread: std::thread::JoinHandle<()>,
}

/// Starts the driver that `config` (see `containers::prepare_log`) describes; the error is what
/// keeps the container from starting.
pub fn start(config: &Value) -> Result<Driver, String> {
    let driver = config["driver"].as_str().unwrap_or("").to_string();
    let options: Vec<(String, String)> = config["options"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string()))
        .collect();
    let text = |k: &str| config[k].as_str().unwrap_or("").to_string();
    let info = Info {
        id: text("id"),
        name: text("name"),
        image: text("image"),
        image_id: text("image_id"),
        command: text("command"),
        created: config["created"].as_u64().unwrap_or(0),
        hostname: std::env::var("COMPUTERNAME")
            .unwrap_or_else(|_| "localhost".into())
            .to_lowercase(),
        tag: expand(
            get(&options, "tag").unwrap_or(if driver == "awslogs" {
                "{{.FullID}}"
            } else {
                "{{.ID}}"
            }),
            config,
        ),
        attributes: attributes(&options, config),
    };
    let mut sink = Sink::open(&driver, &options, info)?;
    let size = get(&options, "max-buffer-size")
        .and_then(|v| crate::compose::size(v).ok())
        .unwrap_or(1 << 20);
    let (sender, receiver): (SyncSender<Record>, Receiver<Record>) =
        sync_channel((size / 256).clamp(16, 1 << 16) as usize);
    let drop_when_full = get(&options, "mode") == Some("non-blocking");
    let thread = std::thread::spawn(move || {
        loop {
            match receiver.recv_timeout(Duration::from_millis(500)) {
                Ok(first) => {
                    // What is already waiting goes together.
                    let mut batch = vec![first];
                    batch.extend(receiver.try_iter().take(499));
                    sink.deliver(&batch);
                }
                Err(RecvTimeoutError::Timeout) => sink.tick(false),
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        sink.tick(true);
    });
    let stream = |stderr| Stream {
        stderr,
        partial: Vec::new(),
        sender: sender.clone(),
        drop_when_full,
    };
    Ok(Driver {
        streams: [stream(false), stream(true)],
        thread,
    })
}

/// A connection that is made again after a failure.
enum Conn {
    Udp(UdpSocket),
    /// A container's unix datagram socket, at this file of the machine.
    Unix(std::path::PathBuf, UdpSocket),
    Tcp(Box<Tcp>),
}

trait Duplex: Read + Write + Send {}
impl<T: Read + Write + Send> Duplex for T {}

struct Tcp {
    address: String,
    tls: Option<Tls>,
    stream: Option<Box<dyn Duplex>>,
    /// Attempts after the first one, and the wait between them.
    retries: u32,
    delay: Duration,
    write_timeout: Duration,
}

impl Tcp {
    fn new(address: &str, tls: Option<Tls>) -> Tcp {
        Tcp {
            address: address.to_string(),
            tls,
            stream: None,
            retries: 3,
            delay: Duration::from_secs(1),
            write_timeout: TIMEOUT,
        }
    }

    fn connect(&mut self) -> Result<(), String> {
        if let Some(path) = self.address.strip_prefix("unix://") {
            let path = host_path(path);
            let s = crate::files::socket::connect_host_unix(&path)
                .map_err(|e| unix_error(&path, &e))?;
            let _ = s.set_write_timeout(Some(self.write_timeout));
            let _ = s.set_read_timeout(Some(self.write_timeout));
            self.stream = Some(Box::new(s));
            return Ok(());
        }
        let address = &self.address;
        let tcp = dial(address).map_err(|e| {
            let why = match e.kind() {
                std::io::ErrorKind::ConnectionRefused => "connect: connection refused".to_string(),
                std::io::ErrorKind::TimedOut => "i/o timeout".to_string(),
                _ => e.to_string(),
            };
            format!("dial tcp {address}: {why}")
        })?;
        let _ = tcp.set_write_timeout(Some(self.write_timeout));
        let _ = tcp.set_read_timeout(Some(self.write_timeout));
        self.stream = Some(match &self.tls {
            Some(tls) => {
                let host = address
                    .rsplit_once(':')
                    .map_or(address.as_str(), |(h, _)| h);
                Box::new(tls.connect(tcp, host)?)
            }
            None => Box::new(tcp),
        });
        Ok(())
    }

    /// Writes `data`; with `ack`, the server must answer with that text.
    fn send(&mut self, data: &[u8], ack: Option<&str>) {
        for attempt in 0..=self.retries {
            if attempt > 0 {
                std::thread::sleep(self.delay);
            }
            if self.stream.is_none() && self.connect().is_err() {
                continue;
            }
            let Some(s) = self.stream.as_mut() else {
                continue;
            };
            let sent = s.write_all(data).and_then(|()| s.flush()).is_ok();
            let answered = sent
                && ack.is_none_or(|id| {
                    let mut answer = [0u8; 256];
                    s.read(&mut answer)
                        .is_ok_and(|n| answer[..n].windows(id.len()).any(|w| w == id.as_bytes()))
                });
            if answered {
                return;
            }
            self.stream = None;
        }
    }
}

impl Conn {
    fn udp(address: &str) -> Result<Conn, String> {
        let fail = |e: std::io::Error| format!("dial udp {address}: {e}");
        let to = std::net::ToSocketAddrs::to_socket_addrs(address)
            .map_err(fail)?
            .next()
            .ok_or_else(|| format!("dial udp {address}: no such host"))?;
        let s = UdpSocket::bind(if to.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }).map_err(fail)?;
        s.connect(to).map_err(fail)?;
        Ok(Conn::Udp(s))
    }

    fn unix_datagram(path: &str) -> Result<Conn, String> {
        let path = host_path(path);
        crate::files::socket::host_unix_datagram(&path).map_err(|e| unix_error(&path, &e))?;
        let s = UdpSocket::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        Ok(Conn::Unix(path, s))
    }

    fn send(&mut self, data: &[u8]) {
        match self {
            Conn::Udp(s) => {
                let _ = s.send(data);
            }
            // Whoever is bound there now.
            Conn::Unix(path, s) => {
                if let Ok(port) = crate::files::socket::host_unix_datagram(path) {
                    let _ = s.send_to(data, ("127.0.0.1", port));
                }
            }
            Conn::Tcp(t) => t.send(data, None),
        }
    }
}

fn dial(address: &str) -> std::io::Result<TcpStream> {
    dial_within(address, TIMEOUT)
}

fn dial_within(address: &str, timeout: Duration) -> std::io::Result<TcpStream> {
    let mut last = std::io::Error::other("no such host");
    for to in std::net::ToSocketAddrs::to_socket_addrs(address)? {
        match TcpStream::connect_timeout(&to, timeout) {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// The machine's path in a `unix://` address: `unix:///C:/dir/a.sock` or a path alone.
fn host_path(path: &str) -> std::path::PathBuf {
    match path.as_bytes() {
        [b'/', drive, b':', ..] if drive.is_ascii_alphabetic() => path[1..].into(),
        _ => path.into(),
    }
}

fn unix_error(path: &std::path::Path, e: &std::io::Error) -> String {
    let path = path.display();
    match e.kind() {
        std::io::ErrorKind::NotFound => format!("stat {path}: no such file or directory"),
        std::io::ErrorKind::ConnectionRefused => {
            format!("dial unix {path}: connect: connection refused")
        }
        _ => format!("dial unix {path}: {e}"),
    }
}

/// `host[:port]` with the default port.
fn with_port(address: &str, port: u16) -> String {
    let bare = address.ends_with(']') || !address.contains(':');
    if bare {
        format!("{address}:{port}")
    } else {
        address.to_string()
    }
}

enum Kind {
    Syslog {
        conn: Conn,
        facility: u8,
        format: String,
        /// Over TLS in RFC 5424, each message goes after its length (RFC 5425).
        counted: bool,
    },
    Gelf {
        conn: Conn,
        compression: String,
        level: u32,
    },
    Fluentd {
        conn: Conn,
        nanos: bool,
        ack: bool,
    },
    Splunk {
        url: String,
        headers: Vec<String>,
        format: String,
        fields: Map<String, Value>,
        gzip: Option<u32>,
        insecure: bool,
        /// With `splunk-capath`/`splunk-caname`, which WinHTTP does not take.
        tls: Option<Tls>,
    },
    Aws(Aws),
}

struct Sink {
    kind: Kind,
    info: Info,
}

impl Sink {
    fn open(driver: &str, options: &[(String, String)], info: Info) -> Result<Sink, String> {
        let option = |k: &str| get(options, k).filter(|v| !v.is_empty());
        let truthy = |k: &str| matches!(option(k), Some("true" | "1" | "t" | "TRUE" | "True"));
        let kind = match driver {
            "syslog" => {
                let address = option("syslog-address").unwrap_or("");
                let (scheme, rest) = address.split_once("://").unwrap_or(("", ""));
                let format = option("syslog-format").unwrap_or("").to_string();
                let port = |rest: &str| with_port(rest, 514);
                let conn = match scheme {
                    "udp" => Conn::udp(&port(rest))?,
                    "tcp" | "tcp+tls" => {
                        let tls = if scheme == "tcp" {
                            None
                        } else {
                            Some(Tls::new(&Options {
                                ca: option("syslog-tls-ca-cert"),
                                cert: option("syslog-tls-cert"),
                                key: option("syslog-tls-key"),
                                skip_verify: option("syslog-tls-skip-verify").is_some(),
                                name: None,
                            })?)
                        };
                        let mut t = Tcp::new(&port(rest), tls);
                        t.connect()?;
                        Conn::Tcp(Box::new(t))
                    }
                    "unixgram" => Conn::unix_datagram(rest)?,
                    "unix" => {
                        let mut t = Tcp::new(address, None);
                        t.connect()?;
                        Conn::Tcp(Box::new(t))
                    }
                    // No local syslog daemon answers on this machine.
                    _ => return Err("Unix syslog delivery error".to_string()),
                };
                Kind::Syslog {
                    conn,
                    facility: facility(option("syslog-facility").unwrap_or(""))?,
                    counted: scheme == "tcp+tls" && format.starts_with("rfc5424"),
                    format,
                }
            }
            "gelf" => {
                let address = option("gelf-address").unwrap_or("");
                let conn = match address.split_once("://") {
                    Some(("udp", rest)) => Conn::udp(&with_port(rest, 12201))?,
                    Some(("tcp", rest)) => {
                        let mut t = Tcp::new(&with_port(rest, 12201), None);
                        let number = |k: &str| option(k).and_then(|v| v.parse::<u32>().ok());
                        t.retries = number("gelf-tcp-max-reconnect").unwrap_or(3);
                        t.delay = Duration::from_secs(
                            number("gelf-tcp-reconnect-delay").unwrap_or(1).into(),
                        );
                        t.connect()
                            .map_err(|e| format!("gelf: cannot connect to GELF endpoint: {e}"))?;
                        Conn::Tcp(Box::new(t))
                    }
                    _ => return Err("gelf: endpoint needs to be TCP or UDP".to_string()),
                };
                Kind::Gelf {
                    conn,
                    compression: option("gelf-compression-type")
                        .unwrap_or("gzip")
                        .to_string(),
                    level: option("gelf-compression-level")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(1),
                }
            }
            "fluentd" => {
                let address = option("fluentd-address").unwrap_or("127.0.0.1:24224");
                let (scheme, rest) = address.split_once("://").unwrap_or(("tcp", address));
                let tls = match scheme {
                    "tcp" => None,
                    "tls" => Some(Tls::new(&Options::default())?),
                    "unix" => None,
                    other => return Err(format!("fluentd: {other} sockets are not available")),
                };
                if scheme == "unix" && rest.is_empty() {
                    return Err("fluentd: path is empty".to_string());
                }
                let target = if scheme == "unix" {
                    address.to_string()
                } else {
                    with_port(rest, 24224)
                };
                let mut t = Tcp::new(&target, tls);
                if let Some(n) = option("fluentd-max-retries").and_then(|v| v.parse().ok()) {
                    t.retries = n;
                }
                if let Some(d) = option("fluentd-retry-wait").and_then(duration) {
                    t.delay = d;
                }
                if let Some(d) = option("fluentd-write-timeout").and_then(duration) {
                    t.write_timeout = d.max(Duration::from_millis(1));
                }
                if !truthy("fluentd-async") {
                    t.connect()?;
                }
                Kind::Fluentd {
                    conn: Conn::Tcp(Box::new(t)),
                    nanos: truthy("fluentd-sub-second-precision"),
                    ack: truthy("fluentd-request-ack"),
                }
            }
            "splunk" => {
                let base = option("splunk-url").unwrap_or("").trim_end_matches('/');
                let url = format!("{base}/services/collector/event/1.0");
                let headers = vec![format!(
                    "Authorization: Splunk {}",
                    option("splunk-token").unwrap_or("")
                )];
                let insecure = truthy("splunk-insecureskipverify");
                let ca = option("splunk-capath");
                let name = option("splunk-caname");
                let tls = (url.starts_with("https://") && (ca.is_some() || name.is_some()))
                    .then(|| {
                        Tls::new(&Options {
                            ca,
                            name,
                            skip_verify: insecure,
                            ..Options::default()
                        })
                    })
                    .transpose()?;
                if option("splunk-verify-connection") != Some("false") {
                    let status = post("OPTIONS", &url, &headers, &[], insecure, tls.as_ref())?;
                    if status != 200 {
                        return Err(format!("splunk: failed to verify connection - {status}"));
                    }
                }
                let mut fields = Map::new();
                for (key, name) in [
                    ("splunk-source", "source"),
                    ("splunk-sourcetype", "sourcetype"),
                    ("splunk-index", "index"),
                ] {
                    if let Some(v) = option(key) {
                        fields.insert(name.to_string(), json!(v));
                    }
                }
                Kind::Splunk {
                    url,
                    headers,
                    format: option("splunk-format").unwrap_or("inline").to_string(),
                    fields,
                    gzip: truthy("splunk-gzip").then(|| {
                        option("splunk-gzip-level")
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(6)
                    }),
                    insecure,
                    tls,
                }
            }
            "awslogs" => Kind::Aws(Aws::open(options, &info)?),
            other => return Err(format!("plugin \"{other}\" not found")),
        };
        Ok(Sink { kind, info })
    }

    fn deliver(&mut self, batch: &[Record]) {
        let info = &self.info;
        match &mut self.kind {
            Kind::Syslog {
                conn,
                facility,
                format,
                counted,
            } => {
                for r in batch {
                    let stream = matches!(conn, Conn::Tcp(..)) && !*counted;
                    let mut m = syslog(info, r, *facility, format, stream);
                    if *counted {
                        let mut framed = format!("{} ", m.len()).into_bytes();
                        framed.append(&mut m);
                        m = framed;
                    }
                    conn.send(&m);
                }
            }
            Kind::Gelf {
                conn,
                compression,
                level,
            } => {
                for r in batch {
                    gelf(conn, info, r, compression, *level);
                }
            }
            Kind::Fluentd { conn, nanos, ack } => {
                for (i, r) in batch.iter().enumerate() {
                    let mut m = fluentd(info, r, *nanos);
                    let Conn::Tcp(t) = conn else { continue };
                    if !*ack {
                        t.send(&m, None);
                        continue;
                    }
                    // A fourth element, `{"chunk": id}`, which the server repeats.
                    let id = format!("{}-{i}", r.time.as_nanos());
                    m[0] = 0x94;
                    m.push(0x81);
                    msgpack_text(&mut m, b"chunk");
                    msgpack_text(&mut m, id.as_bytes());
                    t.send(&m, Some(&id));
                }
            }
            Kind::Splunk {
                url,
                headers,
                format,
                fields,
                gzip,
                insecure,
                tls,
            } => {
                let mut body = Vec::new();
                for r in batch {
                    body.extend_from_slice(splunk(info, r, format, fields).to_string().as_bytes());
                }
                let mut headers = headers.clone();
                if let Some(level) = *gzip {
                    body = compress(&body, "gzip", level);
                    headers.push("Content-Encoding: gzip".into());
                }
                for _ in 0..3 {
                    let sent = post("POST", url, &headers, &body, *insecure, tls.as_ref());
                    if sent == Ok(200) {
                        break;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
            Kind::Aws(aws) => aws.add(batch),
        }
    }

    /// Between batches, and at the end: a multiline event waiting for more lines is sent.
    fn tick(&mut self, end: bool) {
        if let Kind::Aws(aws) = &mut self.kind {
            aws.tick(end);
        }
    }
}

/// A Go duration (`1s`, `500ms`) or a number of seconds.
fn duration(text: &str) -> Option<Duration> {
    let split = text
        .find(|c: char| c.is_ascii_alphabetic())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let n: f64 = number.parse().ok()?;
    let scale = match unit {
        "ms" => 0.001,
        "" | "s" => 1.0,
        "m" => 60.0,
        "h" => 3600.0,
        _ => return None,
    };
    Duration::try_from_secs_f64(n * scale).ok()
}

/// One HTTP request and its status: WinHTTP, or HTTP/1.1 over our TLS when the options name the
/// authority.
fn post(
    method: &str,
    url: &str,
    headers: &[String],
    body: &[u8],
    insecure: bool,
    tls: Option<&Tls>,
) -> Result<u32, String> {
    let Some(tls) = tls else {
        return crate::registry::request(method, url, headers, body, insecure).map(|r| r.status);
    };
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let address = with_port(authority, 443);
    let host = address.rsplit_once(':').map_or(authority, |(h, _)| h);
    let tcp = dial(&address).map_err(|e| format!("dial tcp {address}: {e}"))?;
    let _ = tcp.set_read_timeout(Some(TIMEOUT));
    let _ = tcp.set_write_timeout(Some(TIMEOUT));
    let mut s = tls.connect(tcp, host)?;
    let mut head = format!(
        "{method} /{path} HTTP/1.1\r\nHost: {authority}\r\nContent-Length: {}\r\n\
         Connection: close\r\n",
        body.len()
    );
    for h in headers {
        head.push_str(h);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    let fail = |e: std::io::Error| e.to_string();
    s.write_all(head.as_bytes()).map_err(fail)?;
    s.write_all(body).map_err(fail)?;
    s.flush().map_err(fail)?;
    let mut answer = [0u8; 12];
    s.read_exact(&mut answer).map_err(fail)?;
    std::str::from_utf8(&answer[9..])
        .ok()
        .and_then(|c| c.parse().ok())
        .ok_or_else(|| "malformed HTTP response".to_string())
}

/// Year, month and day of a number of days since 1970 (Howard Hinnant's civil_from_days).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// The date and the time of day, in UTC.
fn parts(t: Duration) -> (i64, u32, u32, u64, u64, u64) {
    let s = t.as_secs();
    let (year, month, day) = civil((s / 86400) as i64);
    (year, month, day, s / 3600 % 24, s / 60 % 60, s % 60)
}

/// One syslog message, in the formats of Docker's driver.
fn syslog(info: &Info, r: &Record, facility: u8, format: &str, stream: bool) -> Vec<u8> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let priority = u32::from(facility) * 8 + if r.stderr { 3 } else { 6 };
    let (year, month, day, h, m, s) = parts(r.time);
    let pid = std::process::id();
    let tag = &info.tag;
    let line = String::from_utf8_lossy(&r.line);
    let head = match format {
        "rfc3164" => format!(
            "<{priority}>{} {day:2} {h:02}:{m:02}:{s:02} {} {tag}[{pid}]: ",
            MONTHS[month as usize - 1],
            info.hostname
        ),
        "rfc5424" | "rfc5424micro" => {
            let fraction = if format == "rfc5424micro" {
                format!(".{:06}", r.time.subsec_micros())
            } else {
                String::new()
            };
            format!(
                "<{priority}>1 {year}-{month:02}-{day:02}T{h:02}:{m:02}:{s:02}{fraction}Z {} {tag} \
                 {pid} {tag} - ",
                info.hostname
            )
        }
        _ => format!(
            "<{priority}>{} {day:2} {h:02}:{m:02}:{s:02} {tag}[{pid}]: ",
            MONTHS[month as usize - 1]
        ),
    };
    let mut out = (head + &line).into_bytes();
    if stream {
        out.push(b'\n');
    }
    out
}

fn compress(data: &[u8], kind: &str, level: u32) -> Vec<u8> {
    let level = flate2::Compression::new(level.min(9));
    let done = match kind {
        "zlib" => {
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), level);
            e.write_all(data).and_then(|()| e.finish())
        }
        "gzip" => {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), level);
            e.write_all(data).and_then(|()| e.finish())
        }
        _ => return data.to_vec(),
    };
    done.unwrap_or_else(|_| data.to_vec())
}

/// A GELF 1.1 message: compressed and in chunks over UDP, NUL-terminated over TCP.
fn gelf(conn: &mut Conn, info: &Info, r: &Record, compression: &str, level: u32) {
    let mut m = json!({
        "version": "1.1",
        "host": info.hostname,
        "short_message": String::from_utf8_lossy(&r.line),
        "timestamp": r.time.as_millis() as f64 / 1000.0,
        "level": if r.stderr { 3 } else { 6 },
        "_container_id": info.id,
        "_container_name": info.name,
        "_image_id": info.image_id,
        "_image_name": info.image,
        "_command": info.command,
        "_tag": info.tag,
        "_created": rfc3339(Duration::from_secs(info.created)),
    });
    for (k, v) in &info.attributes {
        m[format!("_{k}")] = json!(v);
    }
    let data = m.to_string().into_bytes();
    if matches!(conn, Conn::Tcp(..)) {
        let mut data = data;
        data.push(0);
        conn.send(&data);
        return;
    }
    let data = compress(&data, compression, level);
    const CHUNK: usize = 8192 - 12;
    if data.len() <= 8192 {
        conn.send(&data);
        return;
    }
    let count = data.len().div_ceil(CHUNK).min(128);
    let id = (r.time.as_nanos() as u64).to_be_bytes();
    for (i, piece) in data.chunks(CHUNK).take(count).enumerate() {
        let mut c = vec![0x1e, 0x0f];
        c.extend_from_slice(&id);
        c.extend_from_slice(&[i as u8, count as u8]);
        c.extend_from_slice(piece);
        conn.send(&c);
    }
}

fn rfc3339(t: Duration) -> String {
    let (year, month, day, h, m, s) = parts(t);
    format!("{year}-{month:02}-{day:02}T{h:02}:{m:02}:{s:02}Z")
}

fn msgpack_text(out: &mut Vec<u8>, s: &[u8]) {
    match s.len() {
        n if n < 32 => out.push(0xa0 | n as u8),
        n if n < 256 => out.extend_from_slice(&[0xd9, n as u8]),
        n if n < 65536 => {
            out.push(0xda);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(0xdb);
            out.extend_from_slice(&(n as u32).to_be_bytes());
        }
    }
    out.extend_from_slice(s);
}

/// A message of the fluentd forward protocol: `[tag, time, record]`.
fn fluentd(info: &Info, r: &Record, nanos: bool) -> Vec<u8> {
    let mut out = vec![0x93];
    msgpack_text(&mut out, info.tag.as_bytes());
    let seconds = r.time.as_secs() as u32;
    if nanos {
        // EventTime: an extension of type 0.
        out.extend_from_slice(&[0xd7, 0x00]);
        out.extend_from_slice(&seconds.to_be_bytes());
        out.extend_from_slice(&r.time.subsec_nanos().to_be_bytes());
    } else {
        out.push(0xce);
        out.extend_from_slice(&seconds.to_be_bytes());
    }
    let source: &[u8] = if r.stderr { b"stderr" } else { b"stdout" };
    let mut fields: Vec<(&str, &[u8])> = vec![
        ("container_id", info.id.as_bytes()),
        ("container_name", info.name.as_bytes()),
        ("source", source),
        ("log", &r.line),
    ];
    fields.extend(
        info.attributes
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_bytes())),
    );
    out.push(0xde);
    out.extend_from_slice(&(fields.len() as u16).to_be_bytes());
    for (k, v) in fields {
        msgpack_text(&mut out, k.as_bytes());
        msgpack_text(&mut out, v);
    }
    out
}

/// An event of Splunk's HTTP Event Collector.
fn splunk(info: &Info, r: &Record, format: &str, fields: &Map<String, Value>) -> Value {
    let line = String::from_utf8_lossy(&r.line).into_owned();
    let source = if r.stderr { "stderr" } else { "stdout" };
    let event = if format == "raw" {
        let attributes: String = info
            .attributes
            .iter()
            .map(|(k, v)| format!("{k}={v} "))
            .collect();
        Value::String(format!("{} {attributes}{line}", info.tag))
    } else {
        let line = if format == "json" {
            serde_json::from_str(&line).unwrap_or(Value::String(line))
        } else {
            Value::String(line)
        };
        let mut e = json!({"line": line, "source": source, "tag": info.tag});
        if !info.attributes.is_empty() {
            let attrs: Map<String, Value> = info
                .attributes
                .iter()
                .map(|(k, v)| (k.clone(), json!(v)))
                .collect();
            e["attrs"] = Value::Object(attrs);
        }
        e
    };
    let mut out = json!({
        "event": event,
        "time": format!("{}.{:06}", r.time.as_secs(), r.time.subsec_micros()),
        "host": info.hostname,
    });
    for (k, v) in fields {
        out[k] = v.clone();
    }
    out
}

fn digest(data: &[u8]) -> Vec<u8> {
    let hex = crate::sha256::hex(data);
    (0..hex.len() / 2)
        .filter_map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok())
        .collect()
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner: Vec<u8> = block.iter().map(|b| b ^ 0x36).collect();
    inner.extend_from_slice(data);
    let mut outer: Vec<u8> = block.iter().map(|b| b ^ 0x5c).collect();
    outer.extend_from_slice(&digest(&inner));
    digest(&outer)
}

/// CloudWatch Logs, with requests signed with Signature Version 4.
struct Aws {
    url: String,
    region: String,
    /// Temporary ones run out: they are asked for again when the service says so.
    credentials: std::cell::RefCell<Credentials>,
    credentials_endpoint: Option<String>,
    group: String,
    stream: String,
    format: String,
    /// The line that starts an event (`multiline-pattern` or `datetime-format`).
    starts: Option<Pattern>,
    /// The event being joined: time of its first line, text, and when the last line came.
    pending: Option<(u64, String, Instant)>,
    interval: Duration,
}

/// Access key, secret and session token.
type Credentials = (String, String, String);

/// The SDK's chain: the environment, the shared credentials file, the container credentials
/// endpoint, and the role of the EC2 instance.
fn credentials(endpoint: Option<&str>) -> Option<Credentials> {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    if let (Some(key), Some(secret)) = (env("AWS_ACCESS_KEY_ID"), env("AWS_SECRET_ACCESS_KEY")) {
        return Some((key, secret, env("AWS_SESSION_TOKEN").unwrap_or_default()));
    }
    let file = env("AWS_SHARED_CREDENTIALS_FILE")
        .or_else(|| env("USERPROFILE").map(|home| format!("{home}\\.aws\\credentials")));
    let profile = env("AWS_PROFILE").unwrap_or_else(|| "default".into());
    if let Some(text) = file.and_then(|f| std::fs::read_to_string(f).ok())
        && let Some(found) = shared_credentials(&text, &profile)
    {
        return Some(found);
    }
    let relative = endpoint
        .map(str::to_string)
        .or_else(|| env("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI"));
    let body = match relative {
        Some(relative) => {
            let url = format!("http://169.254.170.2{relative}");
            crate::registry::request("GET", &url, &[], &[], false)
                .ok()?
                .body
        }
        None => {
            let folder = "/latest/meta-data/iam/security-credentials/";
            let role = instance_metadata(folder)?;
            let role = String::from_utf8(role).ok()?;
            instance_metadata(&format!("{folder}{}", role.lines().next()?.trim()))?
        }
    };
    let v: Value = serde_json::from_slice(&body).ok()?;
    let text = |k: &str| v[k].as_str().map(str::to_string);
    Some((
        text("AccessKeyId")?,
        text("SecretAccessKey")?,
        text("Token").unwrap_or_default(),
    ))
}

/// A value of the EC2 instance metadata service, with a session token (IMDSv2) when it
/// gives one. None outside EC2.
fn instance_metadata(path: &str) -> Option<Vec<u8>> {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    if env("AWS_EC2_METADATA_DISABLED").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
        return None;
    }
    let base =
        env("AWS_EC2_METADATA_SERVICE_ENDPOINT").unwrap_or_else(|| "http://169.254.169.254".into());
    let base = base.trim_end_matches('/');
    // Outside EC2 nothing answers there: do not wait the whole HTTP timeout to learn it.
    let authority = base.split_once("://").map_or(base, |(_, a)| a);
    dial_within(&with_port(authority, 80), Duration::from_secs(1)).ok()?;
    let ttl = ["X-aws-ec2-metadata-token-ttl-seconds: 21600".to_string()];
    let token =
        crate::registry::request("PUT", &format!("{base}/latest/api/token"), &ttl, &[], false)
            .ok()
            .filter(|r| r.status == 200)
            .map(|r| {
                format!(
                    "X-aws-ec2-metadata-token: {}",
                    String::from_utf8_lossy(&r.body).trim()
                )
            });
    let headers: Vec<String> = token.into_iter().collect();
    let r = crate::registry::request("GET", &format!("{base}{path}"), &headers, &[], false).ok()?;
    (r.status == 200).then_some(r.body)
}

fn shared_credentials(text: &str, profile: &str) -> Option<(String, String, String)> {
    let mut inside = false;
    let (mut key, mut secret, mut session) = (None, None, String::new());
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            inside = name.trim() == profile;
        } else if inside && let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "aws_access_key_id" => key = Some(v.trim().to_string()),
                "aws_secret_access_key" => secret = Some(v.trim().to_string()),
                "aws_session_token" => session = v.trim().to_string(),
                _ => {}
            }
        }
    }
    Some((key?, secret?, session))
}

/// `awslogs-datetime-format` (strftime) as the pattern of a line that starts an event.
fn datetime_pattern(format: &str) -> String {
    let mut out = String::new();
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            if "\\.+*?()|[]{}^$".contains(c) {
                out.push('\\');
            }
            out.push(c);
            continue;
        }
        out.push_str(match chars.next() {
            Some('a') => "(?:Mon|Tue|Wed|Thu|Fri|Sat|Sun)",
            Some('A') => "(?:Monday|Tuesday|Wednesday|Thursday|Friday|Saturday|Sunday)",
            Some('w') => "[0-6]",
            Some('d') => "(?:0[1-9]|[12][0-9]|3[01])",
            Some('b') => "(?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)",
            Some('B') => {
                "(?:January|February|March|April|May|June|July|August|September|October|November|\
                 December)"
            }
            Some('m') => "(?:0[1-9]|1[0-2])",
            Some('Y') => "(?:19|20)\\d{2}",
            Some('y') => "\\d{2}",
            Some('H') => "(?:[01][0-9]|2[0-3])",
            Some('I') => "(?:0[0-9]|1[0-2])",
            Some('p') => "[AP]M",
            Some('M' | 'S') => "[0-5][0-9]",
            Some('f') => "\\d{6}",
            Some('L') => "\\d{3}",
            Some('z') => "[+-]\\d{4}",
            Some('Z') => "[A-Z]{3}",
            Some('j') => "[0-3][0-9][0-9]",
            _ => "%",
        });
    }
    out
}

impl Aws {
    fn open(options: &[(String, String)], info: &Info) -> Result<Aws, String> {
        let option = |k: &str| get(options, k).filter(|v| !v.is_empty());
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let region = option("awslogs-region")
            .map(str::to_string)
            .or_else(|| env("AWS_REGION"))
            // On EC2, the instance's own.
            .or_else(|| {
                let document = instance_metadata("/latest/dynamic/instance-identity/document")?;
                let document: Value = serde_json::from_slice(&document).ok()?;
                document["region"].as_str().map(str::to_string)
            })
            .ok_or("failed to determine AWS region: set the awslogs-region log option")?;
        let endpoint = option("awslogs-credentials-endpoint");
        let found =
            credentials(endpoint).ok_or("NoCredentialProviders: no valid providers in chain")?;
        let starts = option("awslogs-multiline-pattern")
            .map(str::to_string)
            .or_else(|| option("awslogs-datetime-format").map(datetime_pattern))
            .map(|p| {
                Pattern::new(&p).ok_or_else(|| {
                    format!("awslogs could not parse multiline pattern key: \"{p}\"")
                })
            })
            .transpose()?;
        let aws = Aws {
            url: option("awslogs-endpoint")
                .map(str::to_string)
                .unwrap_or_else(|| format!("https://logs.{region}.amazonaws.com")),
            region,
            credentials: found.into(),
            credentials_endpoint: endpoint.map(str::to_string),
            format: option("awslogs-format").unwrap_or("").to_string(),
            starts,
            pending: None,
            interval: Duration::from_secs(
                option("awslogs-force-flush-interval-seconds")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(5),
            ),
            group: option("awslogs-group").unwrap_or("").to_string(),
            stream: option("awslogs-stream")
                .map(str::to_string)
                .unwrap_or_else(|| info.tag.clone()),
        };
        let create = |target: &str, body: Value| -> Result<(), String> {
            let r = aws.call(target, &body)?;
            let text = String::from_utf8_lossy(&r.body);
            if r.status == 200 || text.contains("ResourceAlreadyExistsException") {
                return Ok(());
            }
            Err(format!("failed to create Cloudwatch log stream: {text}"))
        };
        if option("awslogs-create-group") == Some("true") {
            create("CreateLogGroup", json!({"logGroupName": aws.group}))?;
        }
        if option("awslogs-create-stream") != Some("false") {
            create(
                "CreateLogStream",
                json!({"logGroupName": aws.group, "logStreamName": aws.stream}),
            )?;
        }
        Ok(aws)
    }

    fn call(&self, target: &str, body: &Value) -> Result<crate::registry::Response, String> {
        let r = self.send(target, body)?;
        if r.status != 200
            && String::from_utf8_lossy(&r.body).contains("ExpiredToken")
            && let Some(fresh) = credentials(self.credentials_endpoint.as_deref())
        {
            *self.credentials.borrow_mut() = fresh;
            return self.send(target, body);
        }
        Ok(r)
    }

    fn send(&self, target: &str, body: &Value) -> Result<crate::registry::Response, String> {
        let payload = body.to_string().into_bytes();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let (year, month, day, h, m, s) = parts(now);
        let date = format!("{year}{month:02}{day:02}");
        let stamp = format!("{date}T{h:02}{m:02}{s:02}Z");
        let host = self
            .url
            .split_once("://")
            .map_or(self.url.as_str(), |(_, h)| h)
            .trim_end_matches('/');
        let target = format!("Logs_20140328.{target}");
        let mut signed = vec![
            ("content-type", "application/x-amz-json-1.1".to_string()),
            ("host", host.to_string()),
            ("x-amz-date", stamp.clone()),
        ];
        let (access, secret, session) = self.credentials.borrow().clone();
        if !session.is_empty() {
            signed.push(("x-amz-security-token", session));
        }
        signed.push(("x-amz-target", target));
        let names: Vec<&str> = signed.iter().map(|(k, _)| *k).collect();
        let names = names.join(";");
        let canonical = format!(
            "POST\n/\n\n{}\n{names}\n{}",
            signed
                .iter()
                .map(|(k, v)| format!("{k}:{v}\n"))
                .collect::<String>(),
            crate::sha256::hex(&payload)
        );
        let scope = format!("{date}/{}/logs/aws4_request", self.region);
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
            crate::sha256::hex(canonical.as_bytes())
        );
        let mut key = hmac(format!("AWS4{secret}").as_bytes(), date.as_bytes());
        for part in [self.region.as_str(), "logs", "aws4_request"] {
            key = hmac(&key, part.as_bytes());
        }
        let signature: String = hmac(&key, to_sign.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let mut headers: Vec<String> = signed
            .iter()
            .filter(|(k, _)| *k != "host")
            .map(|(k, v)| format!("{k}: {v}"))
            .collect();
        headers.push(format!(
            "Authorization: AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, \
             Signature={signature}",
            access
        ));
        if !self.format.is_empty() {
            headers.push(format!("x-amzn-logs-format: {}", self.format));
        }
        let url = format!("{}/", self.url.trim_end_matches('/'));
        crate::registry::request("POST", &url, &headers, &payload, false)
    }

    fn add(&mut self, batch: &[Record]) {
        let mut events = Vec::new();
        for r in batch {
            let line = String::from_utf8_lossy(&r.line);
            let time = r.time.as_millis() as u64;
            let Some(starts) = &self.starts else {
                if !line.is_empty() {
                    events.push((time, line.into_owned()));
                }
                continue;
            };
            match &mut self.pending {
                Some((_, text, last))
                    if !starts.is_match(&line) && text.len() + line.len() < 256 * 1024 =>
                {
                    text.push('\n');
                    text.push_str(&line);
                    *last = Instant::now();
                }
                _ => {
                    let new = (time, line.into_owned(), Instant::now());
                    events.extend(self.pending.replace(new).map(|(t, text, _)| (t, text)));
                }
            }
        }
        self.put(events);
    }

    fn tick(&mut self, end: bool) {
        if let Some((_, _, last)) = &self.pending
            && (end || last.elapsed() >= self.interval)
        {
            let events = self.pending.take().map(|(t, text, _)| (t, text));
            self.put(events.into_iter().collect());
        }
    }

    fn put(&self, events: Vec<(u64, String)>) {
        let events: Vec<Value> = events
            .into_iter()
            .filter(|(_, m)| !m.is_empty())
            .map(|(t, m)| json!({"timestamp": t, "message": m}))
            .collect();
        if events.is_empty() {
            return;
        }
        let body = json!({
            "logGroupName": self.group, "logStreamName": self.stream, "logEvents": events,
        });
        for _ in 0..3 {
            if self
                .call("PutLogEvents", &body)
                .is_ok_and(|r| r.status == 200)
            {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_and_dates() {
        // RFC 4231, test case 2.
        let mac: String = hmac(b"Jefe", b"what do ya want for nothing?")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(
            mac,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(
            rfc3339(Duration::from_secs(1_700_000_000)),
            "2023-11-14T22:13:20Z"
        );
        let is = |p: &str, t: &str| Pattern::new(p).expect("a pattern").is_match(t);
        assert!(is("^com\\.example\\.(web|db)$", "com.example.db"));
        assert!(!is("^com\\.example$", "com.example.db"));
        assert!(is("A[0-9]+B?", "xA12y") && !is("A[^0-9]", "A1"));
        assert!(is("^\\d{4}-\\d{2} ", "2024-01 x") && !is("^\\d{4}-", "24-01"));
        assert!(is(&datetime_pattern("[%Y-%m-%d]"), "[2024-01-31] up"));
        let file = "[other]\naws_access_key_id=a\n[default]\naws_access_key_id = k\n\
                    aws_secret_access_key = s\n";
        assert_eq!(
            shared_credentials(file, "default"),
            Some(("k".into(), "s".into(), String::new()))
        );
    }
}
