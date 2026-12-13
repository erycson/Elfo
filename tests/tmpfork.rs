//! The temp FS is shared by the fork's processes: files, names, attributes, cursor and mappings.

mod common;

use common::{describe, fixture, run_loader};

fn run(tmpfs: &str, name: &str) {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-tmpfork-{}-{name}", std::process::id()));
    std::fs::create_dir_all(root.join("tmp")).unwrap();
    let env = [("ELFO_ROOT", root.to_str().unwrap()), ("ELFO_TMPFS", tmpfs)];
    let out = run_loader(&fixture("musl/tmpfork"), &["/tmp"], &env);
    // None of the temp FS goes to disk.
    let on_disk = std::fs::read_dir(root.join("tmp")).unwrap().count();
    std::fs::remove_dir_all(&root).ok();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "tmpfork ok
",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    assert!(tmpfs.is_empty() || on_disk == 0);
}

#[test]
fn no_temp_fs() {
    run("/tmp", "ram");
}

#[test]
fn on_disk() {
    run("", "disk");
}
