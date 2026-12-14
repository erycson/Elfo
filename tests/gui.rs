//! `x-elfo-gui`: a Wayland program in the container draws in windows of Windows (kept hidden
//! here, with `ELFO_GUI_HIDDEN`).

mod common;

use common::{describe, fixture};
use std::process::Command;

#[test]
fn a_wayland_program_gets_its_frames() {
    let bb = fixture("alpine/busybox");
    if !bb.exists() {
        eprintln!("skipping: run fixtures/alpine/fetch.ps1");
        return;
    }
    let tmp = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-gui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("rootfs/bin")).unwrap();
    std::fs::copy(&bb, tmp.join("rootfs/bin/busybox")).unwrap();
    std::fs::copy(fixture("musl/wayland"), tmp.join("rootfs/bin/wayland")).unwrap();
    std::fs::write(
        tmp.join("build.yml"),
        "services:\n  app:\n    entrypoint: /bin/busybox\n",
    )
    .unwrap();
    std::fs::write(
        tmp.join("run.yml"),
        "services:\n  app:\n    image: app.tar\n    x-elfo-gui: true\n",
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
    // Twice from a shell: the program is the child of a fork, where the DLLs of windows must
    // not have been loaded.
    let r = Command::new(loader)
        .env("ELFO_GUI_HIDDEN", "1")
        .args(["run", "-f"])
        .arg(tmp.join("run.yml"))
        .args([
            "sh",
            "-c",
            "/bin/wayland 3; /bin/wayland 8 copy 'from one program'; /bin/wayland 8 paste; echo st=$?",
        ])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&r.stdout);
    for line in [
        "keymap 1 1",
        "shown 640 400",
        "frames 3 0",
        "frames 8 0",
        "enter 0 0",
        "sent 0 0",
        "pasted [from one program]",
        "st=0",
    ] {
        assert!(text.contains(line), "{line}: {}", describe(&r));
    }
    let _ = std::fs::remove_dir_all(&tmp);
}
