//! Optional debug log, enabled with `LOADER_TRACE=1`.

use std::sync::atomic::{AtomicBool, Ordering};

static ENABLED: AtomicBool = AtomicBool::new(false);

pub fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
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
