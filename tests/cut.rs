//! Shrinking a disk file that another run of the loader has mapped with `MAP_SHARED`.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn file_mapped_by_another_process() {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-cut-{}", std::process::id()));
    std::fs::create_dir_all(root.join("tmp")).unwrap();
    let env = [("ELFO_ROOT", root.to_str().unwrap())];
    let args = |mode: &'static str| [mode, "/tmp/a", "/tmp/ready", "/tmp/end"];
    std::thread::scope(|s| {
        let owner = s.spawn(|| run_loader(&fixture("musl/cut"), &args("map"), &env));
        for _ in 0..3000 {
            if root.join("tmp/ready").exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let other = run_loader(&fixture("musl/cut"), &args("cut"), &env);
        let owner = owner.join().unwrap();
        for (out, text) in [(other, "cut\n"), (owner, "seen\n")] {
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                text,
                "{}",
                describe(&out)
            );
        }
    });
    std::fs::remove_dir_all(&root).ok();
}
