//! Image commands over the local store: images, tag, rmi, save/load, import, history, inspect, commit.

mod common;
use common::{InTime, describe, fixture};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn folder(name: &str) -> PathBuf {
    let p = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("create the folder");
    p
}

fn elfo(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(args)
        .env("ELFO_HOME", home)
        .stdin(Stdio::null())
        .output_in_time()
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
    // The archive is an OCI image layout as well, as Docker 25 writes it.
    let archive = std::fs::read(&tarfile).expect("read the archive");
    let text = String::from_utf8_lossy(&archive);
    for part in [
        "oci-layout",
        "index.json",
        "manifest.json",
        "repositories",
        "\"io.containerd.image.name\":\"docker.io/library/bb:1\"",
    ] {
        assert!(text.contains(part), "no {part} in the archive");
    }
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
    // The deadline is only a safety net.
    let begin = std::time::Instant::now();
    while elfo(&home, &["exec", "cc", "/bin/busybox", "cat", "/tmp/f"]).stdout != b"hi\n" {
        assert!(begin.elapsed().as_secs() < 60, "/tmp/f was never written");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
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

#[test]
fn build_flags_labels_tags_output_and_contexts() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let (home, ctx) = (folder("home-bf"), folder("ctx-bf"));
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nARG V=none\nLABEL v=$V\nCOPY busybox /bin/busybox\nCOPY --from=extra /note.txt /note.txt\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("write");
    let extra = folder("extra-bf");
    std::fs::write(extra.join("note.txt"), "named context").expect("write");
    let c = ctx.to_str().expect("utf8");
    let iid = ctx.join("iid");
    let o = elfo(
        &home,
        &[
            "build",
            "-q",
            "-t",
            "one:1",
            "--tag",
            "two:2",
            "--build-arg",
            "V=7",
            "--label",
            "extra=yes",
            "--build-context",
            &format!("extra={}", extra.display()),
            "--pull",
            "--no-cache",
            "--network",
            "none",
            "--platform",
            "linux/amd64",
            "--iidfile",
            iid.to_str().expect("utf8"),
            c,
        ],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let id = out(&o).trim().to_string();
    assert!(id.starts_with("sha256:"), "{id}");
    assert_eq!(std::fs::read_to_string(&iid).expect("iidfile"), id);
    assert_eq!(ok(&home, &["images", "-q"]).lines().count(), 2);
    let l = ok(
        &home,
        &["image", "inspect", "-f", "{{json .Config.Labels}}", "two:2"],
    );
    assert_eq!(l.trim(), "{\"v\":\"7\",\"extra\":\"yes\"}");
    assert_eq!(
        ok(&home, &["run", "--rm", "one:1", "cat", "/note.txt"]).trim(),
        "named context"
    );

    // Other architectures and unknown flags fail clearly.
    let o = elfo(&home, &["build", "--platform", "linux/arm64", "-t", "x", c]);
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("linux/amd64"));
    let o = elfo(&home, &["build", "--bogus", "-t", "x", c]);
    assert!(String::from_utf8_lossy(&o.stderr).contains("unknown flag"));

    // The result as a tar and as a folder; `image build` and `buildx build` are the same command.
    let t = ctx.join("o.tar");
    ok(
        &home,
        &[
            "image",
            "build",
            "-o",
            &format!("type=tar,dest={}", t.display()),
            "--build-context",
            &format!("extra={}", extra.display()),
            c,
        ],
    );
    // `type=tar` is the files of the image, not the image.
    let mut files = tar::Archive::new(std::fs::File::open(&t).expect("o.tar"));
    let names: Vec<String> = files
        .entries()
        .expect("entries")
        .map(|e| {
            e.expect("entry")
                .path()
                .expect("path")
                .display()
                .to_string()
        })
        .collect();
    assert!(names.iter().any(|n| n.ends_with("note.txt")), "{names:?}");
    assert!(
        !names.iter().any(|n| n.ends_with("manifest.json")),
        "{names:?}"
    );
    let dir = ctx.join("rootfs");
    ok(
        &home,
        &[
            "buildx",
            "build",
            "-o",
            &format!("type=local,dest={}", dir.display()),
            "--build-context",
            &format!("extra={}", extra.display()),
            c,
        ],
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("note.txt")).expect("note"),
        "named context"
    );

    // A tar file as the context.
    let mut raw = Vec::new();
    {
        let mut b = tar::Builder::new(&mut raw);
        for (name, data) in [
            ("Dockerfile", &b"FROM scratch\nCOPY a /a\n"[..]),
            ("a", &b"A"[..]),
        ] {
            let mut h = tar::Header::new_ustar();
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            h.set_uid(0);
            h.set_gid(0);
            h.set_mtime(0);
            h.set_cksum();
            b.append_data(&mut h, name, data).expect("append");
        }
        b.finish().expect("finish");
    }
    let tc = ctx.join("ctx.tar");
    std::fs::write(&tc, raw).expect("write");
    ok(
        &home,
        &["build", "-t", "fromtar", tc.to_str().expect("utf8")],
    );
    assert!(ok(&home, &["images", "fromtar"]).contains("fromtar"));
}

