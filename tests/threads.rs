//! Threads: clone, futex, sinais por thread, pipes entre threads, fork e execve.

mod common;
use common::{describe, fixture, run_loader};

fn threads(extra: &[(&str, &str)]) {
    let out = run_loader(&fixture("musl/threads"), &[], extra);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "mutex ok\ncond ok\ndestacadas ok\nprazo ok\npipe ok\ntgkill ok\nfork ok\nexecve ok\nfim ok\n",
        "{}",
        describe(&out)
    );
}

#[test]
fn with_trampolines() {
    threads(&[]);
}

#[test]
fn without_trampolines() {
    threads(&[("ELFO_NO_TRAMP", "1")]);
}
