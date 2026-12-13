//! inotify: directory and file events, on disk and in the temp FS.

mod common;
use common::{describe, fixture, run_loader};
use std::path::PathBuf;

fn root_new(name: &str) -> PathBuf {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-{name}-{}", std::process::id()));
    std::fs::create_dir_all(root.join("work")).expect("create the test root");
    root
}

fn run(name: &str, dir: &str, env: &[(&str, &str)]) {
    let root = root_new(name);
    let r = root.to_str().expect("path in UTF-8");
    let mut all = vec![("ELFO_ROOT", r), ("ELFO_TMPFS", "/ram")];
    all.extend_from_slice(env);
    let out = run_loader(&fixture("musl/inotify"), &[dir], &all);
    let text = String::from_utf8_lossy(&out.stdout);
    std::fs::remove_dir_all(&root).expect("clean up the test root");
    assert!(
        out.status.success() && !text.contains("FAILED") && text.ends_with("end 0\n"),
        "{}",
        describe(&out)
    );
}

#[test]
fn inotify_in_ram() {
    run("ino-ram", "/ram", &[]);
    run("ino-ram2", "/ram", &[("ELFO_NO_TRAMP", "1")]);
}

#[test]
fn inotify_on_disk() {
    run("ino-disk", "/work", &[]);
}