#[test]
fn dockerfile_heredoc_secret_chmod_exclude() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let (home, ctx) = (folder("home-df"), folder("ctx-df"));
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::create_dir_all(ctx.join("d")).expect("dir");
    std::fs::write(ctx.join("d/keep.txt"), "k").expect("write");
    std::fs::write(ctx.join("d/skip.log"), "s").expect("write");
    std::fs::write(
        ctx.join("pw.txt"),
        "s3cret
",
    )
    .expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY --chmod=755 busybox /bin/busybox\nCOPY --exclude=*.log d /d\nARG TARGETARCH\nCOPY <<EOF /hello.txt\nhi $TARGETARCH\nEOF
SHELL [\"/bin/busybox\", \"sh\", \"-c\"]\nRUN --mount=type=secret,id=pw while read l; do echo $l; done < /run/secrets/pw > /seen.txt\nRUN <<EOF\necho one > /one.txt\necho two >> /one.txt\nEOF\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("write");
    let pw = ctx.join("pw.txt");
    let o = elfo(
        &home,
        &[
            "build",
            "-t",
            "df:1",
            "--secret",
            &format!("id=pw,src={}", pw.display()),
            ctx.to_str().expect("utf8"),
        ],
    );
    assert!(o.status.success(), "{}", describe(&o));
    assert_eq!(
        ok(&home, &["run", "--rm", "df:1", "cat", "/seen.txt"]),
        "s3cret
"
    );
    assert_eq!(
        ok(&home, &["run", "--rm", "df:1", "cat", "/one.txt"]),
        "one\ntwo\n"
    );
    assert_eq!(
        ok(&home, &["run", "--rm", "df:1", "cat", "/hello.txt"]).trim(),
        "hi amd64"
    );
    assert_eq!(
        ok(&home, &["run", "--rm", "df:1", "ls", "/d"]).trim(),
        "keep.txt"
    );
    let o = elfo(&home, &["run", "--rm", "df:1", "ls", "/run/secrets"]);
    assert!(
        !o.status.success() || !out(&o).contains("pw"),
        "the secret stayed in the image"
    );
}

#[test]
fn a_new_volume_takes_the_owner_and_mode_of_the_image() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let (home, ctx) = (folder("home-volown"), folder("ctx-volown"));
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(ctx.join("f"), "x").expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY --chown=70:71 --chmod=750 f /data/f\nVOLUME /data\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("write");
    ok(
        &home,
        &["build", "-t", "own:1", ctx.to_str().expect("utf8")],
    );
    let shown = ok(
        &home,
        &["run", "--rm", "own:1", "stat", "-c", "%u:%g %a", "/data/f"],
    );
    assert_eq!(shown.trim(), "70:71 750");
    // /dev is the runtime's, not the image's: the same names as in Docker, even from scratch.
    let dev = ok(&home, &["run", "--rm", "own:1", "ls", "/dev"]);
    assert_eq!(
        dev.split_whitespace().collect::<Vec<_>>().join(" "),
        "core fd full mqueue null ptmx pts random shm stderr stdin stdout tty urandom zero"
    );
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&ctx);
}

