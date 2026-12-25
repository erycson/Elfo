//! Step 7: OCI image (build and run) with the run-time Compose file (volumes and limits).

#[allow(dead_code)]
mod common;
use common::{InTime, describe, fixture};
use std::fs;
use std::process::Command;

const LOADER: &str = env!("CARGO_BIN_EXE_elfo");

fn folder(name: &str) -> std::path::PathBuf {
    let p = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-image-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

#[test]
fn build_and_run_with_volumes_env_and_workdir() {
    let tmp = folder("run");
    let rootfs = tmp.join("rootfs");
    fs::create_dir_all(rootfs.join("bin")).unwrap();
    fs::create_dir_all(rootfs.join("etc")).unwrap();
    fs::create_dir_all(rootfs.join("srv")).unwrap();
    fs::copy(fixture("musl/image"), rootfs.join("bin/app")).unwrap();
    fs::write(rootfs.join("etc/config"), "mode=test\n").unwrap();
    let data = tmp.join("data");
    let ro = tmp.join("ro");
    fs::create_dir_all(&ro).unwrap();
    fs::write(ro.join("input.txt"), "read only").unwrap();
    // The build Compose file only describes the program; the run-time one brings volumes and limits.
    let manifest = tmp.join("build.yml");
    fs::write(
        &manifest,
        "services:\n  app:\n    entrypoint: /bin/app\n    command: default\n    working_dir: /srv\n    \
         environment:\n      APP: mine\n",
    )
    .unwrap();
    let execution = tmp.join("run.yml");
    fs::write(
        &execution,
        format!(
            "services:\n  app:\n    image: app.tar\n    mem_limit: 1g\n    pids_limit: 16\n    \
             volumes:\n      - '{}:/data'\n      - '{}:/ro:ro'\n",
            data.display(),
            ro.display()
        ),
    )
    .unwrap();
    let img = tmp.join("app.tar");

    let b = Command::new(LOADER)
        .args(["build"])
        .arg(&rootfs)
        .arg(&manifest)
        .arg("-o")
        .arg(&img)
        .output_in_time()
        .unwrap();
    assert!(b.status.success(), "{}", describe(&b));

    // The image is an OCI tar: it has the layout and the index.
    let names = String::from_utf8_lossy(&fs::read(&img).unwrap()).into_owned();
    assert!(
        names.contains("oci-layout")
            && names.contains("index.json")
            && names.contains("blobs/sha256/")
    );

    let r = Command::new(LOADER)
        .arg("run")
        .arg(&img)
        .arg("-f")
        .arg(&execution)
        .arg("a b")
        .env("USERPROFILE", env!("CARGO_TARGET_TMPDIR"))
        .output_in_time()
        .unwrap();
    let out = String::from_utf8_lossy(&r.stdout).into_owned();
    assert_eq!(r.status.code(), Some(7), "{}", describe(&r));
    for expected in [
        "argc=2 [/bin/app] [a b]\n",
        "cwd=/srv\n",
        "APP=mine\n",
        "HOSTPATH=clean\n",
        "config=mode=test\n",
        "rootfs_write=ok\n",
        "volume_write=ok\n",
        "ro_read=read only\n",
        "ro_write=Read-only file system\n",
        "ro_mkdir=Read-only file system\n",
        "ro_unlink=Read-only file system\n",
    ] {
        assert!(
            out.contains(expected),
            "missing {expected:?}\n{}",
            describe(&r)
        );
    }
    // The volume wrote to the host; the rootfs layer did not.
    assert_eq!(
        fs::read_to_string(data.join("output.txt")).unwrap(),
        "from the guest"
    );
    assert!(!rootfs.join("etc/written").exists());
    assert!(!ro.join("new.txt").exists() && ro.join("input.txt").exists());

    // Without extra arguments the image's Cmd applies; the image comes from the Compose `image:`.
    let r = Command::new(LOADER)
        .arg("run")
        .arg("-f")
        .arg(&execution)
        .output_in_time()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&r.stdout).contains("argc=2 [/bin/app] [default]"),
        "{}",
        describe(&r)
    );
    // The Compose `command` replaces the image's Cmd.
    let other = tmp.join("other.yml");
    fs::write(
        &other,
        "services:\n  app:\n    image: app.tar\n    command: replaced\n",
    )
    .unwrap();
    let r = Command::new(LOADER)
        .arg("run")
        .arg("-f")
        .arg(&other)
        .output_in_time()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&r.stdout).contains("argc=2 [/bin/app] [replaced]"),
        "{}",
        describe(&r)
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn invalid_image_and_manifest_are_rejected() {
    let tmp = folder("error");
    let garbage = tmp.join("garbage.tar");
    fs::write(&garbage, b"this is not an image").unwrap();
    let r = Command::new(LOADER)
        .arg("run")
        .arg(&garbage)
        .output_in_time()
        .unwrap();
    assert_eq!(r.status.code(), Some(1), "{}", describe(&r));
    assert!(String::from_utf8_lossy(&r.stderr).contains("not an image"));

    let rootfs = tmp.join("rootfs");
    fs::create_dir_all(&rootfs).unwrap();
    let man = tmp.join("m");
    fs::write(&man, "services:\n  a:\n    command: /bin/x\n    bogus: 1\n").unwrap();
    let b = Command::new(LOADER)
        .arg("build")
        .arg(&rootfs)
        .arg(&man)
        .arg("-o")
        .arg(tmp.join("x.tar"))
        .output_in_time()
        .unwrap();
    assert_eq!(b.status.code(), Some(1), "{}", describe(&b));
    assert!(String::from_utf8_lossy(&b.stderr).contains("bogus"));

    // A byte flipped inside the layer breaks the digest.
    fs::write(rootfs.join("datum"), "checked-content").unwrap();
    let ok = tmp.join("ok.tar");
    fs::write(&man, "services:\n  a:\n    command: /bin/x\n").unwrap();
    let b = Command::new(LOADER)
        .arg("build")
        .arg(&rootfs)
        .arg(&man)
        .arg("-o")
        .arg(&ok)
        .output_in_time()
        .unwrap();
    assert!(b.status.success(), "{}", describe(&b));
    let mut bytes = fs::read(&ok).unwrap();
    let pos = bytes
        .windows(15)
        .position(|w| w == b"checked-content")
        .unwrap();
    bytes[pos] ^= 1;
    let bad = tmp.join("bad.tar");
    fs::write(&bad, &bytes).unwrap();
    let r = Command::new(LOADER)
        .arg("run")
        .arg(&bad)
        .output_in_time()
        .unwrap();
    assert_eq!(r.status.code(), Some(1), "{}", describe(&r));
    assert!(
        String::from_utf8_lossy(&r.stderr).contains("digest"),
        "{}",
        describe(&r)
    );
    let _ = fs::remove_dir_all(&tmp);
}

