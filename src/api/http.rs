//! The little of HTTP/1.1 that the Docker API needs: keep-alive, chunked bodies both ways and
//! the hijacked connections of `attach` and `exec`.

use super::net::{Reader, Stream};
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Read};

pub const API_VERSION: &str = "1.47";

pub struct Request {
    pub method: String,
    /// Without the `/v1.47` prefix.
    pub path: String,
    pub query: Vec<(String, String)>,
    /// The one in the prefix.
    pub version: Option<(u32, u32)>,
    headers: Vec<(String, String)>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Every value of a header that comes more than once.
    pub fn headers_all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        self.headers
            .iter()
            .filter(move |(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn param(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn params<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        self.query
            .iter()
            .filter(move |(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn flag(&self, name: &str) -> bool {
        matches!(self.param(name), Some("1" | "true" | "True"))
    }

    /// The `filters` parameter: `{"label":{"a=b":true}}` or `{"label":["a=b"]}`.
    pub fn filters(&self) -> Vec<(String, String)> {
        let Some(Value::Object(m)) = self
            .param("filters")
            .and_then(|f| serde_json::from_str(f).ok())
        else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (k, v) in m {
            match v {
                Value::Object(set) => out.extend(set.keys().map(|x| (k.clone(), x.clone()))),
                Value::Array(list) => out.extend(
                    list.iter()
                        .filter_map(|x| Some((k.clone(), x.as_str()?.to_string()))),
                ),
                _ => {}
            }
        }
        out
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |x: u8| (x as char).to_digit(16);
        match b[i] {
            b'%' if i + 2 < b.len() => match (hex(b[i + 1]), hex(b[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push((h * 16 + l) as u8);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `/v1.47/containers/a%2Fb/json?all=1` → the path without the version and the parameters.
fn split_target(target: &str) -> (String, Vec<(String, String)>) {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let path = match path.strip_prefix("/v").and_then(|p| p.split_once('/')) {
        Some((version, rest))
            if !version.is_empty() && version.chars().all(|c| c.is_ascii_digit() || c == '.') =>
        {
            format!("/{rest}")
        }
        _ => path.to_string(),
    };
    let query = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (percent_decode(k), percent_decode(v))
        })
        .collect();
    (percent_decode_path(&path), query)
}

fn percent_decode_path(p: &str) -> String {
    percent_decode(&p.replace('+', "%2B"))
}

/// The request body, by length or in chunks.
pub struct Body<'a> {
    from: &'a mut BufReader<Reader>,
    left: u64,
    chunked: bool,
    done: bool,
}

impl Read for Body<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.chunked && self.left == 0 && !self.done {
            let mut line = String::new();
            self.from.read_line(&mut line)?;
            if line.trim().is_empty() {
                line.clear();
                self.from.read_line(&mut line)?;
            }
            let size = line.trim().split(';').next().unwrap_or("");
            self.left =
                u64::from_str_radix(size, 16).map_err(|_| io::Error::other("bad chunk size"))?;
            if self.left == 0 {
                // Trailers up to the empty line.
                loop {
                    line.clear();
                    if self.from.read_line(&mut line)? == 0 || line.trim().is_empty() {
                        break;
                    }
                }
                self.done = true;
            }
        }
        if self.done || self.left == 0 {
            return Ok(0);
        }
        let n = buf.len().min(self.left as usize);
        let n = self.from.read(&mut buf[..n])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= n as u64;
        Ok(n)
    }
}

/// One connection, serving requests one after the other.
pub struct Connection {
    pub input: BufReader<Reader>,
}

impl Connection {
    pub fn new(stream: Stream) -> Self {
        Connection {
            input: BufReader::with_capacity(16 << 10, Reader(stream)),
        }
    }

    /// The next request's head; `None` when the client has finished.
    pub fn next(&mut self) -> Option<Request> {
        let mut line = String::new();
        loop {
            line.clear();
            if self.input.read_line(&mut line).ok()? == 0 {
                return None;
            }
            if !line.trim().is_empty() {
                break;
            }
        }
        let mut parts = line.split_whitespace();
        let method = parts.next()?.to_string();
        let target = parts.next()?;
        let version = target
            .strip_prefix("/v")
            .and_then(|t| t.split('/').next()?.split_once('.'))
            .and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)));
        let (path, query) = split_target(target);
        let mut headers = Vec::new();
        loop {
            let mut h = String::new();
            if self.input.read_line(&mut h).ok()? == 0 || h.trim().is_empty() {
                break;
            }
            if headers.len() > 200 || h.len() > 64 << 10 {
                return None;
            }
            if let Some((k, v)) = h.split_once(':') {
                headers.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
        Some(Request {
            method,
            path,
            query,
            version,
            headers,
        })
    }

    pub fn body<'a>(&'a mut self, req: &Request) -> Body<'a> {
        let chunked = req
            .header("transfer-encoding")
            .is_some_and(|v| v.eq_ignore_ascii_case("chunked"));
        let left = if chunked {
            0
        } else {
            req.header("content-length")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0)
        };
        Body {
            from: &mut self.input,
            left,
            chunked,
            done: false,
        }
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        101 => "UPGRADED",
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        304 => "Not Modified",
        400 => "Bad Request",
        404 => "Not Found",
        409 => "Conflict",
        501 => "Not Implemented",
        _ => "Internal Server Error",
    }
}

fn head(status: u16, extra: &str) -> String {
    format!(
        "HTTP/1.1 {status} {}\r\nApi-Version: {API_VERSION}\r\nBuilder-Version: 2\r\nOstype: linux\r\nDocker-Experimental: false\r\nServer: Elfo/{}\r\n{extra}\r\n",
        reason(status),
        env!("CARGO_PKG_VERSION"),
    )
}

/// A complete response with its body (not sent for `HEAD`).
pub fn respond(
    s: &Stream,
    status: u16,
    content_type: &str,
    extra: &str,
    body: &[u8],
) -> io::Result<()> {
    let extra = if status == 204 || status == 304 {
        extra.to_string()
    } else {
        format!(
            "Content-Type: {content_type}\r\nContent-Length: {}\r\n{extra}",
            body.len()
        )
    };
    let mut out = head(status, &extra).into_bytes();
    out.extend_from_slice(body);
    s.send(&out)
}

pub fn respond_json(s: &Stream, status: u16, v: &Value) -> io::Result<()> {
    let mut body = v.to_string().into_bytes();
    body.push(b'\n');
    respond(s, status, "application/json", "", &body)
}

pub fn respond_error(s: &Stream, status: u16, message: &str) -> io::Result<()> {
    respond_json(s, status, &json!({ "message": message }))
}

/// A response of unknown length, sent in chunks as it is produced.
pub struct Chunked {
    stream: Stream,
}

impl Chunked {
    pub fn start(stream: &Stream, content_type: &str) -> io::Result<Chunked> {
        stream.send(
            head(
                200,
                &format!("Content-Type: {content_type}\r\nTransfer-Encoding: chunked\r\n"),
            )
            .as_bytes(),
        )?;
        Ok(Chunked {
            stream: stream.clone(),
        })
    }

    pub fn send(&self, data: &[u8]) -> io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let mut out = format!("{:x}\r\n", data.len()).into_bytes();
        out.extend_from_slice(data);
        out.extend_from_slice(b"\r\n");
        self.stream.send(&out)
    }

    /// One JSON message per line, as Docker's progress and event streams.
    pub fn json(&self, v: &Value) -> io::Result<()> {
        self.send(format!("{v}\n").as_bytes())
    }

    pub fn end(&self) -> io::Result<()> {
        self.stream.send(b"0\r\n\r\n")
    }
}

/// Takes the connection over for raw bytes in both directions (`attach`, `exec`).
pub fn upgrade(s: &Stream, req: &Request, tty: bool) -> io::Result<()> {
    let kind = if tty {
        "application/vnd.docker.raw-stream"
    } else {
        "application/vnd.docker.multiplexed-stream"
    };
    if req.header("upgrade").is_some() {
        s.send(
            head(
                101,
                &format!("Content-Type: {kind}\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n"),
            )
            .as_bytes(),
        )
    } else {
        s.send(head(200, &format!("Content-Type: {kind}\r\n")).as_bytes())
    }
}

/// Takes the connection over for a websocket. What is sent on the stream it gives goes in binary
/// messages.
pub fn websocket(s: &Stream, req: &Request) -> Result<Stream, super::Failure> {
    let wanted = req
        .header("upgrade")
        .is_some_and(|u| u.eq_ignore_ascii_case("websocket"));
    let Some(key) = req.header("sec-websocket-key").filter(|_| wanted) else {
        return Err(super::Failure(400, "not websocket protocol".into()));
    };
    let hash = ring::digest::digest(
        &ring::digest::SHA1_FOR_LEGACY_USE_ONLY,
        format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes(),
    );
    s.send(
        format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
            crate::registry::base64(hash.as_ref())
        )
        .as_bytes(),
    )?;
    Ok(std::sync::Arc::new(Web(s.clone())))
}