/// A private mapping of an image file is a view of the unpacked image: it has to behave like any
/// other private mapping, and nothing of the rest of the image may show past the end of the file.
#[test]
fn private_mapping_of_an_image_file() {
    let (home, ctx) = (folder("home-map"), folder("ctx-map"));
    std::fs::copy(fixture("musl/imagemap"), ctx.join("imagemap")).expect("copy");
    let big: Vec<u8> = (0..200_123u32).map(|i| (i * 7 % 251) as u8).collect();
    std::fs::write(ctx.join("big.bin"), big).expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY imagemap /imagemap\nCOPY big.bin /big.bin\nENTRYPOINT [\"/imagemap\"]\n",
    )
    .expect("write");
    ok(
        &home,
        &["build", "-t", "map:1", ctx.to_str().expect("utf8")],
    );
    let text = ok(&home, &["run", "--rm", "map:1"]);
    assert!(
        text.contains("after_write ok") && !text.contains("FAILED"),
        "{text}"
    );
}

/// As in Docker: `run <image>` without options also leaves a container behind, and a volume
/// mounted with `nocopy` does not get the image's content.
#[test]
fn plain_run_and_nocopy() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let (home, ctx) = (folder("home-plain"), folder("ctx-plain"));
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /data/file\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("write");
    ok(
        &home,
        &["build", "-t", "plain:1", ctx.to_str().expect("utf8")],
    );
    assert_eq!(ok(&home, &["run", "plain:1", "echo", "hi"]), "hi\n");
    assert_eq!(
        ok(&home, &["ps", "-a", "--format", "{{.Image}}"]),
        "plain:1\n"
    );
    let ls = |volume: &str| {
        ok(
            &home,
            &["run", "--rm", "-v", volume, "plain:1", "ls", "/data"],
        )
    };
    assert_eq!(ls("copied:/data"), "file\n");
    assert_eq!(ls("empty:/data:nocopy"), "");
    let mount = "type=volume,source=empty2,target=/data,volume-nocopy";
    assert_eq!(
        ok(
            &home,
            &["run", "--rm", "--mount", mount, "plain:1", "ls", "/data"]
        ),
        ""
    );
}

#[test]
fn check_and_call_answer_without_building() {
    let (home, ctx) = (folder("home-ck"), folder("ctx-ck"));
    std::fs::write(
        ctx.join("Dockerfile"),
        "ARG V=1\n# App the only one\nFROM scratch as App\nMAINTAINER me\n",
    )
    .expect("write");
    let c = ctx.to_str().expect("utf8");
    let o = elfo(&home, &["build", "--check", c]);
    assert_eq!(o.status.code(), Some(1), "{}", describe(&o));
    for rule in ["FromAsCasing", "StageNameCasing", "MaintainerDeprecated"] {
        assert!(out(&o).contains(rule), "{}", describe(&o));
    }
    assert!(ok(&home, &["build", "--call=targets", c]).contains("the only one"));
    assert!(ok(&home, &["build", "--call=outline", c]).contains("BUILD ARG"));
    assert_eq!(ok(&home, &["images", "-q"]), "");
    // The same checks end a build when the directive says so.
    std::fs::write(
        ctx.join("Dockerfile"),
        "# check=error=true\nFROM scratch\nMAINTAINER me\n",
    )
    .expect("write");
    let o = elfo(&home, &["build", "-t", "x", c]);
    assert!(!o.status.success(), "{}", describe(&o));
    assert!(String::from_utf8_lossy(&o.stderr).contains("lint violation"));
}

#[test]
fn entitlements_devices_and_an_oci_layout_context() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let (home, ctx) = (folder("home-al"), folder("ctx-al"));
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\n\
         RUN --security=insecure --device=vendor.com/none [\"/bin/busybox\",\"true\"]\n",
    )
    .expect("write");
    let c = ctx.to_str().expect("utf8");
    let o = elfo(&home, &["build", "-t", "x", c]);
    assert!(String::from_utf8_lossy(&o.stderr).contains("security.insecure"));
    let layout = ctx.join("layout.tar");
    ok(
        &home,
        &[
            "build",
            "-t",
            "base:1",
            "--allow",
            "security.insecure",
            "--allow",
            "device",
            c,
        ],
    );
    let oci = format!("type=oci,dest={}", layout.display());
    ok(
        &home,
        &[
            "build",
            "-o",
            &oci,
            "--allow",
            "security.insecure",
            "--allow",
            "device",
            c,
        ],
    );
    let dir = folder("layout-al");
    tar::Archive::new(std::fs::File::open(&layout).expect("open"))
        .unpack(&dir)
        .expect("unpack");
    ok(&home, &["rmi", "base:1"]);
    let user = folder("user-al");
    std::fs::write(
        user.join("Dockerfile"),
        "FROM base\nRUN [\"/bin/busybox\",\"true\"]\n",
    )
    .expect("write");
    ok(
        &home,
        &[
            "build",
            "-t",
            "over:1",
            "--build-context",
            &format!("base=oci-layout://{}", dir.display()),
            user.to_str().expect("utf8"),
        ],
    );
}

