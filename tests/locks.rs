//! Travas de arquivo (`fcntl` e `flock`) entre processos do fork, no disco e no temp FS.

mod common;

use common::{describe, fixture, run_loader};

fn locks(tmpfs: &str, name: &str) {
    let root = std::env::temp_dir().join(format!("elfo-travas-{}-{name}", std::process::id()));
    std::fs::create_dir_all(root.join("tmp")).unwrap();
    let env = [("ELFO_ROOT", root.to_str().unwrap()), ("ELFO_TMPFS", tmpfs)];
    let out = run_loader(&fixture("musl/locks"), &["/tmp"], &env);
    std::fs::remove_dir_all(&root).ok();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "travas ok\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn on_disk() {
    locks("", "disco");
}

#[test]
fn no_temp_fs() {
    locks("/tmp", "ram");
}

#[test]
fn across_separate_runs() {
    let root = std::env::temp_dir().join(format!("elfo-travas-{}-duas", std::process::id()));
    std::fs::create_dir_all(root.join("tmp")).unwrap();
    let env = [("ELFO_ROOT", root.to_str().unwrap())];
    let args = |mode: &'static str| [mode, "/tmp/a", "/tmp/pronto", "/tmp/solta"];
    std::thread::scope(|s| {
        let owner = s.spawn(|| run_loader(&fixture("musl/lock2"), &args("segura"), &env));
        for _ in 0..3000 {
            if root.join("tmp/pronto").exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let other = run_loader(&fixture("musl/lock2"), &args("tenta"), &env);
        assert_eq!(
            String::from_utf8_lossy(&other.stdout),
            "tomado\n",
            "{}",
            describe(&other)
        );
        let owner = owner.join().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&owner.stdout),
            "solto\n",
            "{}",
            describe(&owner)
        );
    });
    std::fs::remove_dir_all(&root).ok();
}
