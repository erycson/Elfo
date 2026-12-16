//! Sound: the PulseAudio server of a container with `--device /dev/snd`. Only virtual devices
//! are used: nothing is heard or recorded on Windows.

mod common;

use common::{describe, fixture};
use std::path::PathBuf;
use std::process::Command;

#[test]
fn modules_samples_monitors_and_shared_memory() {
    let bb = fixture("alpine/busybox");
    if !bb.exists() {
        eprintln!("skipping: run fixtures/alpine/fetch.ps1");
        return;
    }
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-audio-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("rootfs/bin")).unwrap();
    std::fs::copy(&bb, tmp.join("rootfs/bin/busybox")).unwrap();
    std::fs::copy(fixture("musl/pulse"), tmp.join("rootfs/bin/pulse")).unwrap();
    std::fs::write(
        tmp.join("build.yml"),
        "services:\n  app:\n    entrypoint: /bin/busybox\n",
    )
    .unwrap();
    let loader = env!("CARGO_BIN_EXE_elfo");
    let b = Command::new(loader)
        .arg("build")
        .arg(tmp.join("rootfs"))
        .arg(tmp.join("build.yml"))
        .arg("-o")
        .arg(tmp.join("app.tar"))
        .output()
        .unwrap();
    assert!(b.status.success(), "{}", describe(&b));
    let compose = tmp.join("run.yml");
    std::fs::write(
        &compose,
        "services:\n  app:\n    image: app.tar\n    devices: [/dev/snd]\n",
    )
    .unwrap();
    let r = Command::new(loader)
        .args(["run", "-f"])
        .arg(&compose)
        .args(["sh", "-c", "/bin/pulse"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&r.stdout).replace('\r', "");
    assert_eq!(
        text,
        "memfd 1\nreleased 1\nheard 1\ndone\n",
        "{}",
        describe(&r)
    );
    let _ = std::fs::remove_dir_all(&tmp);
}
