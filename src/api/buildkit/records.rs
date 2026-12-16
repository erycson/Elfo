//! What the builder keeps between builds: its cache (`Control/DiskUsage` and `Control/Prune`) and
//! the history of builds (`docker buildx history`), a record and its progress per build in
//! `ELFO_HOME\buildhistory`.

use super::super::grpc::Call;
use super::super::proto::{self, Writer};
use crate::build_cache;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

/// BuildKit's default: the last builds only.
const KEPT: usize = 50;

/// A `UsageRecord` for an entry of the build cache.
fn usage(path: &std::path::Path, size: u64, used: SystemTime) -> Writer {
    let (id, kind, description) = build_cache::record(path);
    let mut r = Writer::new();
    r.string(1, &id)
        .uint(4, size)
        .time(6, used)
        .time(7, used)
        .uint(8, 1)
        .string(9, description)
        .string(10, kind);
    r
}

fn filters(request: &[u8], field: u32) -> Vec<String> {
    proto::all(request, field)
        .map(|f| String::from_utf8_lossy(f).into_owned())
        .collect()
}

/// `Control/DiskUsage`.
pub fn disk_usage(mut call: Call, request: &[u8]) -> io::Result<()> {
    let filters = filters(request, 1);
    let mut response = Writer::new();
    for (path, size, used) in build_cache::entries() {
        if build_cache::matches(&path, &filters) {
            response.message(1, &usage(&path, size, used));
        }
    }
    call.send(&response.0)?;
    call.end(0, "")
}

/// `Control/Prune`: removes, and sends what went.
pub fn prune(mut call: Call, request: &[u8]) -> io::Result<()> {
    let idle = Duration::from_nanos(proto::uint(request, 3));
    // What may stay: up to `maxUsedSpace`, and never less than `reservedSpace`.
    let keep = proto::uint(request, 4).max(proto::uint(request, 5));
    let before = build_cache::entries();
    build_cache::prune_matching(idle, keep, &filters(request, 1));
    for (path, size, used) in before {
        if !path.exists() {
            call.send(&usage(&path, size, used).0)?;
        }
    }
    call.end(0, "")
}

fn folder() -> PathBuf {
    crate::store::home().join("buildhistory")
}

/// The files of a build: its record and its progress. The ref names them, so it must be a name.
fn files(id: &str) -> Option<(PathBuf, PathBuf)> {
    let safe = !id.is_empty()
        && id.len() <= 100
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    safe.then(|| {
        (
            folder().join(format!("{id}.record")),
            folder().join(format!("{id}.status")),
        )
    })
}

/// A build as the history shows it.
pub struct Record<'a> {
    pub id: &'a str,
    /// The `SolveRequest`.
    pub request: &'a [u8],
    pub started: SystemTime,
    /// `None` while it runs.
    pub finished: Option<Result<(), String>>,
    /// The `StatusResponse` messages so far.
    pub status: &'a [Vec<u8>],
}

/// The distinct steps in the progress, and how many of them were cached.
fn steps(status: &[Vec<u8>]) -> (u64, u64) {
    let mut all = std::collections::BTreeMap::new();
    for message in status {
        for vertex in proto::all(message, 1) {
            let cached = all.entry(proto::string(vertex, 1)).or_insert(false);
            *cached |= proto::uint(vertex, 4) != 0;
        }
    }
    let cached = all.values().filter(|c| **c).count();
    (all.len() as u64, cached as u64)
}

/// Writes the record of a build; history never fails a build.
pub fn keep(build: &Record) {
    // `Internal`: the client's own probes, which the history leaves out.
    if proto::uint(build.request, 11) != 0 {
        return;
    }
    let Some((record, status)) = files(build.id) else {
        return;
    };
    let (total, cached) = steps(build.status);
    let mut r = Writer::new();
    r.string(1, build.id)
        .string(2, &proto::string(build.request, 6));
    for attr in proto::all(build.request, 7) {
        r.item(3, attr);
    }
    for exporter in proto::all(build.request, 13) {
        r.item(4, exporter);
    }
    if let Some(Err(e)) = &build.finished {
        let mut error = Writer::new();
        // `google.rpc.Status`, code `UNKNOWN`.
        error.uint(1, 2).string(2, e);
        r.message(5, &error);
    }
    r.time(6, build.started);
    if build.finished.is_some() {
        r.time(7, SystemTime::now()).uint(17, total);
    }
    r.uint(15, cached).uint(16, total);
    let mut progress = Vec::new();
    for message in build.status {
        progress.extend_from_slice(&(message.len() as u32).to_le_bytes());
        progress.extend_from_slice(message);
    }
    let _ = std::fs::create_dir_all(folder());
    let _ = std::fs::write(record, r.0);
    let _ = std::fs::write(status, progress);
    trim();
}

/// The records, the oldest first.
fn records() -> Vec<(SystemTime, PathBuf)> {
    let Ok(list) = std::fs::read_dir(folder()) else {
        return Vec::new();
    };
    let mut all: Vec<(SystemTime, PathBuf)> = list
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "record"))
        .filter_map(|p| Some((p.metadata().ok()?.modified().ok()?, p)))
        .collect();
    all.sort();
    all
}

fn remove(record: &std::path::Path) {
    let _ = std::fs::remove_file(record);
    let _ = std::fs::remove_file(record.with_extension("status"));
}

fn trim() {
    let all = records();
    for (_, old) in all.iter().take(all.len().saturating_sub(KEPT)) {
        remove(old);
    }
}

/// The progress of a build of the history, when `id` names one.
pub fn progress(id: &str) -> Option<Vec<Vec<u8>>> {
    let data = std::fs::read(files(id)?.1).ok()?;
    let mut rest = data.as_slice();
    let mut out = Vec::new();
    while let Some((length, after)) = rest.split_first_chunk::<4>() {
        let (message, after) = after.split_at_checked(u32::from_le_bytes(*length) as usize)?;
        out.push(message.to_vec());
        rest = after;
    }
    Some(out)
}

/// `Control/ListenBuildHistory`: the builds kept, and no more.
pub fn listen(mut call: Call, request: &[u8]) -> io::Result<()> {
    let active_only = proto::uint(request, 1) != 0;
    let wanted = proto::string(request, 2);
    for (_, path) in records() {
        let Ok(record) = std::fs::read(&path) else {
            continue;
        };
        let running = proto::bytes(&record, 7).is_empty();
        if (active_only && !running) || (!wanted.is_empty() && proto::string(&record, 1) != wanted)
        {
            continue;
        }
        let mut event = Writer::new();
        // `STARTED` = 0, `COMPLETE` = 1.
        event.uint(1, u64::from(!running)).item(2, &record);
        call.send(&event.0)?;
    }
    call.end(0, "")
}

/// `Control/UpdateBuildHistory`: `history rm`.
pub fn update(mut call: Call, request: &[u8]) -> io::Result<()> {
    if proto::uint(request, 3) != 0
        && let Some((record, _)) = files(&proto::string(request, 1))
    {
        remove(&record);
    }
    call.send(&[])?;
    call.end(0, "")
}
