//! File locks (`fcntl` and `flock`) between fork processes, on disk and on the temp FS.

mod common;

use common::{describe, fixture, run_loader};

fn locks(tmpfs: &str, name: &str) {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-locks-{}-{name}", std::process::id()));
    std::fs::create_dir_all(root.join("tmp")).unwrap();
    let env = [("ELFO_ROOT", root.to_str().unwrap()), ("ELFO_TMPFS", tmpfs)];
    let out = run_loader(&fixture("musl/locks"), &["/tmp"], &env);
    std::fs::remove_dir_all(&root).ok();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "locks ok\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn on_disk() {
    locks("", "disk");
}

#[test]
fn no_temp_fs() {
    locks("/tmp", "ram");
}

#[test]
fn across_separate_runs() {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-locks-{}-two", std::process::id()));
    std::fs::create_dir_all(root.join("tmp")).unwrap();
    let env = [("ELFO_ROOT", root.to_str().unwrap())];
    let args = |mode: &'static str| [mode, "/tmp/a", "/tmp/ready", "/tmp/release"];
    std::thread::scope(|s| {
        let owner = s.spawn(|| run_loader(&fixture("musl/lock2"), &args("hold"), &env));
        for _ in 0..3000 {
            if root.join("tmp/ready").exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let other = run_loader(&fixture("musl/lock2"), &args("try"), &env);
        assert_eq!(
            String::from_utf8_lossy(&other.stdout),
            "taken\n",
            "{}",
            describe(&other)
        );
        let owner = owner.join().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&owner.stdout),
            "released\n",
            "{}",
            describe(&owner)
        );
    });
    std::fs::remove_dir_all(&root).ok();
}
