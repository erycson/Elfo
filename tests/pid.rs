//! Container PID: the first process is 1 (parent 0), the children follow 2, 3... and `kill`, `wait`,
//! `/proc` and `$PPID` use those numbers, never Windows'.

#[allow(dead_code)]
mod common;
use common::{InTime, describe, fixture};
use std::fs;
use std::process::Command;

const LOADER: &str = env!("CARGO_BIN_EXE_elfo");

#[test]
fn container_pids_start_at_1() {
    let bb = fixture("alpine/busybox");
    if !bb.exists() {
        eprintln!("skipping: run fixtures/alpine/fetch.ps1");
        return;
    }
    let tmp = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-pid-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("rootfs/bin")).unwrap();
    fs::copy(&bb, tmp.join("rootfs/bin/busybox")).unwrap();
    fs::write(
        tmp.join("build.yml"),
        "services:\n  app:\n    entrypoint: /bin/busybox\n",
    )
    .unwrap();
    fs::write(
        tmp.join("run.yml"),
        "services:\n  app:\n    image: app.tar\n",
    )
    .unwrap();
    let b = Command::new(LOADER)
        .arg("build")
        .arg(tmp.join("rootfs"))
        .arg(tmp.join("build.yml"))
        .arg("-o")
        .arg(tmp.join("app.tar"))
        .output_in_time()
        .unwrap();
    assert!(b.status.success(), "{}", describe(&b));
    let script = r#"B=/bin/busybox
echo me=$$ parent=$PPID
$B sh -c 'echo child=$$ parent=$PPID'
$B cat /proc/self/stat | $B cut -d' ' -f1,4,5,6
$B sleep 30 &
target=$!
kill $target
wait $target
echo dead=$?
kill -0 4000000 2>/dev/null
echo missing=$?
"#;
    let r = Command::new(LOADER)
        .args(["run", "-f"])
        .arg(tmp.join("run.yml"))
        .args(["sh", "-c", script])
        .output_in_time()
        .unwrap();
    let output = String::from_utf8_lossy(&r.stdout);
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines[0], "me=1 parent=0", "{}", describe(&r));
    assert_eq!(lines[1], "child=2 parent=1", "{}", describe(&r));
    // pid, ppid, pgrp, sid of the `cat` (third process).
    assert_eq!(lines[2], "3 1 1 1", "{}", describe(&r));
    assert_eq!(lines[3], "dead=143", "{}", describe(&r));
    assert_eq!(lines[4], "missing=1", "{}", describe(&r));
    let _ = fs::remove_dir_all(&tmp);
}
