//! volume, network, system, version, info and events.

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

fn fails(home: &Path, args: &[&str]) -> String {
    let o = elfo(home, args);
    assert!(
        !o.status.success(),
        "{args:?} should fail: {}",
        describe(&o)
    );
    String::from_utf8_lossy(&o.stderr).to_string()
}

fn image(home: &Path, tag: &str) {
    // Tests run at once, some with the same tag.
    let test = home.file_name().and_then(|n| n.to_str()).expect("utf8");
    let ctx = folder(&format!("ctx-{test}-{}", tag.replace(':', "-")));
    // Another test may be reading the same file: retry the copy.
    let mut tries = 0;
    while let Err(e) = std::fs::copy(fixture("alpine/busybox"), ctx.join("busybox")) {
        tries += 1;
        assert!(tries < 50, "copy: {e}");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("write");
    ok(home, &["build", "-t", tag, ctx.to_str().expect("utf8")]);
}

#[test]
fn volumes_life_cycle() {
    let home = folder("home-vol");
    let id = ok(&home, &["volume", "create", "--label", "team=a", "data"]);
    assert_eq!(id.trim(), "data");
    assert_eq!(
        ok(&home, &["volume", "create", "data"]).trim(),
        "data",
        "create is idempotent"
    );
    let anon = ok(&home, &["volume", "create"]);
    assert_eq!(anon.trim().len(), 64);
    let ls = ok(&home, &["volume", "ls"]);
    assert!(ls.starts_with("DRIVER"), "{ls}");
    assert!(ls.contains("local") && ls.contains("data"), "{ls}");
    assert_eq!(
        ok(&home, &["volume", "ls", "-q", "-f", "label=team=a"]).trim(),
        "data"
    );
    assert_eq!(
        ok(
            &home,
            &[
                "volume",
                "inspect",
                "-f",
                "{{.Labels.team}} {{.Driver}} {{.Scope}}",
                "data"
            ]
        )
        .trim(),
        "a local local"
    );
    let j = ok(&home, &["volume", "inspect", "data"]);
    assert!(
        j.contains("\"Mountpoint\"") && j.contains("\"CreatedAt\""),
        "{j}"
    );
    assert!(fails(&home, &["volume", "inspect", "nope"]).contains("no such volume"));
    assert!(fails(&home, &["volume", "rm", "nope"]).contains("no such volume"));
    // `prune` without -a only takes the anonymous ones.
    let p = ok(&home, &["volume", "prune", "-f"]);
    assert!(p.contains(anon.trim()) && !p.contains("data\n"), "{p}");
    assert!(p.contains("Total reclaimed space"), "{p}");
    assert_eq!(ok(&home, &["volume", "rm", "data"]).trim(), "data");
    assert!(ok(&home, &["volume", "ls", "-q"]).trim().is_empty());
}

#[test]
fn networks_names_and_events() {
    if !fixture("alpine/busybox").is_file() {
        return;
    }
    let home = folder("home-net");
    image(&home, "bb:1");
    let id = ok(
        &home,
        &["network", "create", "--label", "k=v", "--internal", "front"],
    );
    assert_eq!(id.trim().len(), 64);
    assert!(fails(&home, &["network", "create", "front"]).contains("already exists"));
    let ls = ok(&home, &["network", "ls"]);
    assert!(ls.starts_with("NETWORK ID"), "{ls}");
    for n in ["bridge", "host", "none", "front"] {
        assert!(ls.contains(n), "{ls}");
    }
    assert_eq!(
        ok(&home, &["network", "ls", "-q", "-f", "type=custom"]).trim(),
        &id.trim()[..12]
    );
    assert_eq!(
        ok(
            &home,
            &[
                "network",
                "inspect",
                "-f",
                "{{.Internal}} {{.Driver}} {{.Labels.k}}",
                "front"
            ]
        )
        .trim(),
        "true bridge v"
    );
    assert!(fails(&home, &["network", "rm", "bridge"]).contains("pre-defined"));
    assert!(
        fails(&home, &["run", "--network", "ghost", "bb:1", "true"])
            .contains("network ghost not found")
    );

    // Two containers on the same network see each other by name; a third, outside, does not.
    ok(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "web",
            "--network",
            "front",
            "--network-alias",
            "site",
            "bb:1",
            "sleep",
            "60",
        ],
    );
    ok(
        &home,
        &["run", "-d", "--name", "outsider", "bb:1", "sleep", "60"],
    );
    // The names come from the DNS server, as in Docker: /etc/hosts does not list the others.
    let resolve = |name: &str| {
        elfo(
            &home,
            &[
                "run",
                "--rm",
                "--network",
                "front",
                "bb:1",
                "nslookup",
                name,
            ],
        )
    };
    // Busybox exits 0 even without an address: check the answer after the server header instead.
    let has_address = |o: &Output| {
        out(o)
            .lines()
            .skip_while(|l| !l.is_empty())
            .any(|l| l.starts_with("Address"))
    };
    for name in ["web", "site"] {
        let o = resolve(name);
        assert!(o.status.success(), "{}", describe(&o));
        assert!(has_address(&o), "{}", describe(&o));
    }
    let o = resolve("outsider");
    assert!(!has_address(&o), "{}", describe(&o));
    let info = ok(&home, &["network", "inspect", "front"]);
    assert!(info.contains("\"Name\": \"web\""), "{info}");
    assert!(fails(&home, &["network", "rm", "front"]).contains("active endpoints"));

    // connect / disconnect on a running container.
    ok(&home, &["network", "create", "back"]);
    ok(
        &home,
        &["network", "connect", "--alias", "db", "back", "outsider"],
    );
    assert!(fails(&home, &["network", "connect", "back", "outsider"]).contains("already exists"));
    assert!(
        ok(
            &home,
            &["network", "inspect", "-f", "{{len .Containers}}", "back"]
        )
        .trim()
            == "1"
    );
    ok(&home, &["network", "disconnect", "back", "outsider"]);
    assert!(fails(&home, &["network", "disconnect", "back", "outsider"]).contains("not connected"));

    let ev = ok(&home, &["events", "--since", "1h", "--until", "0s"]);
    assert!(
        ev.contains("container create") && ev.contains("container start"),
        "{ev}"
    );
    assert!(
        ev.contains("network create") && ev.contains("network connect"),
        "{ev}"
    );
    let only = ok(
        &home,
        &[
            "system",
            "events",
            "--since",
            "1h",
            "--until",
            "0s",
            "-f",
            "type=network",
            "--format",
            "{{.Action}}",
        ],
    );
    assert!(
        only.lines()
            .all(|l| matches!(l, "create" | "connect" | "disconnect")),
        "{only}"
    );

    ok(&home, &["rm", "-f", "web", "outsider"]);
    ok(&home, &["network", "rm", "front", "back"]);
    ok(&home, &["network", "create", "idle"]);
    assert!(ok(&home, &["network", "prune", "-f"]).contains("idle"));
}

