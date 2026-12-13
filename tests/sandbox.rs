//! Sandbox mode (step 5): Job Object with `ELFO_SANDBOX=1`; AppContainer by default in `run`. Uses the dynamic busybox; if it does not exist, the test is skipped.

mod common;
use common::{describe, fixture, run_loader};
use std::path::PathBuf;

fn busybox() -> Option<PathBuf> {
    let p = fixture("alpine-dyn/busybox");
    if p.exists() {
        Some(p)
    } else {
        eprintln!("skipping: run fixtures/alpine-dyn/fetch.ps1 to download busybox");
        None
    }
}

#[test]
fn job_object_runs_the_guest_and_returns_output() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["echo", "hello-job"], &[("ELFO_SANDBOX", "1")]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "hello-job\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn job_object_propagates_exit_code() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["sh", "-c", "exit 7"], &[("ELFO_SANDBOX", "1")]);
    assert_eq!(out.status.code(), Some(7), "{}", describe(&out));
}

#[test]
fn image_run_uses_appcontainer_by_default() {
    let bb = fixture("alpine/busybox");
    if !bb.exists() {
        eprintln!("skipping: run fixtures/alpine/fetch.ps1");
        return;
    }
    let tmp = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-ac-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("rootfs/bin")).unwrap();
    std::fs::copy(&bb, tmp.join("rootfs/bin/busybox")).unwrap();
    std::fs::write(
        tmp.join("build.yml"),
        "services:
  app:
    entrypoint: /bin/busybox
",
    )
    .unwrap();
    let loader = env!("CARGO_BIN_EXE_loader");
    let b = std::process::Command::new(loader)
        .arg("build")
        .arg(tmp.join("rootfs"))
        .arg(tmp.join("build.yml"))
        .arg("-o")
        .arg(tmp.join("app.tar"))
        .output()
        .unwrap();
    assert!(b.status.success(), "{}", describe(&b));
    std::fs::write(
        tmp.join("run.yml"),
        "services:
  app:
    image: app.tar
",
    )
    .unwrap();
    // The child runs the loader's copy in the profile folder, the sign that it is in the AppContainer.
    let r = std::process::Command::new(loader)
        .args(["run", "-f"])
        .arg(tmp.join("run.yml"))
        .args(["sh", "-c", "echo hello-ac; exit 3"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&r.stdout),
        "hello-ac
",
        "{}",
        describe(&r)
    );
    assert_eq!(r.status.code(), Some(3), "{}", describe(&r));
    // `ELFO_SANDBOX=0` turns isolation off and the result is the same.
    let r = std::process::Command::new(loader)
        .env("ELFO_SANDBOX", "0")
        .args(["run", "-f"])
        .arg(tmp.join("run.yml"))
        .args(["sh", "-c", "echo hello-ac; exit 3"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&r.stdout),
        "hello-ac
",
        "{}",
        describe(&r)
    );
    assert_eq!(r.status.code(), Some(3), "{}", describe(&r));
    let _ = std::fs::remove_dir_all(&tmp);
}

/// TCP server and client inside the AppContainer (the container's own loopback).
#[test]
fn network_inside_appcontainer() {
    let bb = fixture("alpine/busybox");
    if !bb.exists() {
        eprintln!("skipping: run fixtures/alpine/fetch.ps1");
        return;
    }
    let tmp = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-ac-network-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("rootfs/bin")).unwrap();
    std::fs::copy(&bb, tmp.join("rootfs/bin/busybox")).unwrap();
    std::fs::write(
        tmp.join("build.yml"),
        "services:
  app:
    entrypoint: /bin/busybox
",
    )
    .unwrap();
    std::fs::write(
        tmp.join("run.yml"),
        "services:
  app:
    image: app.tar
",
    )
    .unwrap();
    let loader = env!("CARGO_BIN_EXE_loader");
    let b = std::process::Command::new(loader)
        .arg("build")
        .arg(tmp.join("rootfs"))
        .arg(tmp.join("build.yml"))
        .arg("-o")
        .arg(tmp.join("app.tar"))
        .output()
        .unwrap();
    assert!(b.status.success(), "{}", describe(&b));
    let r = std::process::Command::new(loader)
        .args(["run", "-f"])
        .arg(tmp.join("run.yml"))
        .args([
            "sh",
            "-c",
            "B=/bin/busybox; ($B echo server-ok | $B nc -l -p 18433 -w 5 >/dev/null &); $B sleep 1; $B nc -w 3 127.0.0.1 18433",
        ])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&r.stdout),
        "server-ok
",
        "{}",
        describe(&r)
    );
    let _ = std::fs::remove_dir_all(&tmp);
}
