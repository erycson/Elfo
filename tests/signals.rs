//! Signals: siginfo/ucontext, faults, timers, interruption and signals between processes.

mod common;

use common::{describe, fixture, run_loader};

const OUTPUT: &str = "faults ok\nsiginfo ok\nclocks ok\navx ok\ndescriptor ok\nwaits ok\nrestarts ok\nthreads ok\nprocesses ok\nsignals: all good\n";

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

/// What `setpriv` and `gosu` do to leave root: the same answers as Linux.
#[test]
fn keepcaps_across_setresuid() {
    let out = run_loader(&fixture("musl/keepcaps"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "keep 0 bits 16 uid 0 eff 0 prm 1\ngid -1 then 0 groups 0 ambient 0 uid 999\n",
        "{}",
        describe(&out)
    );
}

/// A non-blocking AF_UNIX stream that fills up gives EAGAIN, never a broken pipe.
#[test]
fn unix_stream_keeps_flowing_when_full() {
    let out = run_loader(&fixture("musl/unixflow"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "got 4194304 bad -1 status 0\n",
        "{}",
        describe(&out)
    );
}

/// epoll, poll and select over several sockets: the same answers as Linux.
#[test]
fn readiness_of_many_sockets() {
    let out = run_loader(&fixture("musl/manysock"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "idle 0:\nwritten 3: 1=1 5=1 6=1\nagain 2: 1=1 6=1\nclosed 1: 3=11\n\
         connect 1: 8=1\noutput 1: 2=4\npoll 2: 5=1 7=1\nselect 2: 5 7\n",
        "{}",
        describe(&out)
    );
}

/// Little CPU and a timer firing: a local connect is not cut by it, and a forked child that
/// waits on a socket keeps its stack.
#[test]
fn unix_connect_under_signals_and_fork() {
    let root = concat!(env!("CARGO_TARGET_TMPDIR"), "/unixintr");
    std::fs::create_dir_all(root).unwrap();
    let env = [("ELFO_LIMIT_CPU_RATE", "50"), ("ELFO_ROOT", root)];
    let out = run_loader(&fixture("musl/unixintr"), &[], &env);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "bad=0\neintr=0\n",
        "{}",
        describe(&out)
    );
}
