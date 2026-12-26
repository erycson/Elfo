//! What a container writes to its own root is, on Linux, on the disk: its pages are cache, so no
//! limit of memory is met by them, nor by saving them when the container ends. What is in a
//! `tmpfs` is memory of the container.

mod common;
use common::{InTime, describe, fixture};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn elfo(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(args)
        .env("ELFO_HOME", home)
        .env("LOADER_TRACE", "1")
        .stdin(Stdio::null())
        .output_in_time()
        .expect("run the loader")
}

fn ok(home: &Path, args: &[&str]) -> String {
    let o = elfo(home, args);
    assert!(o.status.success(), "{args:?}: {}", describe(&o));
    String::from_utf8_lossy(&o.stdout).to_string()
}

/// A folder of the test with the image `bb:1` in its `home`: busybox and `pagecache`.
fn image(name: &str) -> Option<(PathBuf, PathBuf)> {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return None;
    }
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-root-files-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::copy(fixture("musl/pagecache"), ctx.join("pagecache")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\nCOPY pagecache /bin/pagecache\nRUN [\"/bin/busybox\", \"--install\", \"-s\", \"/bin\"]\nENV PATH=/bin\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);
    Some((root, home))
}

const KILLS: &str = "; echo dd=$?; grep '^oom_kill ' /sys/fs/cgroup/memory.events";

/// Runs `script` under `limit`, and gives the exit status and what it said. Why the OOM killer
/// acted, or did not, goes to the output of the test.
fn limited(home: &Path, limit: &str, script: &str) -> (Option<i32>, String) {
    let o = elfo(
        home,
        &[
            "run",
            "--rm",
            "-m",
            limit,
            "--tmpfs",
            "/t",
            "--shm-size",
            "1g",
            "bb:1",
            "sh",
            "-c",
            script,
        ],
    );
    for line in String::from_utf8_lossy(&o.stderr).lines() {
        if line.contains("oom kill") {
            eprintln!("{limit} {script}: {line}");
        }
    }
    (
        o.status.code(),
        String::from_utf8_lossy(&o.stdout).to_string(),
    )
}

#[test]
fn files_of_the_root_are_not_charged() {
    let Some((root, home)) = image("charge") else {
        return;
    };
    let fine = |limit: &str, script: &str| {
        let (code, out) = limited(&home, limit, script);
        assert_eq!(code, Some(0), "{limit} {script}: {out}");
        assert!(out.contains("dd=0\noom_kill 0"), "{limit} {script}: {out}");
        assert!(!out.contains("bad"), "{limit} {script}: {out}");
    };
    let one = "dd if=/dev/urandom of=/big bs=1M count=200 2>/dev/null";
    fine("300m", &format!("{one}{KILLS}"));
    fine("64m", &format!("{one}{KILLS}"));
    let eight = "for i in 1 2 3 4 5 6 7 8; do \
                 dd if=/dev/urandom of=/f$i bs=1M count=40 2>/dev/null || echo bad; done";
    fine("96m", &format!("{eight}{KILLS}"));
    // Mapped, too: read, and written to the file.
    for kind in ["read", "write"] {
        fine("64m", &format!("{one}; pagecache {kind} 200 /big{KILLS}"));
    }

    // This is memory of the container. The first process is the one killed: what it leaves in a
    // `tmpfs` still counts, and there would be no room for another.
    for hog in [
        "exec dd if=/dev/zero of=/t/big bs=1M count=200 2>/dev/null",
        "exec dd if=/dev/zero of=/dev/shm/big bs=1M count=200 2>/dev/null",
        "exec pagecache anonymous 200",
        "exec pagecache memfd 200",
        "dd if=/dev/zero of=/big bs=1M count=200 2>/dev/null; exec pagecache copy 200 /big",
    ] {
        let (code, out) = limited(&home, "64m", hog);
        assert_eq!(code, Some(137), "{hog}: {out}");
    }

    // What a `tmpfs` no longer holds, or never held, leaves its room to the others.
    let after = "dd if=/dev/zero of=/dev/null bs=40M count=1 2>/dev/null; echo dd=$?";
    for less in [
        "dd if=/dev/zero of=/t/big bs=1M count=110 2>/dev/null; rm /t/big",
        "dd if=/dev/zero of=/t/big bs=1M count=110 2>/dev/null; : >/t/big",
        "truncate -s 500M /t/hole; dd if=/dev/zero of=/t/big bs=1M count=10 2>/dev/null",
    ] {
        let (code, out) = limited(&home, "64m", &format!("{less}; {after}"));
        assert_eq!((code, out.trim()), (Some(0), "dd=0"), "{less}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_large_layer_outlives_the_container() {
    let Some((root, home)) = image("layer") else {
        return;
    };
    // Written once; checked at every start.
    let script = "test -f /sum || { dd if=/dev/urandom of=/big bs=1M count=200 2>/dev/null; \
                  sha256sum /big >/sum; }; sha256sum -c /sum && echo ready; \
                  test -f /stay || exit 5; trap 'exit 3' TERM; while :; do sleep 0.1; done";
    let run = |more: &[&str], name: &str, first: &str| {
        let mut args = vec!["run", "--name", name, "-m", "64m"];
        args.extend_from_slice(more);
        let script = format!("{first}{script}");
        args.extend_from_slice(&["bb:1", "sh", "-c", &script]);
        elfo(&home, &args)
    };
    let state = |name: &str| {
        let format = "{{.State.Status}} {{.State.ExitCode}} {{.State.OOMKilled}}";
        ok(&home, &["inspect", "-f", format, name])
    };
    let ready = |name: &str, times: usize| {
        let limit = Instant::now() + Duration::from_secs(30);
        loop {
            let log = ok(&home, &["logs", name]);
            if log.matches("ready").count() >= times {
                assert_eq!(log.matches("/big: OK").count(), times, "{log}");
                return;
            }
            assert!(Instant::now() < limit, "{name}: {log}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };

    // It ends by itself: the status is the program's.
    let o = run(&[], "ends", "");
    assert_eq!(o.status.code(), Some(5), "{}", describe(&o));
    assert_eq!(state("ends").trim(), "exited 5 false");
    let o = elfo(&home, &["start", "-a", "ends"]);
    assert_eq!(o.status.code(), Some(5), "{}", describe(&o));
    ready("ends", 2);

    // What it changed goes whole into an image, and out by `cp`.
    ok(&home, &["commit", "ends", "saved:1"]);
    let check = [
        "run",
        "--rm",
        "-m",
        "64m",
        "saved:1",
        "sha256sum",
        "-c",
        "/sum",
    ];
    assert_eq!(ok(&home, &check).trim(), "/big: OK");
    let out = root.join("big");
    ok(&home, &["cp", "ends:/big", out.to_str().expect("utf8")]);
    assert_eq!(std::fs::metadata(&out).expect("copied").len(), 200 << 20);

    // It is stopped, killed, and saved while it runs.
    let o = run(&["-d"], "stays", "touch /stay; ");
    assert!(o.status.success(), "{}", describe(&o));
    ready("stays", 1);
    ok(&home, &["stop", "stays"]);
    assert_eq!(state("stays").trim(), "exited 3 false");
    ok(&home, &["start", "stays"]);
    ready("stays", 2);
    ok(&home, &["kill", "stays"]);
    assert_eq!(state("stays").trim(), "exited 137 false");
    ok(&home, &["start", "stays"]);
    ready("stays", 3);
    // The layer is saved every five seconds.
    std::thread::sleep(Duration::from_secs(7));
    assert_eq!(state("stays").trim(), "running 0 false");
    // Into the running container and out of it: neither holds the file in its memory.
    let there = out.to_str().expect("utf8");
    ok(&home, &["cp", there, "stays:/again"]);
    ok(&home, &["exec", "stays", "cmp", "/again", "/again"]);
    let back = root.join("back");
    ok(&home, &["cp", "stays:/again", back.to_str().expect("utf8")]);
    assert!(std::fs::read(&back).expect("read") == std::fs::read(&out).expect("read"));
    assert_eq!(state("stays").trim(), "running 0 false");
    ok(&home, &["kill", "stays"]);
    ok(&home, &["rm", "stays", "ends"]);
    let _ = std::fs::remove_dir_all(&root);
}
