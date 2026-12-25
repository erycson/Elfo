//! Processes that create, name, move, remove, append to or lock the same file at the same moment.

mod common;

use common::{describe, fixture};
use std::process::Command;

/// Runs `rounds` of the races in /tmp. `unnamed` and `exchange`: whether O_TMPFILE and
/// RENAME_EXCHANGE work there.
fn run(name: &str, rounds: &str, more: &[(&str, &str)], unnamed: bool, exchange: bool) {
    let program = fixture("musl/append");
    if !program.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-one-name-{}-{name}", std::process::id()));
    std::fs::create_dir_all(root.join("tmp")).expect("create the folder");
    let out = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .arg(program)
        .args(["/tmp", rounds])
        .env("ELFO_ROOT", &root)
        .env("ELFO_SANDBOX", "0")
        .envs(more.iter().copied())
        .output()
        .expect("run the loader");
    std::fs::remove_dir_all(&root).ok();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut found = text.split_whitespace().filter(|w| *w != "can:");
    // Each count is of what no order of the operations explains.
    let wrong = found
        .clone()
        .filter(|w| !w.starts_with("tmpfile=") && !w.starts_with("exchange="))
        .find(|w| !w.ends_with("=0"));
    assert_eq!(wrong, None, "{}", describe(&out));
    for (what, works) in [("tmpfile", unnamed), ("exchange", exchange)] {
        let is = format!("{what}={}", u8::from(works));
        assert!(found.any(|w| w == is), "{is}: {}", describe(&out));
    }
    assert!(found.any(|w| w == "exchange=0"), "{}", describe(&out));
    // It got to the end.
    assert!(found.any(|w| w == "inode=0"), "{}", describe(&out));
}

#[test]
fn in_memory() {
    run("ram", "30", &[("ELFO_TMPFS", "/tmp")], true, true);
}

#[test]
fn on_disk() {
    run("disk", "10", &[], false, false);
}