/// Dynamic busybox inside the image: the interpreter (ld-musl) comes from the in-RAM layer, and the
/// shell creates subprocesses that inherit the layer and the volume.
#[test]
fn dynamic_busybox_in_image_with_subprocess() {
    let origin = fixture("alpine-dyn");
    if !origin.join("busybox").exists() {
        eprintln!("skipping: run fixtures/alpine-dyn/fetch.ps1");
        return;
    }
    let tmp = folder("bb");
    let rootfs = tmp.join("rootfs");
    fs::create_dir_all(rootfs.join("bin")).unwrap();
    fs::create_dir_all(rootfs.join("lib")).unwrap();
    fs::copy(origin.join("busybox"), rootfs.join("bin/busybox")).unwrap();
    fs::copy(
        origin.join("lib/ld-musl-x86_64.so.1"),
        rootfs.join("lib/ld-musl-x86_64.so.1"),
    )
    .unwrap();
    let data = tmp.join("data");
    let manifest = tmp.join("m");
    fs::write(
        &manifest,
        "services:\n  a:\n    entrypoint: /bin/busybox sh -c\n    command: [\"echo hi > /data/a.txt; echo x > /tmp-layer; /bin/busybox cat /data/a.txt\"]\n",
    )
    .unwrap();
    let execution = tmp.join("run.yml");
    fs::write(
        &execution,
        format!(
            "services:\n  a:\n    volumes:\n      - '{}:/data'\n",
            data.display()
        ),
    )
    .unwrap();
    let img = tmp.join("bb.tar");
    let b = Command::new(LOADER)
        .arg("build")
        .arg(&rootfs)
        .arg(&manifest)
        .arg("-o")
        .arg(&img)
        .output_in_time()
        .unwrap();
    assert!(b.status.success(), "{}", describe(&b));
    let r = Command::new(LOADER)
        .arg("run")
        .arg(&img)
        .arg("-f")
        .arg(&execution)
        .output_in_time()
        .unwrap();
    assert!(r.status.success(), "{}", describe(&r));
    assert_eq!(
        String::from_utf8_lossy(&r.stdout),
        "hi\n",
        "{}",
        describe(&r)
    );
    assert_eq!(fs::read_to_string(data.join("a.txt")).unwrap(), "hi\n");
    assert!(!rootfs.join("tmp-layer").exists());
    let _ = fs::remove_dir_all(&tmp);
}
