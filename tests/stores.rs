//! Local image store, `load`, named volume and Dockerfile `build`.

mod common;
use common::{InTime, describe, fixture};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn elfo(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(args)
        .env("ELFO_HOME", home)
        .output_in_time()
        .expect("run the loader")
}

fn folder(name: &str) -> PathBuf {
    let p = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("create the folder");
    p
}

fn text(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn dockerfile_scratch_load_and_run_by_name() {
    let home = folder("home");
    let ctx = folder("ctx");
    std::fs::copy(fixture("musl/hello"), ctx.join("hello")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY hello /bin/hello\nENTRYPOINT [\"/bin/hello\"]\n",
    )
    .expect("write");
    let tar = ctx.join("output.tar");
    let o = elfo(
        &home,
        &[
            "build",
            "-t",
            "hello:1",
            "-o",
            "type=image",
            "-o",
            // A bare path is a folder, as in buildx.
            &format!("type=docker,dest={}", tar.display()),
            ctx.to_str().expect("utf8"),
        ],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let o = elfo(&home, &["run", "hello:1"]);
    assert_eq!(text(&o), "Hello from musl static!\n", "{}", describe(&o));
    // Another store: the tar becomes an image with `load -t`.
    let other = folder("other");
    let o = elfo(&other, &["load", tar.to_str().expect("utf8"), "-t", "copy"]);
    assert!(o.status.success(), "{}", describe(&o));
    assert!(text(&elfo(&other, &["images"])).contains("copy"));
    let o = elfo(&other, &["run", "copy"]);
    assert_eq!(text(&o), "Hello from musl static!\n", "{}", describe(&o));
    for p in [home, ctx, other] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn dockerfile_with_run_and_stages() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let home = folder("home-run");
    let ctx = folder("ctx-run");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("msg.txt"),
        "from the context
",
    )
    .expect("write");
    std::fs::write(ctx.join("junk.log"), "x").expect("write");
    std::fs::write(ctx.join(".dockerignore"), "*.log\n").expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch AS base\nCOPY busybox /bin/busybox\nRUN [\"/bin/busybox\", \"mkdir\", \"-p\", \"/bin\"]\n\
         ARG WHO=world\nENV WHO=$WHO\nCOPY msg.txt /msg.txt\n\
         RUN [\"/bin/busybox\", \"sh\", \"-c\", \"/bin/busybox cp /msg.txt /copy.txt && /bin/busybox echo $WHO >> /copy.txt\"]\n\
         FROM scratch\nCOPY --from=base /bin/busybox /bin/busybox\nCOPY --from=base /copy.txt /copy.txt\n\
         ENTRYPOINT [\"/bin/busybox\"]\nCMD [\"cat\", \"/copy.txt\"]\n",
    )
    .expect("write");
    let o = elfo(
        &home,
        &[
            "build",
            "-t",
            "launched",
            "--build-arg",
            "WHO=Elfo",
            ctx.to_str().expect("utf8"),
        ],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let o = elfo(&home, &["run", "launched"]);
    assert_eq!(text(&o), "from the context\nElfo\n", "{}", describe(&o));
    // The .dockerignore applies: copying the ignored file fails.
    std::fs::write(ctx.join("Dockerfile"), "FROM scratch\nCOPY junk.log /x\n").expect("write");
    let o = elfo(
        &home,
        &["build", "-t", "failure", ctx.to_str().expect("utf8")],
    );
    assert!(!o.status.success());
    for p in [home, ctx] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn named_volume_persists_across_runs() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let home = folder("home-vol");
    let ctx = folder("ctx-vol");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("write");
    let o = elfo(&home, &["build", "-t", "bb", ctx.to_str().expect("utf8")]);
    assert!(o.status.success(), "{}", describe(&o));
    let compose = ctx.join("compose.yml");
    std::fs::write(
        &compose,
        "services:\n  a:\n    image: bb\n    volumes:\n      - data:/data\nvolumes:\n  data:\n",
    )
    .expect("write");
    let c = compose.to_str().expect("utf8");
    let o = elfo(
        &home,
        &["run", "-f", c, "sh", "-c", "echo stored > /data/x.txt"],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let o = elfo(&home, &["run", "-f", c, "cat", "/data/x.txt"]);
    assert_eq!(text(&o), "stored\n", "{}", describe(&o));
    assert!(home.join("volumes/data/x.txt").is_file());
    for p in [home, ctx] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn dockerfile_user_hits_permission_barrier() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let home = folder("home-user");
    let ctx = folder("ctx-user");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("passwd"),
        "root:x:0:0::/root:/bin/sh\napp:x:1000:1000::/home/app:/bin/sh\n",
    )
    .expect("write");
    std::fs::write(ctx.join("group"), "root:x:0:\napp:x:1000:\n").expect("write");
    std::fs::write(ctx.join("secret"), "root only\n").expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY passwd /etc/passwd\nCOPY group /etc/group\n\
         COPY secret /secret\nRUN [\"/bin/busybox\", \"chmod\", \"600\", \"/secret\"]\n\
         RUN [\"/bin/busybox\", \"mkdir\", \"-m\", \"755\", \"/data\"]\n\
         RUN [\"/bin/busybox\", \"mkdir\", \"-m\", \"1777\", \"/tmp\"]\n\
         USER app\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("write");
    let c = ctx.to_str().expect("utf8");
    let o = elfo(&home, &["build", "-t", "usr", c]);
    assert!(o.status.success(), "{}", describe(&o));
    let o = elfo(&home, &["run", "usr", "id", "-u"]);
    assert_eq!(text(&o), "1000\n", "{}", describe(&o));
    let o = elfo(&home, &["run", "usr", "id", "-g"]);
    assert_eq!(text(&o), "1000\n", "{}", describe(&o));
    let o = elfo(&home, &["run", "usr", "cat", "/secret"]);
    assert!(!o.status.success(), "{}", describe(&o));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("ermission denied"),
        "{}",
        describe(&o)
    );
    let o = elfo(&home, &["run", "usr", "touch", "/data/x"]);
    assert!(!o.status.success(), "{}", describe(&o));
    let o = elfo(
        &home,
        &[
            "run",
            "usr",
            "sh",
            "-c",
            "/bin/busybox touch /tmp/x && /bin/busybox ls -n /tmp/x",
        ],
    );
    assert!(text(&o).contains("1000"), "{}", describe(&o));
    for p in [home, ctx] {
        let _ = std::fs::remove_dir_all(p);
    }
}

/// What the machine names by the inode number of a file in memory (the address of a Unix socket)
/// is not one store's alone: containers of two stores must not count their files apart.
#[test]
fn files_in_memory_of_two_stores_get_different_numbers() {
    use std::io::{BufRead, Write};
    use std::process::Stdio;
    let busybox = fixture("alpine/busybox");
    if !busybox.exists() {
        eprintln!("skipping: run fixtures/alpine/fetch.ps1");
        return;
    }
    let homes = [folder("numbers-a"), folder("numbers-b")];
    let root = folder("numbers-root");
    std::fs::create_dir_all(root.join("bin")).expect("create the root");
    std::fs::copy(&busybox, root.join("bin/busybox")).expect("copy");
    let container = |home: &Path, line: &str| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_elfo"));
        c.env("ELFO_HOME", home)
            .env("ELFO_ROOT", &root)
            .env("ELFO_TMPFS", "/ram")
            .arg(root.join("bin/busybox"))
            .args(["sh", "-c", line]);
        c
    };
    let number = |line: &str| line.trim().parse::<u64>().expect("an inode number");
    // The first one stays while the second one runs, then makes another file.
    let mut first = container(
        &homes[0],
        ": > /ram/a; /bin/busybox stat -c %i /ram/a; read -t 60 go; \
         : > /ram/b; /bin/busybox stat -c %i /ram/b",
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .spawn_in_time()
    .expect("run the loader");
    let mut out = std::io::BufReader::new(first.stdout.take().expect("piped"));
    let mut next = || {
        let mut line = String::new();
        out.read_line(&mut line).expect("read");
        number(&line)
    };
    let before = next();
    // Longer than a count takes to pass another one that began later.
    std::thread::sleep(std::time::Duration::from_millis(200));
    let second = container(&homes[1], ": > /ram/a; /bin/busybox stat -c %i /ram/a")
        .output_in_time()
        .expect("run the loader");
    let other = number(&text(&second));
    first
        .stdin
        .take()
        .expect("piped")
        .write_all(b"go\n")
        .expect("write");
    let after = next();
    assert!(first.wait().expect("wait").success());
    assert!(before < other && other < after, "{before} {other} {after}");
    for p in homes.into_iter().chain([root]) {
        let _ = std::fs::remove_dir_all(p);
    }
}
