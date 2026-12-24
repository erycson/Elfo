//! The memory the processes of a container share does not run out with the processes it had, and
//! running out of it is an error of the call, not the end of the container.

mod common;

use common::{describe, fixture};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

/// Longer than any of these takes: what goes wrong here is a container that never ends.
const DEADLINE: Duration = Duration::from_secs(180);

fn run(name: &str, args: &[&str], more: &[(&str, &str)]) -> Output {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-forkmany-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .arg(fixture("musl/forkmany"))
        .args(args)
        .env("ELFO_ROOT", &root)
        .env("ELFO_TMPFS", "/tmp")
        .env("ELFO_SANDBOX", "0")
        .envs(more.iter().copied())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id().to_string();
    let (tell, ended) = std::sync::mpsc::channel::<()>();
    let watch = std::thread::spawn(move || {
        if ended.recv_timeout(DEADLINE) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            let kill = ["/F", "/T", "/PID", &pid];
            let _ = Command::new("taskkill").args(kill).output();
        }
    });
    let out = child.wait_with_output().unwrap();
    drop(tell);
    watch.join().unwrap();
    std::fs::remove_dir_all(&root).ok();
    out
}

/// 600 processes one after the other over 300 files, half of them killed: with one entry for
/// each of them in each file, the lists alone would take over 2 MB.
#[test]
fn processes_that_ended_take_no_memory() {
    let out = run(
        "forks",
        &["forks", "/tmp", "600"],
        &[("ELFO_COMMON_KB", "1024")],
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(text, "forks ok\n", "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

/// Files and processes until there is no room for one more: the guest gets the error, and all
/// works again once it gives the room back.
#[test]
fn without_room_the_call_fails() {
    let out = run("full", &["full", "/tmp"], &[("ELFO_COMMON_KB", "1024")]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(text, "full ok\n", "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

/// A process that dies inside `fork`, with the lock of the common memory and its other threads
/// stopped, is one that aborted: the lock goes to the others, and the container goes on.
#[test]
fn a_process_that_dies_with_the_lock_does_not_stop_the_others() {
    let out = run("death", &["death", "/tmp"], &[("ELFO_DIE_IN_FORK", "1")]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(text, "ended by 6\ndeath ok\n", "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains("told to die in fork"), "{error}");
}