#[test]
fn an_image_with_no_name_is_kept_as_docker_keeps_it() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let (home, ctx) = (folder("home-none"), folder("ctx-none"));
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    let write = |word: &str| {
        let text = format!(
            "FROM scratch\nCOPY busybox /bin/busybox\nCMD [\"/bin/busybox\",\"echo\",\"{word}\"]\n"
        );
        std::fs::write(ctx.join("Dockerfile"), text).expect("write");
    };
    let context = ctx.to_str().expect("utf8");
    let dangling = || ok(&home, &["images", "-q", "-f", "dangling=true"]);
    // Built without -t: no name, run by ID.
    write("one");
    ok(&home, &["build", "-q", context]);
    let one = dangling().trim().to_string();
    assert!(ok(&home, &["images"]).contains("<none>"));
    assert_eq!(ok(&home, &["run", "--rm", &one]).trim(), "one");
    // A name given to it takes the place of having none.
    ok(&home, &["tag", &one, "named:1"]);
    assert_eq!(dangling(), "");
    // A name that moves to another image leaves the one it had.
    write("two");
    ok(&home, &["build", "-q", "-t", "named:1", context]);
    assert_eq!(dangling().trim(), one);
    let pruned = ok(&home, &["image", "prune", "-f"]);
    assert!(pruned.contains("Deleted: sha256:"), "{pruned}");
    assert_eq!(dangling(), "");
    assert_eq!(ok(&home, &["run", "--rm", "named:1"]).trim(), "two");
    // Saved and loaded without a name, then removed by ID.
    write("three");
    ok(&home, &["build", "-q", context]);
    let three = dangling().trim().to_string();
    let tar = ctx.join("none.tar");
    let tar = tar.to_str().expect("utf8");
    ok(&home, &["save", "-o", tar, &three]);
    let removed = ok(&home, &["rmi", &three]);
    assert!(
        removed.starts_with("Deleted: sha256:") && !removed.contains("Untagged"),
        "{removed}"
    );
    assert!(ok(&home, &["load", "-i", tar]).starts_with("Loaded image ID: sha256:"));
    assert_eq!(dangling().trim(), three);
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&ctx);
}

/// The pages the loader patched are shared by the processes that map the same code, and still each
/// process's own to change, unmap and fork.
#[test]
fn mapped_code_is_shared_and_private() {
    let (home, ctx) = (folder("home-code"), folder("ctx-code"));
    std::fs::copy(fixture("musl/codepages"), ctx.join("codepages")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY codepages /codepages\n",
    )
    .expect("write");
    ok(
        &home,
        &["build", "-t", "code:1", ctx.to_str().expect("utf8")],
    );
    for limit in [&[][..], &["-m", "512m"]] {
        let args = [&["run", "--rm"], limit, &["code:1", "/codepages"]].concat();
        assert_eq!(ok(&home, &args), "ok\n", "{limit:?}");
    }
    for dir in [home, ctx] {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// A `RUN` whose process dies in the loader, with another left running that holds its output: the
/// build fails and says so, and does not wait for what is left.
#[test]
fn a_run_that_dies_fails_the_build() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let (home, ctx) = (folder("home-dies"), folder("ctx-dies"));
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nRUN [\"/bin/busybox\",\"sh\",\"-c\",\
         \"/bin/busybox sleep 120 & (/bin/busybox true; echo on); exit $?\"]\n",
    )
    .expect("write");
    for progress in ["plain", "quiet"] {
        let start = std::time::Instant::now();
        let o = Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(["build", "-t", "dies", "--progress", progress])
            .arg(&ctx)
            .env("ELFO_HOME", &home)
            .env("ELFO_DIE_IN_FORK", "1")
            .stdin(Stdio::null())
            .output_in_time()
            .expect("run the loader");
        assert_eq!(o.status.code(), Some(1), "{progress}: {}", describe(&o));
        let error = String::from_utf8_lossy(&o.stderr);
        assert!(
            error.contains("did not complete successfully: exit code: 134"),
            "{progress}: {error}"
        );
        assert!(start.elapsed().as_secs() < 60, "it waited for the sleep");
    }
}
