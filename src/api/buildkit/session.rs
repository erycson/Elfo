//! What the daemon asks the client of a build for, through the session: the files of the context,
//! secrets, registry credentials, the SSH agent and the place where results and cache go.

use super::super::grpc::Call;
use super::super::h2::H2;
use super::super::net::{Listener, Stream, connect_pipe};
use super::super::proto::{self, Writer};
use std::collections::{BTreeMap, HashSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

const CONTENT: &str = "/containerd.services.content.v1.Content";
const STORE_HEADER: &str = "buildkit-attachable-store-id";

pub struct Session {
    h2: Arc<H2>,
    /// The `/package.Service/Method` names the client serves.
    methods: HashSet<String>,
}

/// The files as the client wants them: by name, part by part, every folder before what is in it,
/// also those the image never lists.
fn walk_order(files: &[crate::image::Node]) -> Vec<crate::image::Node> {
    let mut all: BTreeMap<Vec<&str>, crate::image::Node> = BTreeMap::new();
    for n in files {
        let parts: Vec<&str> = n.path.split('/').skip(1).collect();
        for i in 1..parts.len() {
            all.entry(parts[..i].to_vec())
                .or_insert_with(|| crate::image::Node {
                    path: format!("/{}", parts[..i].join("/")),
                    mode: crate::files::S_IFDIR | 0o755,
                    uid: 0,
                    gid: 0,
                    data: Default::default(),
                });
        }
        all.insert(parts, n.clone());
    }
    all.into_values().collect()
}

/// A pipe that leads to the client's agent.
pub struct Forwarded {
    pub pipe: String,
    over: Arc<AtomicBool>,
}

impl Drop for Forwarded {
    fn drop(&mut self) {
        self.over.store(true, Ordering::Relaxed);
        // Wakes the thread that waits for the next connection.
        let _ = connect_pipe(&self.pipe);
    }
}

/// The bytes of a connection, both ways, as `BytesMessage`s of a call.
fn carry(mut call: Call, inside: Stream) {
    let (mut answers, out) = (call.another(), inside.clone());
    let back = std::thread::spawn(move || {
        while let Ok(Some(m)) = answers.recv() {
            if out.send(proto::bytes(&m, 1)).is_err() {
                break;
            }
        }
        out.finish();
    });
    let mut buf = [0u8; 16 << 10];
    while let Ok(n @ 1..) = inside.recv(&mut buf) {
        let mut m = Writer::new();
        m.bytes(1, &buf[..n]);
        if call.send(&m.0).is_err() {
            break;
        }
    }
    let _ = call.close_send();
    let _ = back.join();
}

// The packets of BuildKit's file transfer (fsutil).
const STAT: u64 = 0;
const REQ: u64 = 1;
const DATA: u64 = 2;
const FIN: u64 = 3;
const ERR: u64 = 4;

// Go's `os.FileMode` bits.
const GO_DIR: u64 = 1 << 31;
const GO_LINK: u64 = 1 << 27;

fn packet(kind: u64, id: u64, data: &[u8]) -> Writer {
    let mut p = Writer::new();
    p.uint(1, kind).uint(3, id).bytes(4, data);
    p
}

fn failed(what: &str, e: impl std::fmt::Display) -> String {
    format!("{what}: {e}")
}

impl Session {
    pub fn new(h2: Arc<H2>, methods: HashSet<String>) -> Session {
        Session { h2, methods }
    }

    pub fn closed(&self) -> bool {
        self.h2.closed()
    }

    pub fn serves(&self, method: &str) -> bool {
        self.methods.contains(method)
    }

    pub fn call(&self, path: &str, metadata: &[(&str, &str)]) -> Result<Call, String> {
        Call::start(&self.h2, path, metadata).map_err(|e| failed(path, e))
    }

    /// A call with one message and one answer.
    pub fn unary(
        &self,
        path: &str,
        metadata: &[(&str, &str)],
        request: &Writer,
    ) -> Result<Vec<u8>, String> {
        let mut c = self.call(path, metadata)?;
        c.send(&request.0).map_err(|e| failed(path, e))?;
        c.close_send().map_err(|e| failed(path, e))?;
        let answer = c.recv().map_err(|e| failed(path, e))?;
        if answer.is_some() {
            while c.recv().is_ok_and(|m| m.is_some()) {}
        }
        c.status()?;
        Ok(answer.unwrap_or_default())
    }

    pub fn secret(&self, id: &str) -> Result<Option<Vec<u8>>, String> {
        const PATH: &str = "/moby.buildkit.secrets.v1.Secrets/GetSecret";
        if !self.serves(PATH) {
            return Ok(None);
        }
        let mut r = Writer::new();
        r.string(1, id);
        match self.unary(PATH, &[], &r) {
            Ok(answer) => Ok(Some(proto::bytes(&answer, 1).to_vec())),
            Err(e) if e.contains("not found") => Ok(None),
            Err(e) => Err(format!("secret {id}: {e}")),
        }
    }

    /// The user and password or token of the client for a registry.
    pub fn credentials(&self, host: &str) -> Option<(String, String)> {
        let mut r = Writer::new();
        r.string(1, host);
        let answer = self
            .unary("/moby.filesync.v1.Auth/Credentials", &[], &r)
            .ok()?;
        let (user, secret) = (proto::string(&answer, 1), proto::string(&answer, 2));
        (!secret.is_empty()).then_some((user, secret))
    }

    /// A blob of a content store the client shares (`type=local` caches).
    pub fn read_blob(&self, store: &str, digest: &str) -> Result<Vec<u8>, String> {
        let mut r = Writer::new();
        r.string(1, digest);
        let path = format!("{CONTENT}/Read");
        let mut c = self.call(&path, &[(STORE_HEADER, store)])?;
        let io = |e: io::Error| failed("cache", e);
        c.send(&r.0).map_err(io)?;
        c.close_send().map_err(io)?;
        let mut all = Vec::new();
        while let Some(m) = c.recv().map_err(io)? {
            all.extend_from_slice(proto::bytes(&m, 2));
        }
        c.status()?;
        Ok(all)
    }

    /// Puts a blob in that store.
    pub fn write_blob(&self, store: &str, digest: &str, data: &[u8]) -> Result<(), String> {
        const COMMIT: u64 = 2;
        const WRITE: u64 = 1;
        let path = format!("{CONTENT}/Write");
        let mut c = self.call(&path, &[(STORE_HEADER, store)])?;
        let io = |e: io::Error| failed("cache", e);
        let reference = format!("ref-{digest}");
        let mut chunks: Vec<&[u8]> = data.chunks(1 << 20).collect();
        if chunks.is_empty() {
            chunks.push(&[]);
        }
        let mut offset = 0;
        for (i, chunk) in chunks.iter().enumerate() {
            let last = i + 1 == chunks.len();
            let mut r = Writer::new();
            r.uint(1, if last { COMMIT } else { WRITE })
                .string(2, &reference)
                .uint(3, data.len() as u64)
                .string(4, digest)
                .uint(5, offset)
                .bytes(6, chunk);
            c.send(&r.0).map_err(io)?;
            if c.recv().map_err(io)?.is_none() {
                break;
            }
            offset += chunk.len() as u64;
        }
        // A server that committed may have ended the call already.
        let _ = c.close_send();
        while c.recv().is_ok_and(|m| m.is_some()) {}
        match c.status() {
            Err(e) if e.contains("already exists") => Ok(()),
            other => other,
        }
    }

    /// A named pipe that reaches the client's SSH agent `id`, for as long as the guard lives;
    /// `None` when the client forwards none of that name.
    pub fn forward_ssh(self: &Arc<Session>, id: &str) -> Option<Forwarded> {
        const CHECK: &str = "/moby.sshforward.v1.SSH/CheckAgent";
        const PATH: &str = "/moby.sshforward.v1.SSH/ForwardAgent";
        if !self.serves(PATH) {
            return None;
        }
        let mut r = Writer::new();
        r.string(1, id);
        self.unary(CHECK, &[], &r).ok()?;
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let pipe = format!(
            r"\\.\pipe\elfo-ssh-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let at = format!("npipe://{}", pipe.replace('\\', "/"));
        let mut listener = Listener::open(&at).ok()?;
        let over = Arc::new(AtomicBool::new(false));
        let (session, ended, id) = (self.clone(), over.clone(), id.to_string());
        std::thread::spawn(move || {
            while let Ok(inside) = listener.accept() {
                if ended.load(Ordering::Relaxed) {
                    break;
                }
                let (session, id) = (session.clone(), id.clone());
                std::thread::spawn(move || {
                    let Ok(call) = session.call(PATH, &[("buildkit.ssh.id", &id)]) else {
                        return;
                    };
                    carry(call, inside);
                });
            }
        });
        Some(Forwarded { pipe, over })
    }

    /// Copies a folder of the client (`context`, `dockerfile`, a named one) under `to`.
    pub fn receive_folder(
        &self,
        name: &str,
        patterns: &[(&str, &str)],
        to: &Path,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<u64, String> {
        const PATH: &str = "/moby.filesync.v1.FileSync/DiffCopy";
        let mut metadata = vec![("dir-name", name)];
        metadata.extend_from_slice(patterns);
        let mut c = self.call(PATH, &metadata)?;
        std::fs::create_dir_all(to).map_err(|e| failed("context", e))?;
        // What the client lists, and which of it has content to ask for.
        let mut entries: Vec<(PathBuf, bool)> = Vec::new();
        let mut listed = false;
        let mut waiting = HashSet::new();
        let mut open: std::collections::HashMap<u64, std::fs::File> = Default::default();
        let mut total = 0u64;
        loop {
            if cancelled() {
                return Err("canceled".into());
            }
            let Some(m) = c.recv().map_err(|e| failed(name, e))? else {
                c.status()?;
                return Err(format!("{name}: the transfer ended early"));
            };
            match proto::uint(&m, 1) {
                STAT => {
                    let stat = proto::bytes(&m, 2);
                    if stat.is_empty() {
                        listed = true;
                    } else {
                        let rel = proto::string(stat, 1).replace('\\', "/");
                        let mode = proto::uint(stat, 2);
                        let at = crate::files::host_join(to, &rel)?;
                        let id = entries.len() as u64;
                        let file = mode & (GO_DIR | GO_LINK) == 0;
                        if mode & GO_DIR != 0 {
                            std::fs::create_dir_all(&at).map_err(|e| failed(&rel, e))?;
                        } else {
                            if let Some(parent) = at.parent() {
                                std::fs::create_dir_all(parent).map_err(|e| failed(&rel, e))?;
                            }
                            if mode & GO_LINK != 0 {
                                crate::files::disk::create_link(&at, &proto::string(stat, 7), to)
                                    .map_err(|e| failed(&rel, e))?;
                            }
                        }
                        entries.push((at, file));
                        if file {
                            waiting.insert(id);
                            c.send(&packet(REQ, id, &[]).0)
                                .map_err(|e| failed(name, e))?;
                        }
                    }
                }
                DATA => {
                    let id = proto::uint(&m, 3);
                    let data = proto::bytes(&m, 4);
                    let Some((at, true)) = entries.get(id as usize) else {
                        return Err(format!("{name}: data for an unknown file"));
                    };
                    let file = match open.entry(id) {
                        std::collections::hash_map::Entry::Occupied(f) => f.into_mut(),
                        std::collections::hash_map::Entry::Vacant(v) => v.insert(
                            std::fs::File::create(at)
                                .map_err(|e| failed(&at.to_string_lossy(), e))?,
                        ),
                    };
                    if data.is_empty() {
                        open.remove(&id);
                        waiting.remove(&id);
                    } else {
                        total += data.len() as u64;
                        file.write_all(data)
                            .map_err(|e| failed(&at.to_string_lossy(), e))?;
                    }
                }
                FIN => break,
                ERR => return Err(failed(name, String::from_utf8_lossy(proto::bytes(&m, 4)))),
                _ => {}
            }
            if listed && waiting.is_empty() {
                listed = false;
                c.send(&packet(FIN, 0, &[]).0)
                    .map_err(|e| failed(name, e))?;
            }
        }
        let _ = c.close_send();
        while c.recv().is_ok_and(|m| m.is_some()) {}
        Ok(total)
    }

    /// Sends the files of `from` to the client (`--output type=local`).
    pub fn send_folder(
        &self,
        from: &[crate::image::Node],
        metadata: &[(&str, &str)],
    ) -> Result<(), String> {
        const PATH: &str = "/moby.filesync.v1.FileSend/DiffCopy";
        let mut c = self.call(PATH, metadata)?;
        let io = |e: io::Error| failed("output", e);
        let from = walk_order(from);
        for n in &from {
            let kind = n.mode & crate::files::S_IFMT;
            let mut mode = u64::from(n.mode & 0o777);
            let mut stat = Writer::new();
            stat.string(1, &n.path[1..]);
            match kind {
                crate::files::S_IFDIR => mode |= GO_DIR,
                crate::files::S_IFLNK => {
                    mode |= GO_LINK;
                    stat.string(7, &String::from_utf8_lossy(&n.data));
                }
                _ => {
                    stat.uint(5, n.data.len() as u64);
                }
            }
            stat.uint(2, mode)
                .uint(3, u64::from(n.uid))
                .uint(4, u64::from(n.gid));
            let mut p = Writer::new();
            p.uint(1, STAT).message(2, &stat);
            c.send(&p.0).map_err(io)?;
        }
        c.send(&packet(STAT, 0, &[]).0).map_err(io)?;
        loop {
            let Some(m) = c.recv().map_err(io)? else {
                return c.status();
            };
            match proto::uint(&m, 1) {
                REQ => {
                    let id = proto::uint(&m, 3);
                    let n = from.get(id as usize).ok_or("output: unknown file asked")?;
                    for chunk in n.data.chunks(32 << 10) {
                        c.send(&packet(DATA, id, chunk).0).map_err(io)?;
                    }
                    c.send(&packet(DATA, id, &[]).0).map_err(io)?;
                }
                FIN => {
                    c.send(&packet(FIN, 0, &[]).0).map_err(io)?;
                    c.close_send().map_err(io)?;
                    while c.recv().is_ok_and(|m| m.is_some()) {}
                    return c.status();
                }
                ERR => {
                    return Err(failed(
                        "output",
                        String::from_utf8_lossy(proto::bytes(&m, 4)),
                    ));
                }
                _ => {}
            }
        }
    }

    /// Sends one stream of bytes to the client (`--output type=tar`, `oci`, `docker`).
    pub fn send_stream(&self, mut data: &[u8], metadata: &[(&str, &str)]) -> Result<(), String> {
        const PATH: &str = "/moby.filesync.v1.FileSend/DiffCopy";
        let mut c = self.call(PATH, metadata)?;
        let io = |e: io::Error| failed("output", e);
        while !data.is_empty() {
            let (chunk, rest) = data.split_at(data.len().min(32 << 10));
            let mut m = Writer::new();
            m.bytes(1, chunk);
            c.send(&m.0).map_err(io)?;
            data = rest;
        }
        c.close_send().map_err(io)?;
        while c.recv().is_ok_and(|m| m.is_some()) {}
        c.status()
    }

    /// The context given as `-` to the client: a tar it uploads.
    pub fn upload(&self, path: &str) -> Result<Vec<u8>, String> {
        let mut c = self.call(
            "/moby.upload.v1.Upload/Pull",
            &[("urlpath", path), ("urlhost", "buildkit-session")],
        )?;
        c.close_send().map_err(|e| failed("upload", e))?;
        let mut all = Vec::new();
        while let Some(m) = c.recv().map_err(|e| failed("upload", e))? {
            all.extend_from_slice(proto::bytes(&m, 1));
        }
        c.status()?;
        Ok(all)
    }
}
