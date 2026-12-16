//! A mock of the cache service of GitHub Actions, both its versions, as the loader and BuildKit
//! talk to it, and of the blob storage its signed URLs point to.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

/// A token that grants one branch, to read and write.
pub const TOKEN: &str = concat!(
    // {"alg":"HS256","typ":"JWT"}
    "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.",
    // {"ac":"[{\"Scope\":\"refs/heads/main\",\"Permission\":3}]","nbf":1,"exp":4102444800}
    "eyJhYyI6Ilt7XCJTY29wZVwiOlwicmVmcy9oZWFkcy9tYWluXCIsXCJQZXJtaXNzaW9uXCI6M31dIiwibmJmIjox",
    "LCJleHAiOjQxMDI0NDQ4MDB9.",
    "c2ln"
);

#[derive(Default)]
struct Entry {
    version: String,
    key: String,
    data: Vec<u8>,
    committed: bool,
    /// Blocks of a blob uploaded in parts.
    blocks: HashMap<String, Vec<u8>>,
}

#[derive(Default)]
pub struct Store {
    entries: Vec<Entry>,
}

impl Store {
    /// The keys written.
    pub fn keys(&self) -> Vec<String> {
        let done = self.entries.iter().filter(|e| e.committed);
        done.map(|e| e.key.clone()).collect()
    }

    fn find(&self, version: &str, keys: &[String]) -> Option<usize> {
        let ready = |e: &Entry| e.committed && e.version == version;
        let exact = keys
            .first()
            .and_then(|k| self.entries.iter().position(|e| ready(e) && e.key == *k));
        exact.or_else(|| {
            keys.iter().find_map(|k| {
                self.entries
                    .iter()
                    .rposition(|e| ready(e) && e.key.starts_with(k.as_str()))
            })
        })
    }

    fn reserve(&mut self, version: &str, key: &str) -> Option<usize> {
        let there = |e: &Entry| e.version == version && e.key == key;
        if self.entries.iter().any(there) {
            return None;
        }
        self.entries.push(Entry {
            version: version.into(),
            key: key.into(),
            ..Entry::default()
        });
        Some(self.entries.len() - 1)
    }
}

pub struct Request {
    pub method: String,
    /// The path and the query.
    pub target: String,
    head: String,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<String> {
        self.head.lines().find_map(|l| {
            l.split_once(':')
                .filter(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.trim().to_string())
        })
    }

    pub fn read(s: &mut TcpStream) -> Option<Request> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 65536];
        let end = loop {
            let n = s.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break p + 4;
            }
        };
        let head = String::from_utf8_lossy(&buf[..end]).to_string();
        let mut first = head.lines().next().unwrap_or("").split(' ');
        let method = first.next().unwrap_or("").to_string();
        let target = first.next().unwrap_or("").to_string();
        let mut request = Request {
            method,
            target,
            head,
            body: buf[end..].to_vec(),
        };
        if request.header("expect").is_some() {
            let _ = s.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
        }
        let len: usize = request
            .header("content-length")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        while request.body.len() < len {
            let n = s.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                break;
            }
            request.body.extend_from_slice(&chunk[..n]);
        }
        // BuildKit does not announce a length for the parts it uploads.
        if request
            .header("transfer-encoding")
            .is_some_and(|v| v == "chunked")
        {
            let mut raw = std::mem::take(&mut request.body);
            while !raw.ends_with(b"0\r\n\r\n") {
                let n = s.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    return None;
                }
                raw.extend_from_slice(&chunk[..n]);
            }
            request.body = dechunked(&raw)?;
        }
        Some(request)
    }
}

pub fn reply(s: &mut TcpStream, status: &str, headers: &str, body: &[u8], head: bool) {
    let out = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(out.as_bytes());
    if !head {
        let _ = s.write_all(body);
    }
}

