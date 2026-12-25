//! Sandbox mode (step 5): Job Object with `ELFO_SANDBOX=1`; AppContainer by default in `run`. Uses the dynamic busybox; if it does not exist, the test is skipped.

mod common;
use common::{InTime, describe, fixture, run_loader};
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

/// As in Docker, the end of the first process ends the others at once, output pipes and all.
#[test]
fn leftover_processes_end_with_the_first() {
    let Some(bb) = busybox() else { return };
    let start = std::time::Instant::now();
    let script = "busybox sleep 30 & echo ok";
    let out = run_loader(&bb, &["sh", "-c", script], &[("ELFO_SANDBOX", "1")]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "ok\n",
        "{}",
        describe(&out)
    );
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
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
    let loader = env!("CARGO_BIN_EXE_elfo");
    let b = std::process::Command::new(loader)
        .arg("build")
        .arg(tmp.join("rootfs"))
        .arg(tmp.join("build.yml"))
        .arg("-o")
        .arg(tmp.join("app.tar"))
        .output_in_time()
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
        .output_in_time()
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
        .output_in_time()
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
    let loader = env!("CARGO_BIN_EXE_elfo");
    let b = std::process::Command::new(loader)
        .arg("build")
        .arg(tmp.join("rootfs"))
        .arg(tmp.join("build.yml"))
        .arg("-o")
        .arg(tmp.join("app.tar"))
        .output_in_time()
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
        .output_in_time()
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

/// A volume is reached directly, through an ACE on its folder. What is moved into it from
/// elsewhere has no ACE: the guest still reads it, and gets one for the next time.
#[test]
fn files_moved_into_a_volume_are_accessible() {
    let bb = fixture("alpine/busybox");
    if !bb.exists() {
        eprintln!("skipping: run fixtures/alpine/fetch.ps1");
        return;
    }
    let tmp = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-ac-volume-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    for folder in ["rootfs/bin", "vol", "outside/folder"] {
        std::fs::create_dir_all(tmp.join(folder)).unwrap();
    }
    std::fs::copy(&bb, tmp.join("rootfs/bin/busybox")).unwrap();
    std::fs::write(tmp.join("outside/file"), "moved\n").unwrap();
    std::fs::write(tmp.join("outside/folder/deep"), "deep\n").unwrap();
    std::fs::write(
        tmp.join("build.yml"),
        "services:\n  app:\n    entrypoint: /bin/busybox\n",
    )
    .unwrap();
    std::fs::write(
        tmp.join("run.yml"),
        "services:\n  app:\n    image: app.tar\n    volumes: [\"./vol:/data\"]\n",
    )
    .unwrap();
    let loader = env!("CARGO_BIN_EXE_elfo");
    let b = std::process::Command::new(loader)
        .arg("build")
        .arg(tmp.join("rootfs"))
        .arg(tmp.join("build.yml"))
        .arg("-o")
        .arg(tmp.join("app.tar"))
        .output_in_time()
        .unwrap();
    assert!(b.status.success(), "{}", describe(&b));
    let run = |script: &str| {
        std::process::Command::new(loader)
            .args(["run", "-f"])
            .arg(tmp.join("run.yml"))
            .args(["sh", "-c", script])
            .output_in_time()
            .unwrap()
    };
    // The first run puts the ACE on the volume; what arrives after it by a rename has none.
    let r = run("B=/bin/busybox; echo made > /data/made");
    assert_eq!(r.status.code(), Some(0), "{}", describe(&r));
    // Folders are opened and listed directly too: no request to the loader outside for each.
    for i in 0..40 {
        std::fs::create_dir_all(tmp.join(format!("vol/many/{i}"))).unwrap();
        std::fs::write(tmp.join(format!("vol/many/{i}/file")), "x").unwrap();
    }
    let traced = std::process::Command::new(loader)
        .args(["run", "-f"])
        .arg(tmp.join("run.yml"))
        .args(["find", "/data/many", "-name", "file"])
        .env("LOADER_TRACE", "calls")
        .output()
        .unwrap();
    let found = String::from_utf8_lossy(&traced.stdout).lines().count();
    assert_eq!(found, 40, "{}", describe(&traced));
    let trace = String::from_utf8_lossy(&traced.stderr);
    assert!(trace.contains(" syscall "), "{}", describe(&traced));
    let requests: u32 = trace
        .lines()
        .filter_map(|l| {
            l.split_once("broker request ")?
                .1
                .split_once(": ")?
                .1
                .split(' ')
                .next()
        })
        .map(|n| n.parse::<u32>().unwrap())
        .sum();
    assert!(requests < 20, "{}", describe(&traced));
    std::fs::rename(tmp.join("outside/file"), tmp.join("vol/file")).unwrap();
    std::fs::rename(tmp.join("outside/folder"), tmp.join("vol/folder")).unwrap();
    let r = run(
        "B=/bin/busybox; $B cat /data/made /data/file /data/folder/deep \
         && echo more >> /data/file && $B mv /data/folder/deep /data/deep && $B rm /data/made",
    );
    assert_eq!(
        String::from_utf8_lossy(&r.stdout),
        "made\nmoved\ndeep\n",
        "{}",
        describe(&r)
    );
    assert_eq!(r.status.code(), Some(0), "{}", describe(&r));
    assert_eq!(
        std::fs::read_to_string(tmp.join("vol/file")).unwrap(),
        "moved\nmore\n"
    );
    assert!(tmp.join("vol/deep").exists() && !tmp.join("vol/made").exists());
    // The broker added what was missing: the capability's ACE is now on the moved file.
    let acl = std::process::Command::new("icacls")
        .arg(tmp.join("vol").join("file"))
        .output_in_time()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&acl.stdout).contains("S-1-15-3-1024-"),
        "{}",
        describe(&acl)
    );
    let _ = std::fs::remove_dir_all(&tmp);
}
