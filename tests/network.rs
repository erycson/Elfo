//! Sockets: socketpair, TCP, UDP and AF_UNIX, with fork.

mod common;
use common::{InTime, describe, fixture, run_loader};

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

/// The AF_UNIX twin of a listener leaves no file: not when a forked server ends, not when it is
/// killed.
#[test]
fn twin_of_a_listener_leaves_no_file() {
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};
    let serve = |how: &str| -> (Child, std::path::PathBuf) {
        let mut server = Command::new(env!("CARGO_BIN_EXE_elfo"))
            .arg(fixture("musl/loopback"))
            .arg(how)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn_in_time()
            .expect("start the server");
        let mut port = String::new();
        BufReader::new(server.stdout.take().expect("piped"))
            .read_line(&mut port)
            .expect("the port");
        let file = std::env::temp_dir()
            .join("elfo-unix")
            .join(format!("t{}-4", port.trim()));
        (server, file)
    };
    // `exists` would open the reparse point of a socket and fail.
    let there = |file: &std::path::Path| std::fs::symlink_metadata(file).is_ok();
    let gone = |file: &std::path::Path| {
        let start = Instant::now();
        while there(file) && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        !there(file)
    };

    let (mut server, file) = serve("fork");
    assert!(there(&file), "the child holds the listener: {file:?}");
    drop(server.stdin.take());
    server.wait().expect("the server ends");
    assert!(gone(&file), "left after the server ended: {file:?}");

    let (mut server, file) = serve("stay");
    assert!(there(&file), "no twin: {file:?}");
    server.kill().expect("kill the server");
    server.wait().expect("the server ends");
    assert!(gone(&file), "left after the server was killed: {file:?}");
}

#[test]
fn nonblocking_connect_in_child() {
    let out = run_loader(&fixture("musl/connect_child"), &[], &[]);
    let output = String::from_utf8_lossy(&out.stdout);
    assert!(output.ends_with("end 0\n"), "{output}\n{}", describe(&out));
}
