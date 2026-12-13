//! Signals: siginfo/ucontext, faults, timers, interruption and signals between processes.

mod common;

use common::{describe, fixture, run_loader};

const OUTPUT: &str = "faults ok\nsiginfo ok\nclocks ok\navx ok\ndescriptor ok\nwaits ok\nthreads ok\nprocesses ok\nsignals: all good\n";

fn signals(env: &[(&str, &str)]) {
    let out = run_loader(&fixture("musl/signals"), &[], env);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        OUTPUT,
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn with_trampolines() {
    signals(&[]);
}

#[test]
fn without_trampolines() {
    signals(&[("ELFO_NO_TRAMP", "1")]);
}

#[test]
fn parent_death_signal_and_sync_file_range() {
    let out = run_loader(&fixture("musl/pdeath"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "asked 10 got 10\nsync 0 0 -1\n",
        "{}",
        common::describe(&out)
    );
}
