//! Sockets: socketpair, TCP, UDP and AF_UNIX, with fork.

mod common;
use common::{describe, fixture, run_loader};

fn network(name: &str, extra: &[(&str, &str)]) {
    // Own root: AF_UNIX creates nodes in /tmp.
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-{name}-{}", std::process::id()));
    std::fs::create_dir_all(root.join("tmp")).expect("create the root");
    let program = root.join("network");
    std::fs::copy(fixture("musl/network"), &program).expect("copy the program");
    let mut env = vec![("ELFO_ROOT", root.to_str().expect("path in UTF-8"))];
    env.extend_from_slice(extra);
    let out = run_loader(&program, &[], &env);
    std::fs::remove_dir_all(&root).expect("clean up the root");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "network: all good\n",
        "{}",
        describe(&out)
    );
}

#[test]
fn with_trampolines() {
    network("network-tramp", &[]);
}

#[test]
fn without_trampolines() {
    network("network-veh", &[("ELFO_NO_TRAMP", "1")]);
}

#[test]
fn with_tmpfs_in_ram() {
    network("network-ram", &[("ELFO_TMPFS", "/tmp")]);
}

/// TCP round trip over loopback between two threads (step 13 measurement). The test only checks
/// that the loop finishes and stays within a generous ceiling; the numbers are in `git show ea5afb4:DEGRAUS.md`.
#[test]
fn pingpong_tcp_within_ceiling() {
    let out = run_loader(&fixture("musl/pingpong"), &[], &[]);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "{}", describe(&out));
    let us: f64 = text
        .split(", ")
        .nth(1)
        .and_then(|s| s.split(' ').next())
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("unexpected output: {text}"));
    assert!(us < 200.0, "round trip of {us} us: {text}");
}

/// TCP over loopback answers as on Linux; `loopback.out` is what Linux prints.
#[test]
fn tcp_over_loopback_as_on_linux() {
    let out = run_loader(&fixture("musl/loopback"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        include_str!("../fixtures/musl/loopback.out").replace("\r\n", "\n"),
        "{}",
        describe(&out)
    );
}

#[test]
fn nonblocking_connect_in_child() {
    let out = run_loader(&fixture("musl/connect_child"), &[], &[]);
    let output = String::from_utf8_lossy(&out.stdout);
    assert!(output.ends_with("end 0\n"), "{output}\n{}", describe(&out));
}
