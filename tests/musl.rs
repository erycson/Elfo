//! Linux programs linked with static musl (stdio, getenv, TLS via fs:).

mod common;
use common::{describe, fixture, run_loader};

#[test]
fn hello_musl_prints_and_exits_with_zero() {
    let out = run_loader(&fixture("musl/hello"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Hello from musl static!\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn fs_0_read_returns_self_pointer() {
    let out = run_loader(&fixture("musl/fs"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "fs0 ok\nforms ok\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn args_and_environment_reach_musl() {
    let out = run_loader(
        &fixture("musl/args"),
        &["x", "y"],
        &[("LOADER_TEST_VAR", "value-42")],
    );
    let expected = "argc=3\nargv[1]=x\nargv[2]=y\nenv=value-42\n";
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(2), "{}", describe(&out));
}

#[test]
fn constants_among_the_code_are_not_patched() {
    // Also where `fs:` accesses are patched to be emulated.
    let ways: [&[(&str, &str)]; 3] = [&[], &[("ELFO_NO_FSGSBASE", "1")], &[("ELFO_NO_TRAMP", "1")]];
    for env in ways {
        let out = run_loader(&fixture("musl/constants"), &[], env);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "0 of 310 constants changed\ncalls 1, jumps 1, signals 1, generated 1\n",
            "{env:?}: {}",
            describe(&out)
        );
        assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    }
}

/// Go's health checks dial the address the server listens on, `[::]:port` as it prints it.
#[test]
fn the_unspecified_address_reaches_the_loopback() {
    let out = run_loader(&fixture("musl/loopany"), &[], &[]);
    let expected = "\
tcp 0.0.0.0: peer 127.0.0.1 local 127.0.0.1 accepted from ::ffff:127.0.0.1
tcp ::: peer ::1 local ::1 accepted from ::1
tcp ::ffff:0.0.0.0: peer ::ffff:127.0.0.1 local ::ffff:127.0.0.1 accepted from ::ffff:127.0.0.1
tcp 127.0.0.1: peer 127.0.0.1 local 127.0.0.1 accepted from ::ffff:127.0.0.1
tcp ::1: peer ::1 local ::1 accepted from ::1
tcp 0.0.0.0: peer 127.0.0.1 local 127.0.0.1 accepted from 127.0.0.1
tcp ::: refused
udp 0.0.0.0: got x from ::ffff:127.0.0.1
udp ::: got x from ::1
";
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

/// Linux puts the strings of the arguments and of the environment one after the other. libuv
/// takes that stretch for the title of the process, as npm does at its start.
#[test]
fn a_title_over_the_arguments_leaves_the_environment() {
    let env = [("GONE", "1"), ("KEPT", "a b"), ("LAST", "z")];
    let out = run_loader(&fixture("musl/environ"), &["stretch", "x"], &env);
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    let (before, after) = text.split_once("after:\n").expect("two lists");
    for (k, v) in env {
        let line = format!("{k}={v}");
        assert!(before.lines().any(|l| l == line), "{line}: {text}");
        assert_eq!(after.lines().any(|l| l == line), k != "GONE", "{text}");
    }
    let path: Vec<_> = after.lines().filter(|l| l.starts_with("PATH=")).collect();
    assert_eq!(path, ["PATH=/of/the/script:/bin"], "{text}");
}

#[test]
fn nothing_can_be_touched_next_to_the_stack() {
    let out = run_loader(&fixture("musl/environ"), &["around"], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "below 0 above 0 far 0\n",
        "{}",
        describe(&out)
    );
    let out = run_loader(
        &fixture("musl/environ"),
        &["past"],
        &[("LOADER_TRACE", "1")],
    );
    assert_eq!(out.status.code(), Some(139), "{}", describe(&out));
    // Only the trace says where it died.
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let line = err.lines().find(|l| l.contains("dies of signal 11"));
    let line = line.unwrap_or_else(|| panic!("{}", describe(&out)));
    assert!(line.starts_with("[trace] "), "{line}");
    assert!(line.contains(" the first process, "), "{line}");
    assert!(line.contains(" at rip 0x"), "{line}");
    assert!(line.ends_with(": nothing mapped"), "{line}");
}

#[test]
fn processes_that_accept_on_one_listener_do_not_break_each_other() {
    let out = run_loader(&fixture("musl/herd"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "unanswered 0, died 0\n",
        "{}",
        describe(&out)
    );
}