#[test]
fn system_version_info_df_prune() {
    if !fixture("alpine/busybox").is_file() {
        return;
    }
    let home = folder("home-sys");
    image(&home, "bb:1");
    let v = ok(&home, &["version", "-f", "{{.Server.Os}}/{{.Client.Arch}}"]);
    assert_eq!(v.trim(), "linux/amd64");
    assert!(ok(&home, &["version"]).starts_with("Client:"));
    let n = ok(
        &home,
        &["info", "-f", "{{.Images}} {{.OSType}} {{.Containers}}"],
    );
    assert_eq!(n.trim(), "1 linux 0");
    assert!(ok(&home, &["system", "info"]).contains("Server Version"));
    let df = ok(&home, &["system", "df"]);
    assert!(
        df.starts_with("TYPE") && df.contains("Images") && df.contains("Local Volumes"),
        "{df}"
    );
    ok(&home, &["create", "--name", "idle", "bb:1", "true"]);
    ok(&home, &["volume", "create"]);
    ok(&home, &["network", "create", "n1"]);
    let p = ok(&home, &["system", "prune", "-f", "--volumes"]);
    for s in [
        "Deleted Containers:",
        "Deleted Networks:",
        "n1",
        "Deleted Volumes:",
        "Total reclaimed space",
    ] {
        assert!(p.contains(s), "{s}: {p}");
    }
    assert!(ok(&home, &["ps", "-a", "-q"]).trim().is_empty());
}

