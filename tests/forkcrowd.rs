//! Many processes of a container that fork at once: what other processes hand to them meanwhile
//! reaches the children too.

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
