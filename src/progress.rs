//! What a build tells the BuildKit service that runs it: its steps, their output and how they
//! ended, one JSON line each on stdout. Nothing is written unless `ELFO_BUILD_EVENTS` is set.

use serde_json::json;
use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

pub const VAR: &str = "ELFO_BUILD_EVENTS";

static NEXT: AtomicU32 = AtomicU32::new(1);
static CURRENT: AtomicU32 = AtomicU32::new(0);

pub fn enabled() -> bool {
    std::env::var_os(VAR).is_some()
}

pub fn emit(v: &serde_json::Value) {
    if enabled() {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{v}");
        let _ = out.flush();
    }
}

/// A step begins; the previous one has ended well.
pub fn start(name: &str) {
    done(None);
    let id = NEXT.fetch_add(1, Relaxed);
    CURRENT.store(id, Relaxed);
    emit(&json!({"v": id, "name": name}));
}

/// Ends the step that is open, if any.
pub fn done(error: Option<&str>) {
    let id = CURRENT.swap(0, Relaxed);
    if id != 0 {
        emit(&json!({"v": id, "done": true, "error": error}));
    }
}

/// The open step took its result from the cache.
pub fn cached() {
    emit(&json!({"v": CURRENT.load(Relaxed), "cached": true}));
}

/// Output of the open step (1 stdout, 2 stderr).
pub fn log(stream: u8, data: &[u8]) {
    emit(&json!({"v": CURRENT.load(Relaxed), "s": stream, "log": crate::registry::base64(data)}));
}

/// The name of the Dockerfile of this build, as an error shows it.
static DOCKERFILE: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

pub fn dockerfile(path: &str) {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let name = if name == "-" { "Dockerfile" } else { name };
    *DOCKERFILE.lock().expect("name") = name.to_string();
}

/// The lines `start..=end` (from 1) of `text` with those around them, as BuildKit marks them.
pub fn excerpt(text: &str, start: usize, end: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut s = String::from("--------------------\n");
    for n in start.saturating_sub(3).max(1)..=(end + 2).min(lines.len()) {
        let mark = if n >= start && n <= end { ">>>" } else { "   " };
        s.push_str(&format!("{n:>4} | {mark} {}\n", lines[n - 1]));
    }
    s.push_str("--------------------\n");
    s
}

/// Where in a Dockerfile the build failed: shown, or told to the service that runs the build.
/// `file` is the one a definition names; without it, the build's own.
pub fn failed_at(file: Option<&str>, text: &str, start: usize, end: usize) {
    let own = || DOCKERFILE.lock().expect("name").clone();
    let file = file.map_or_else(own, str::to_string);
    if enabled() {
        let data = crate::registry::base64(text.as_bytes());
        emit(&json!({"source": {"file": file, "data": data, "start": start, "end": end}}));
    } else {
        eprint!("{file}:{start}\n{}", excerpt(text, start, end));
    }
}
