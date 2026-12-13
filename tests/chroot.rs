//! chroot: the guest's root changes; `..` and absolute links stay inside the jail.

mod common;
use common::{describe, fixture, run_loader};

fn run(name: &str, dir: &str, env: &[(&str, &str)]) {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-{name}-{}", std::process::id()));
    std::fs::create_dir_all(root.join("work")).expect("create the test root");
    let r = root.to_str().expect("path in UTF-8");
    let mut all = vec![("ELFO_ROOT", r), ("ELFO_TMPFS", "/ram")];
    all.extend_from_slice(env);
    let out = run_loader(&fixture("musl/chroot"), &[dir], &all);
    let text = String::from_utf8_lossy(&out.stdout);
    std::fs::remove_dir_all(&root).expect("clean up the test root");
    assert!(
        out.status.success() && !text.contains("FAILED") && text.ends_with("end 0\n"),
        "{}",
        describe(&out)
    );
}

#[test]
fn chroot_in_ram() {
    run("chroot-ram", "/ram", &[]);
}

#[test]
fn chroot_on_disk() {
    run("chroot-disk", "/work", &[]);
    run("chroot-disk2", "/work", &[("ELFO_NO_TRAMP", "1")]);
}