struct Web(Stream);

const BINARY: u8 = 2;
const CLOSE: u8 = 8;
const PING: u8 = 9;
const PONG: u8 = 10;

/// A whole message (or control frame) of a server, which does not mask what it sends.
fn message(kind: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x80 | kind];
    match data.len() {
        n @ 0..126 => out.push(n as u8),
        n @ 126..0x1_0000 => {
            out.push(126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(data);
    out
}

impl super::net::Conn for Web {
    fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.recv(buf)
    }
    fn send(&self, buf: &[u8]) -> io::Result<()> {
        self.0.send(&message(BINARY, buf))
    }
    fn finish(&self) {
        // 1000: the normal end.
        let _ = self.0.send(&message(CLOSE, &1000u16.to_be_bytes()));
        self.0.finish();
    }
}

/// The contents of the messages of a websocket's client, one after the other.
#[derive(Default)]
pub struct Messages {
    left: u64,
    mask: [u8; 4],
    at: usize,
}

impl Messages {
    /// 0: the client is done. Pings are answered on `s`.
    pub fn read(&mut self, from: &mut impl Read, s: &Stream, buf: &mut [u8]) -> io::Result<usize> {
        while self.left == 0 {
            let mut head = [0u8; 2];
            from.read_exact(&mut head)?;
            let mut long = [0u8; 8];
            let len = match head[1] & 0x7f {
                126 => {
                    from.read_exact(&mut long[6..])?;
                    u64::from_be_bytes(long)
                }
                127 => {
                    from.read_exact(&mut long)?;
                    u64::from_be_bytes(long)
                }
                n => n.into(),
            };
            self.mask = [0; 4];
            if head[1] & 0x80 != 0 {
                from.read_exact(&mut self.mask)?;
            }
            (self.at, self.left) = (0, len);
            let kind = head[0] & 0xf;
            if kind < CLOSE {
                continue;
            }
            if kind == CLOSE || len > 125 {
                return Ok(0);
            }
            let mut data = vec![0; len as usize];
            from.read_exact(&mut data)?;
            self.unmask(&mut data);
            if kind == PING {
                s.send(&message(PONG, &data))?;
            }
        }
        let n = buf.len().min(self.left.min(1 << 20) as usize);
        let n = from.read(&mut buf[..n])?;
        self.unmask(&mut buf[..n]);
        Ok(n)
    }

    fn unmask(&mut self, data: &mut [u8]) {
        for b in data.iter_mut() {
            *b ^= self.mask[self.at & 3];
            self.at += 1;
        }
        self.left -= data.len() as u64;
    }
}

/// A piece of output as the client expects it: raw with a terminal, else with the header that
/// says which stream it belongs to (1 stdout, 2 stderr).
pub fn frame(tty: bool, stream: u8, data: &[u8]) -> Vec<u8> {
    if tty {
        return data.to_vec();
    }
    let mut out = vec![stream, 0, 0, 0];
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_lose_the_version_and_decode() {
        let (p, q) =
            split_target("/v1.47/images/repo%2Fname:1/json?filters=%7B%22a%22%3A1%7D&x=a+b");
        assert_eq!(p, "/images/repo/name:1/json");
        assert_eq!(q[0], ("filters".into(), "{\"a\":1}".into()));
        assert_eq!(q[1], ("x".into(), "a b".into()));
        assert_eq!(split_target("/volumes/v1").0, "/volumes/v1");
        assert_eq!(split_target("/version").0, "/version");
    }

    #[test]
    fn messages_of_a_websocket_are_unmasked_and_joined() {
        struct Sent(std::sync::Mutex<Vec<u8>>);
        impl super::super::net::Conn for Sent {
            fn recv(&self, _: &mut [u8]) -> io::Result<usize> {
                Ok(0)
            }
            fn send(&self, buf: &[u8]) -> io::Result<()> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(())
            }
            fn finish(&self) {}
        }
        let sent = std::sync::Arc::new(Sent(std::sync::Mutex::default()));
        let s: Stream = sent.clone();
        // "ab" in a first fragment, a ping between them, "c" in the last one, and the close.
        let mut from: &[u8] = &[
            2,
            0x82,
            1,
            2,
            3,
            4,
            b'a' ^ 1,
            b'b' ^ 2,
            0x89,
            0x81,
            5,
            0,
            0,
            0,
            b'p' ^ 5,
            0x80,
            0x81,
            9,
            0,
            0,
            0,
            b'c' ^ 9,
            0x88,
            0x80,
            0,
            0,
            0,
            0,
        ];
        let (mut m, mut buf, mut all) = (Messages::default(), [0u8; 8], Vec::new());
        while let n @ 1.. = m.read(&mut from, &s, &mut buf).unwrap() {
            all.extend_from_slice(&buf[..n]);
        }
        assert_eq!(all, b"abc");
        assert_eq!(*sent.0.lock().unwrap(), [0x8a, 1, b'p']);
        assert_eq!(message(BINARY, &[7; 300])[..5], [0x82, 126, 1, 44, 7]);
    }

    #[test]
    fn frames_carry_the_stream_and_the_length() {
        assert_eq!(frame(false, 2, b"ab"), [2, 0, 0, 0, 0, 0, 0, 2, b'a', b'b']);
        assert_eq!(frame(true, 1, b"ab"), b"ab");
    }
}