#[test]
fn lifecycle_events_like_docker() {
    if !fixture("alpine/busybox").is_file() {
        return;
    }
    let home = folder("home-ev");
    image(&home, "bb:2");
    ok(&home, &["tag", "bb:2", "bb:3"]);
    ok(&home, &["create", "--name", "w", "bb:2", "sleep", "60"]);
    ok(&home, &["start", "w"]);
    let begin = std::time::Instant::now();
    while ok(&home, &["ps", "-q"]).trim().is_empty() {
        assert!(begin.elapsed().as_secs() < 60, "it never came up");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    ok(&home, &["pause", "w"]);
    ok(&home, &["unpause", "w"]);
    ok(&home, &["top", "w"]);
    ok(&home, &["exec", "w", "/bin/busybox", "true"]);
    ok(&home, &["update", "--restart", "no", "w"]);
    ok(&home, &["kill", "w"]);
    ok(&home, &["rename", "w", "w2"]);
    ok(&home, &["rmi", "bb:3"]);
    let ev = ok(&home, &["events", "--since", "1h", "--until", "0s"]);
    for a in [
        "container pause",
        "container unpause",
        "container top",
        "container exec_create",
        "container exec_start",
        "container exec_die",
        "container kill",
        "container update",
        "container rename",
        "image tag",
        "image delete",
    ] {
        assert!(ev.contains(a), "{a}\n{ev}");
    }
    ok(&home, &["rm", "-f", "w2"]);
}

#[test]
fn named_volume_gets_image_content_first_time() {
    if !fixture("alpine/busybox").is_file() {
        return;
    }
    let home = folder("home-copyup");
    let ctx = folder("ctx-copyup");
    let mut tries = 0;
    while let Err(e) = std::fs::copy(fixture("alpine/busybox"), ctx.join("busybox")) {
        tries += 1;
        assert!(tries < 50, "copy: {e}");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    std::fs::write(ctx.join("seed.txt"), "from-image").expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY seed.txt /data/seed.txt\nVOLUME /data\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "cu:1", ctx.to_str().expect("utf8")]);
    ok(&home, &["volume", "create", "v1"]);
    let a = ok(
        &home,
        &[
            "run",
            "--rm",
            "-v",
            "v1:/data",
            "cu:1",
            "cat",
            "/data/seed.txt",
        ],
    );
    assert_eq!(a.trim(), "from-image");
    // The content is now the volume's: a change survives and the image does not overwrite it.
    ok(
        &home,
        &[
            "run",
            "--rm",
            "-v",
            "v1:/data",
            "cu:1",
            "sh",
            "-c",
            "echo mine > /data/seed.txt",
        ],
    );
    let b = ok(
        &home,
        &[
            "run",
            "--rm",
            "-v",
            "v1:/data",
            "cu:1",
            "cat",
            "/data/seed.txt",
        ],
    );
    assert_eq!(b.trim(), "mine");
    // Anonymous volume of `VOLUME` also starts with the image's content.
    let c = ok(
        &home,
        &[
            "run",
            "--rm",
            "--name",
            "an",
            "cu:1",
            "cat",
            "/data/seed.txt",
        ],
    );
    assert_eq!(c.trim(), "from-image");
}

#[test]
fn anonymous_volumes_outlive_plain_rm_like_docker() {
    if !fixture("alpine/busybox").is_file() {
        return;
    }
    let home = folder("home-anonvol");
    image(&home, "bb:av");
    let anon = |home: &Path| -> Vec<String> {
        ok(home, &["volume", "ls", "-q"])
            .lines()
            .filter(|l| l.len() == 64)
            .map(str::to_string)
            .collect()
    };
    // `--rm` takes its anonymous volumes with it.
    ok(&home, &["run", "--rm", "-v", "/data", "bb:av", "true"]);
    assert!(anon(&home).is_empty(), "{:?}", anon(&home));
    // A plain `rm` keeps the volume (it shows up in `volume ls`); `rm -v` takes it.
    ok(
        &home,
        &["run", "--name", "k", "-v", "/data", "bb:av", "true"],
    );
    assert_eq!(anon(&home).len(), 1);
    ok(&home, &["rm", "k"]);
    let left = anon(&home);
    assert_eq!(left.len(), 1, "{left:?}");
    ok(&home, &["volume", "rm", &left[0]]);
    ok(
        &home,
        &["run", "--name", "k2", "-v", "/data", "bb:av", "true"],
    );
    assert_eq!(anon(&home).len(), 1);
    ok(&home, &["rm", "-v", "k2"]);
    assert!(anon(&home).is_empty());
    // In use by a container (stopped included) it cannot be removed.
    ok(
        &home,
        &["run", "--name", "k3", "-v", "/data", "bb:av", "true"],
    );
    let v = anon(&home);
    let e = fails(&home, &["volume", "rm", &v[0]]);
    assert!(e.contains("in use"), "{e}");
    ok(&home, &["rm", "-v", "k3"]);
}
