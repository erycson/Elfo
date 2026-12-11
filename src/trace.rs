//! Log opcional de depuração, ativado com `LOADER_TRACE=1`.

use std::sync::atomic::{AtomicBool, Ordering};

static ENABLED: AtomicBool = AtomicBool::new(false);

pub fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
}

#[inline]
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Imprime só quando o trace está ligado; os argumentos não são formatados caso contrário.
#[macro_export]
macro_rules! trace {
    ($($arg:tt)*) => {
        if $crate::trace::enabled() {
            eprintln!("[trace] {}", format_args!($($arg)*));
        }
    };
}
