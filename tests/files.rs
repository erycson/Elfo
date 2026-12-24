//! Guest file and system operations, on disk and on the RAM temp FS.

mod common;
use common::{describe, fixture, run_loader};
use std::path::{Path, PathBuf};

fn root_new(name: &str) -> PathBuf {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-{name}-{}", std::process::id()));
    std::fs::create_dir_all(root.join("work")).expect("create the test root");
    root
}

fn run(root: &Path, dir: &str) {
    let root = root.to_str().expect("temporary path in UTF-8");
    let out = run_loader(
        &fixture("musl/files"),
        &[dir],
        &[("ELFO_ROOT", root), ("ELFO_TMPFS", "/ram")],
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "end 0\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn operations_on_disk() {
    let root = root_new("disk");
    run(&root, "/work");
    let leftovers = std::fs::read_dir(root.join("work"))
        .expect("read the work directory")
        .count();
    std::fs::remove_dir_all(&root).expect("clean up the test root");
    assert_eq!(leftovers, 0);
}

#[test]
fn operations_in_ram() {
    let root = root_new("ram");
    run(&root, "/ram");
    std::fs::remove_dir_all(&root).expect("clean up the test root");
}

/// What glibc and musl do for `fchmodat(AT_SYMLINK_NOFOLLOW)`: O_PATH, then /proc/self/fd/N.
#[test]
fn changes_through_o_path_descriptors() {
    let root = root_new("pathfd");
    let env = [
        ("ELFO_ROOT", root.to_str().expect("UTF-8")),
        ("ELFO_TMPFS", "/ram"),
    ];
    for dir in ["/work", "/ram"] {
        let out = run_loader(&fixture("musl/pathfd"), &[dir], &env);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "end 0\n",
            "{dir}: {}",
            describe(&out)
        );
    }
    std::fs::remove_dir_all(&root).expect("clean up the test root");
}
