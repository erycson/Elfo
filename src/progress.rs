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
