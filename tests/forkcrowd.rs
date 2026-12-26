//! Many processes of a container that fork at once: they do not wait for each other, and what
//! other processes hand to them meanwhile reaches the children too.

mod common;

use common::{InTime, describe, fixture};
use std::process::{Command, Output, Stdio};

fn run(args: &[&str]) -> Output {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "elfo-forkcrowd-{}-{}",
        std::process::id(),
        args[0]
    ));
    std::fs::create_dir_all(&root).expect("create the folder");
    let out = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .arg(fixture("musl/forkcrowd"))
        .args(args)
        .env("ELFO_ROOT", &root)
        .env("ELFO_TMPFS", "/tmp")
        .env("ELFO_SANDBOX", "0")
        .stdin(Stdio::null())
        .output_in_time()
        .expect("run");
    std::fs::remove_dir_all(&root).ok();
    out
}

#[test]
fn a_child_has_the_descriptors_sent_while_it_was_made() {
    // It is in the first messages, while the forkers themselves are made.
    for _ in 0..12 {
        let out = run(&["pass", "6", "3", "100"]);
        assert!(out.status.success(), "{}", describe(&out));
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "sent 100 taken 100 wrong 0 failed 0\n",
            "{}",
            describe(&out)
        );
    }
}

/// One at a time, eight processes make as many forks in a second as one does (1.2 times).
#[test]
fn processes_fork_at_the_same_time() {
    if std::thread::available_parallelism().map_or(1, usize::from) < 12 {
        eprintln!("skipped: it needs processors for all of them");
        return;
    }
    let speed = |processes: &str, loops: &str| -> f64 {
        let out = run(&["speed", processes, loops]);
        assert!(out.status.success(), "{}", describe(&out));
        let text = String::from_utf8_lossy(&out.stdout);
        text.trim().parse().expect("a number")
    };
    let mut seen = Vec::new();
    // Other tests run beside this one.
    for _ in 0..5 {
        let (one, eight) = (speed("1", "100"), speed("8", "50"));
        seen.push((one, eight));
        if eight > one * 2.0 {
            return;
        }
    }
    panic!("forks in a second by one process and by eight: {seen:?}");
}
