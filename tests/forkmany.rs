//! The memory the processes of a container share does not run out with the processes it had, and
//! running out of it is an error of the call, not the end of the container.

mod common;

use common::{describe, fixture, run_loader};
use std::process::Output;

fn run(name: &str, args: &[&str], more: &[(&str, &str)]) -> Output {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-forkmany-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let mut env = vec![
        ("ELFO_ROOT", root.to_str().unwrap()),
        ("ELFO_TMPFS", "/tmp"),
        ("ELFO_SANDBOX", "0"),
    ];
    env.extend(more);
    let out = run_loader(&fixture("musl/forkmany"), args, &env);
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
