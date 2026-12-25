//! Optional debug log, enabled with `LOADER_TRACE=1`. With `LOADER_TRACE=calls` there is no log:
//! each process says at its end how many times it made each system call, how long they took, and
//! how many requests went to the broker.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

static ENABLED: AtomicBool = AtomicBool::new(false);

/// `LOADER_TRACE=calls`: only the totals.
static COUNTING: AtomicBool = AtomicBool::new(false);

/// Turns on what the value of `LOADER_TRACE` asks for.
pub fn enable(how: &std::ffi::OsStr) {
    let what = if how == "calls" { &COUNTING } else { &ENABLED };
    what.store(true, Ordering::Relaxed);
}

/// How many, and the nanoseconds they took.
struct Total(AtomicU64, AtomicU64);

/// By system call number; the last one takes every number past the table.
static CALLS: [Total; 512] = [const { Total(AtomicU64::new(0), AtomicU64::new(0)) }; 512];
/// By operation of the broker's protocol.
static REQUESTS: [Total; 64] = [const { Total(AtomicU64::new(0), AtomicU64::new(0)) }; 64];

/// When something started, if it is being counted.
#[inline]
pub fn start() -> Option<Instant> {
    COUNTING.load(Ordering::Relaxed).then(Instant::now)
}

fn count(totals: &[Total], n: usize, since: Option<Instant>) {
    if let Some(since) = since {
        let total = &totals[n.min(totals.len() - 1)];
        total.0.fetch_add(1, Ordering::Relaxed);
        total
            .1
            .fetch_add(since.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
}

pub fn call_done(nr: u64, since: Option<Instant>) {
    count(&CALLS, nr as usize, since);
}

pub fn request_done(op: u8, since: Option<Instant>) {
    count(&REQUESTS, op.into(), since);
}

/// A forked process starts from nothing.
pub fn in_child() {
    for total in CALLS.iter().chain(&REQUESTS) {
        total.0.store(0, Ordering::Relaxed);
        total.1.store(0, Ordering::Relaxed);
    }
}

/// The totals of this process, the longest first.
pub fn tell_calls() {
    if !COUNTING.load(Ordering::Relaxed) {
        return;
    }
    let mut text = String::new();
    for (what, totals) in [("syscall", &CALLS[..]), ("broker request", &REQUESTS[..])] {
        let mut rows: Vec<(usize, u64, u64)> = totals
            .iter()
            .enumerate()
            .map(|(n, t)| (n, t.0.load(Ordering::Relaxed), t.1.load(Ordering::Relaxed)))
            .filter(|row| row.1 != 0)
            .collect();
        rows.sort_by_key(|row| std::cmp::Reverse(row.2));
        for (n, times, spent) in rows {
            text += &format!(
                "[calls] {} {what} {n}: {times} times, {:.3} ms, {:.1} us each\n",
                std::process::id(),
                spent as f64 / 1e6,
                spent as f64 / 1e3 / times as f64
            );
        }
    }
    print(&text);
}

#[inline]
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Milliseconds of the hour, the same clock in every process.
pub fn now() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!("{:04}.{:03}", t.as_secs() % 3600, t.subsec_millis())
}

/// One write per line: the processes of a container share the output.
pub fn print(line: &str) {
    use std::io::Write;
    let _ = std::io::stderr().write_all(line.as_bytes());
}

/// Prints only when tracing is on; the arguments are not formatted otherwise.
#[macro_export]
macro_rules! trace {
    ($($arg:tt)*) => {
        if $crate::trace::enabled() {
            $crate::trace::print(&format!("[trace] {} {}\n", $crate::trace::now(), format_args!($($arg)*)));
        }
    };
}