/// The data of a body sent in chunks.
fn dechunked(mut raw: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line = raw.windows(2).position(|w| w == b"\r\n")?;
        let size = std::str::from_utf8(&raw[..line]).ok()?;
        let size = usize::from_str_radix(size.split(';').next()?, 16).ok()?;
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(raw.get(line + 2..line + 2 + size)?);
        raw = raw.get(line + 4 + size..)?;
    }
}

/// The value of a text field of a small JSON object.
fn field(json: &str, name: &str) -> String {
    let after = json.split(&format!("\"{name}\":\"")).nth(1).unwrap_or("");
    after.split('"').next().unwrap_or("").to_string()
}

fn unescaped(text: &str) -> String {
    let mut out = Vec::new();
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        if b != b'%' {
            out.push(b);
            continue;
        }
        let hex = [bytes.next().unwrap_or(0), bytes.next().unwrap_or(0)];
        let hex = std::str::from_utf8(&hex).unwrap_or("");
        out.extend(u8::from_str_radix(hex, 16).ok());
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Answers the request if it is of the service or of its storage.
pub fn answer(s: &mut TcpStream, r: &Request, store: &Mutex<Store>) -> bool {
    let (path, query) = r.target.split_once('?').unwrap_or((&r.target, ""));
    let parameter = |name: &str| {
        let found = query
            .split('&')
            .filter_map(|p| p.split_once('='))
            .find(|p| p.0 == name);
        found.map(|p| unescaped(p.1)).unwrap_or_default()
    };
    // The address the client used: the signed URLs are reached the same way.
    let host = r.header("host").unwrap_or_default();
    let blob = |at: usize| format!("http://{host}/blob/{at}");
    let body = String::from_utf8_lossy(&r.body).to_string();
    let mut store = store.lock().unwrap();
    let json = "Content-Type: application/json\r\n";
    let v1 = path.split_once("/_apis/artifactcache/").map(|p| p.1);
    let v2 = path.strip_prefix("/twirp/github.actions.results.api.v1.CacheService/");
    if v1.is_some() || v2.is_some() {
        let bearer = r.header("authorization").unwrap_or_default();
        assert_eq!(bearer, format!("Bearer {TOKEN}"), "{}", r.target);
    }
    if let Some(rpc) = v2 {
        let (key, version) = (field(&body, "key"), field(&body, "version"));
        let text = match rpc {
            "GetCacheEntryDownloadURL" => {
                let mut keys = vec![key.clone()];
                let list = body.split("\"restore_keys\":[").nth(1);
                let list = list.and_then(|l| l.split(']').next()).unwrap_or("");
                keys.extend(list.split('"').skip(1).step_by(2).map(str::to_string));
                match store.find(&version, &keys) {
                    Some(at) => format!(
                        "{{\"ok\":true,\"signed_download_url\":\"{}\",\"matched_key\":\"{}\"}}",
                        blob(at),
                        store.entries[at].key
                    ),
                    None => "{\"ok\":false}".to_string(),
                }
            }
            "CreateCacheEntry" => match store.reserve(&version, &key) {
                Some(at) => format!("{{\"ok\":true,\"signed_upload_url\":\"{}\"}}", blob(at)),
                None => {
                    let exists = b"{\"code\":\"already_exists\",\"msg\":\"cache entry exists\"}";
                    reply(s, "409 Conflict", json, exists, false);
                    return true;
                }
            },
            _ => {
                let at = store
                    .entries
                    .iter()
                    .position(|e| e.version == version && e.key == key)
                    .expect("a reserved entry");
                store.entries[at].committed = true;
                format!("{{\"ok\":true,\"entry_id\":\"{at}\"}}")
            }
        };
        reply(s, "200 OK", json, text.as_bytes(), false);
    } else if let Some(rest) = v1 {
        match (r.method.as_str(), rest.split_once('/')) {
            ("GET", None) => {
                let keys: Vec<String> = parameter("keys").split(',').map(str::to_string).collect();
                match store.find(&parameter("version"), &keys) {
                    Some(at) => {
                        let text = format!(
                            "{{\"cacheKey\":\"{}\",\"archiveLocation\":\"{}\"}}",
                            store.entries[at].key,
                            blob(at)
                        );
                        reply(s, "200 OK", json, text.as_bytes(), false);
                    }
                    None => reply(s, "204 No Content", "", b"", false),
                }
            }
            ("POST", None) => match store.reserve(&field(&body, "version"), &field(&body, "key")) {
                Some(at) => {
                    let text = format!("{{\"cacheId\":{}}}", at + 1);
                    reply(s, "201 Created", json, text.as_bytes(), false);
                }
                None => {
                    let text = b"{\"typeKey\":\"ArtifactCacheItemAlreadyExistsException\"}";
                    reply(s, "409 Conflict", json, text, false);
                }
            },
            (method, Some(("caches", id))) => {
                let entry = &mut store.entries[id.parse::<usize>().expect("an id") - 1];
                if method == "PATCH" {
                    let range = r.header("content-range").expect("a range");
                    let from = range.trim_start_matches("bytes ").split('-').next();
                    let from: usize = from.and_then(|f| f.parse().ok()).expect("a start");
                    entry
                        .data
                        .resize(entry.data.len().max(from + r.body.len()), 0);
                    entry.data[from..from + r.body.len()].copy_from_slice(&r.body);
                } else {
                    entry.committed = true;
                }
                reply(s, "204 No Content", "", b"", false);
            }
            _ => reply(s, "404 Not Found", "", b"", false),
        }
    } else if let Some(at) = path.strip_prefix("/blob/") {
        let at: usize = at.parse().expect("a blob");
        let entry = &mut store.entries[at];
        let tags = "ETag: \"1\"\r\nLast-Modified: Thu, 01 Jan 2026 00:00:00 GMT\r\n\
                    x-ms-blob-type: BlockBlob\r\n\
                    x-ms-request-id: 1\r\n";
        match (r.method.as_str(), parameter("comp").as_str()) {
            ("PUT", "block") => {
                entry.blocks.insert(parameter("blockid"), r.body.clone());
                reply(s, "201 Created", tags, b"", false);
            }
            ("PUT", "blocklist") => {
                let ids = body.split("<Latest>").skip(1);
                entry.data = ids
                    .filter_map(|p| entry.blocks.get(p.split('<').next()?))
                    .flatten()
                    .copied()
                    .collect();
                reply(s, "201 Created", tags, b"", false);
            }
            ("PUT", _) => {
                entry.data = r.body.clone();
                reply(s, "201 Created", tags, b"", false);
            }
            _ => {
                let range = r.header("x-ms-range").or_else(|| r.header("range"));
                let from: usize = range
                    .as_deref()
                    .and_then(|v| v.strip_prefix("bytes=")?.split('-').next()?.parse().ok())
                    .unwrap_or(0);
                let len = entry.data.len();
                let part = &entry.data[from.min(len)..];
                let head = r.method == "HEAD";
                if range.is_some() && len > 0 {
                    let tags = format!(
                        "{tags}Content-Range: bytes {from}-{}/{len}\r\n",
                        len.saturating_sub(1)
                    );
                    reply(s, "206 Partial Content", &tags, part, head);
                } else {
                    reply(s, "200 OK", tags, part, head);
                }
            }
        }
    } else {
        return false;
    }
    true
}

/// Serves the mock on a free port of the loopback; returns the port.
#[allow(dead_code)]
pub fn start(store: Arc<Mutex<Store>>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("address").port();
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let store = store.clone();
            std::thread::spawn(move || {
                if let Some(r) = Request::read(&mut s)
                    && !answer(&mut s, &r, &store)
                {
                    reply(&mut s, "404 Not Found", "", b"", false);
                }
            });
        }
    });
    port
}
