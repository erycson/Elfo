//! Image commands over the local store: images, tag, rmi, save/load, import, history, inspect, commit.

mod common;
use common::{describe, fixture};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn folder(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("elfo-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("create the folder");
    p
}

fn elfo(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_loader"))
        .args(args)
        .env("ELFO_HOME", home)
        .stdin(Stdio::null())
        .output()
        .expect("run the loader")
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn ok(home: &Path, args: &[&str]) -> String {
    let o = elfo(home, args);
    assert!(o.status.success(), "{args:?}: {}", describe(&o));
    out(&o)
}

#[test]
fn image_commands_round_trip() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let (home, ctx) = (folder("home-img"), folder("ctx-img"));
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nLABEL a=1 b=\"x y\"\nEXPOSE 80 53/udp\nVOLUME /data\nSTOPSIGNAL SIGTERM\nCOPY busybox /bin/busybox\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);
    ok(&home, &["tag", "bb:1", "reg.example:5000/team/bb:2"]);

    let table = ok(&home, &["images"]);
    assert!(table.starts_with("REPOSITORY"), "{table}");
    assert!(
        table.contains("reg.example:5000/team/bb") && table.contains(" 2 "),
        "{table}"
    );
    let id = ok(&home, &["images", "-q", "bb"]).trim().to_string();
    assert_eq!(id.len(), 12, "{id}");
    assert_eq!(
        ok(
            &home,
            &[
                "images",
                "--format",
                "{{.Repository}}:{{.Tag}}",
                "-f",
                "reference=bb*"
            ]
        )
        .trim(),
        "bb:1"
    );

    // inspect by name and by ID prefix; labels, ports, volumes and signal survive the packing.
    let j = ok(
        &home,
        &[
            "image",
            "inspect",
            "-f",
            "{{json .Config.Labels}}|{{json .Config.ExposedPorts}}|{{.Config.StopSignal}}",
            &id,
        ],
    );
    assert_eq!(
        j.trim(),
        "{\"a\":\"1\",\"b\":\"x y\"}|{\"53/udp\":{},\"80/tcp\":{}}|SIGTERM"
    );
    assert!(ok(&home, &["inspect", "--type", "image", "bb:1"]).contains("\"Os\": \"linux\""));
    let hist = ok(&home, &["history", "bb:1"]);
    assert!(
        hist.contains("COPY busybox /bin/busybox") && hist.contains("<missing>"),
        "{hist}"
    );

    // save + load into another store.
    let tarfile = ctx.join("out.tar");
    ok(
        &home,
        &["save", "-o", tarfile.to_str().expect("utf8"), "bb:1"],
    );
    let home2 = folder("home-img2");
    let loaded = ok(&home2, &["load", "-i", tarfile.to_str().expect("utf8")]);
    assert!(loaded.contains("Loaded image: bb:1"), "{loaded}");
    assert_eq!(ok(&home2, &["images", "-q"]).trim(), id);

    // rmi: removing by ID with two names needs -f; removing a name leaves the other.
    let o = elfo(&home, &["rmi", &id]);
    assert!(!o.status.success(), "{}", describe(&o));
    let r = ok(&home, &["rmi", "reg.example:5000/team/bb:2"]);
    assert!(
        r.contains("Untagged: reg.example:5000/team/bb:2") && !r.contains("Deleted"),
        "{r}"
    );
    let r = ok(&home, &["rmi", "bb:1"]);
    assert!(r.contains("Deleted: sha256:"), "{r}");
    assert!(ok(&home, &["images", "-q"]).trim().is_empty());

    // import a rootfs tar with --change.
    let mut t = Vec::new();
    {
        let mut b = tar::Builder::new(&mut t);
        let mut h = tar::Header::new_ustar();
        h.set_size(2);
        h.set_mode(0o644);
        h.set_uid(0);
        h.set_gid(0);
        h.set_mtime(0);
        h.set_cksum();
        b.append_data(&mut h, "etc/motd", &b"hi"[..])
            .expect("append");
        b.finish().expect("finish");
    }
    std::fs::write(ctx.join("root.tar"), &t).expect("write tar");
    let imp = ok(
        &home,
        &[
            "import",
            "-c",
            "CMD [\"/x\"]",
            "-m",
            "from test",
            ctx.join("root.tar").to_str().expect("utf8"),
            "imp:1",
        ],
    );
    assert!(imp.starts_with("sha256:"), "{imp}");
    assert_eq!(
        ok(
            &home,
            &["image", "inspect", "-f", "{{.Config.Cmd}}", "imp:1"]
        )
        .trim(),
        "[/x]"
    );
}

#[test]
fn commit_keeps_the_files_of_the_container() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let (home, ctx) = (folder("home-cm"), folder("ctx-cm"));
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "bb", ctx.to_str().expect("utf8")]);
    ok(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "cc",
            "bb",
            "sh",
            "-c",
            "/bin/busybox mkdir /tmp; echo hi > /tmp/f; /bin/busybox sleep 60",
        ],
    );
    std::thread::sleep(std::time::Duration::from_secs(2));
    let id = ok(
        &home,
        &[
            "commit",
            "-m",
            "msg",
            "-a",
            "me",
            "-c",
            "CMD [\"echo\",\"x\"]",
            "cc",
            "cm:1",
        ],
    );
    assert!(id.starts_with("sha256:"), "{id}");
    ok(&home, &["rm", "-f", "cc"]);
    assert_eq!(
        ok(&home, &["run", "--rm", "cm:1", "cat", "/tmp/f"]).trim(),
        "hi"
    );
    assert_eq!(
        ok(
            &home,
            &[
                "image",
                "inspect",
                "-f",
                "{{.Author}} {{.Config.Cmd}}",
                "cm:1"
            ]
        )
        .trim(),
        "me [echo x]"
    );
}
