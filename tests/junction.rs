//! A junction made on the Windows side must never take the guest out of its root or volume.
//! Pointing inside, it works as a link; pointing outside, it is broken, as in Docker.

use std::os::windows::process::CommandExt;

/// Children that must never put a console window on the screen.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
mod common;
use common::{InTime, describe, fixture};
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn junction(link: &Path, target: &Path) {
    let status = Command::new("cmd")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .stdout(Stdio::null())
        .status_in_time()
        .expect("mklink");
    assert!(status.success(), "junction {}", link.display());
}

fn loader(home: &Path, args: &[&str], envs: &[(&str, &Path)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(args)
        .env("ELFO_HOME", home)
        .envs(envs.iter().copied())
        .stdin(Stdio::null())
        .output_in_time()
        .expect("run the loader")
}

/// Reads and writes through both junctions, under `$1`.
const SCRIPT: &str = "cd $1; /bin/busybox cat in/data.txt; echo added > in/new.txt; \
    /bin/busybox cat real/new.txt; /bin/busybox readlink in; \
    /bin/busybox cat out/secret.txt; echo x > out/secret.txt; echo x >> out/secret.txt; \
    echo x > out/created.txt; /bin/busybox mkdir out/sub; /bin/busybox ls out/; echo end";

/// A folder with `real/data.txt`, `in` pointing to `real` and `out` pointing to `outside`.
fn folder(at: &Path, outside: &Path) {
    std::fs::create_dir_all(at.join("real")).expect("create");
    std::fs::write(at.join("real/data.txt"), "inside\n").expect("write");
    junction(&at.join("in"), &at.join("real"));
    junction(&at.join("out"), outside);
}

fn check(out: &Output, inside: &str, outside: &Path) {
    let text = String::from_utf8_lossy(&out.stdout);
    let expected = format!("inside\nadded\n{inside}/real\nend\n");
    assert_eq!(text, expected, "{}", describe(out));
    let names: Vec<_> = std::fs::read_dir(outside)
        .expect("list")
        .map(|e| e.expect("entry").file_name())
        .collect();
    assert_eq!(names, ["secret.txt"], "{}", describe(out));
    let secret = std::fs::read_to_string(outside.join("secret.txt")).expect("read");
    assert_eq!(secret, "secret\n", "{}", describe(out));
}

#[test]
fn junctions_stay_inside() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let base = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-junction-{}", std::process::id()));
    // `remove_dir_all` takes a junction away without going through it.
    let _ = std::fs::remove_dir_all(&base);
    let (home, ctx, outside) = (base.join("home"), base.join("ctx"), base.join("outside"));
    for d in [&ctx, &outside] {
        std::fs::create_dir_all(d).expect("create");
    }
    std::fs::write(outside.join("secret.txt"), "secret\n").expect("write");

    // A volume of a container (the files are opened by the broker).
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\n",
    )
    .expect("write");
    let built = loader(
        &home,
        &["build", "-t", "bb:1", ctx.to_str().expect("utf8")],
        &[],
    );
    assert!(built.status.success(), "{}", describe(&built));
    let volume = base.join("volume");
    folder(&volume, &outside);
    let mount = format!("{}:/v", volume.display());
    let out = loader(
        &home,
        &[
            "run", "--rm", "-v", &mount, "bb:1", "/bin/sh", "-c", SCRIPT, "sh", "/v",
        ],
        &[],
    );
    check(&out, "/v", &outside);

    // A directory run as the root (the process opens the files itself).
    let root = base.join("root");
    folder(&root.join("w"), &outside);
    std::fs::create_dir_all(root.join("bin")).expect("create");
    std::fs::copy(&busybox, root.join("bin/busybox")).expect("copy");
    let out = loader(
        &home,
        &[
            busybox.to_str().expect("utf8"),
            "sh",
            "-c",
            SCRIPT,
            "sh",
            "/w",
        ],
        &[("ELFO_ROOT", &root)],
    );
    check(&out, "/w", &outside);
    std::fs::remove_dir_all(&base).expect("clean up");
}
