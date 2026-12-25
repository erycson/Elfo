//! Processes that create, append to or replace the same file at the same moment.

mod common;

use common::{describe, fixture};
use std::process::Command;

fn run(name: &str, more: &[(&str, &str)]) {
    let program = fixture("musl/append");
    if !program.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-one-name-{}-{name}", std::process::id()));
    std::fs::create_dir_all(root.join("tmp")).expect("create the folder");
    let out = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .arg(program)
        .args(["/tmp", "60"])
        .env("ELFO_ROOT", &root)
        .env("ELFO_SANDBOX", "0")
        .envs(more.iter().copied())
        .output()
        .expect("run the loader");
    std::fs::remove_dir_all(&root).ok();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "lost=0 failed=0 excl=0 mkdir=0 symlink=0 link=0 gone=0 rename=0\n",
        "{}",
        describe(&out)
    );
}

#[test]
fn in_memory() {
    run("ram", &[("ELFO_TMPFS", "/tmp")]);
}

#[test]
fn on_disk() {
    run("disk", &[]);
}
