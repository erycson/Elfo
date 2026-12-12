//! Docker-style container commands: run flags, create/start/stop/kill/rm, ps -a, inspect, logs, wait.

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

fn text(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn image(home: &Path, ctx: &Path) -> bool {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return false;
    }
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("write");
    let o = elfo(home, &["build", "-t", "bb", ctx.to_str().expect("utf8")]);
    assert!(o.status.success(), "{}", describe(&o));
    true
}

#[test]
fn run_flags_exit_code_and_records() {
    let (home, ctx) = (folder("home-eng1"), folder("ctx-eng1"));
    if !image(&home, &ctx) {
        return;
    }
    let o = elfo(
        &home,
        &[
            "run",
            "--name",
            "a",
            "-e",
            "X=42",
            "bb",
            "sh",
            "-c",
            "echo v=$X; exit 3",
        ],
    );
    assert_eq!(o.status.code(), Some(3), "{}", describe(&o));
    assert!(text(&o).contains("v=42"), "{}", describe(&o));
    let ps = text(&elfo(&home, &["ps"]));
    assert!(
        !ps.contains(" a\n") && !ps.lines().skip(1).any(|l| l.ends_with('a')),
        "{ps}"
    );
    let all = text(&elfo(&home, &["ps", "-a"]));
    assert!(all.contains("Exited (3)"), "{all}");
    // A foreground run is also kept in the container log, as Docker does.
    let logs = text(&elfo(&home, &["logs", "a"]));
    assert!(logs.contains("v=42"), "logs: {logs:?}");
    let code = text(&elfo(&home, &["inspect", "-f", "{{.State.ExitCode}}", "a"]));
    assert_eq!(code.trim(), "3");
    let w = elfo(&home, &["wait", "a"]);
    assert_eq!(text(&w).trim(), "3");
    assert!(elfo(&home, &["rm", "a"]).status.success());
    assert!(!text(&elfo(&home, &["ps", "-a"])).contains("Exited"));
    let r = elfo(&home, &["run", "--rm", "--name", "b", "bb", "echo", "oi"]);
    assert!(text(&r).contains("oi"), "{}", describe(&r));
    assert!(!text(&elfo(&home, &["ps", "-a"])).contains(" b"));
}

#[test]
fn detached_lifecycle_logs_kill_restart() {
    let (home, ctx) = (folder("home-eng2"), folder("ctx-eng2"));
    if !image(&home, &ctx) {
        return;
    }
    let o = elfo(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "d",
            "bb",
            "sh",
            "-c",
            "echo up; /bin/busybox sleep 60",
        ],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let mut up = false;
    for _ in 0..40 {
        if text(&elfo(&home, &["logs", "d"])).contains("up") {
            up = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    assert!(up, "logs never showed the output");
    assert!(text(&elfo(&home, &["ps"])).contains("Up"));
    assert!(elfo(&home, &["kill", "d"]).status.success());
    std::thread::sleep(std::time::Duration::from_millis(1500));
    let all = text(&elfo(&home, &["ps", "-a"]));
    assert!(all.contains("Exited (137)"), "{all}");
    assert!(elfo(&home, &["start", "d"]).status.success());
    std::thread::sleep(std::time::Duration::from_millis(2000));
    assert!(text(&elfo(&home, &["ps"])).contains("Up"));
    assert!(elfo(&home, &["rm", "-f", "d"]).status.success());
    assert!(!text(&elfo(&home, &["ps", "-a"])).contains(" d"));
}

#[test]
fn exec_cp_diff_and_export() {
    let (home, ctx) = (folder("home-eng3"), folder("ctx-eng3"));
    if !image(&home, &ctx) {
        return;
    }
    let o = elfo(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "x",
            "bb",
            "sh",
            "-c",
            "/bin/busybox mkdir /tmp; echo hi > /tmp/a; /bin/busybox sleep 60",
        ],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let mut ready = false;
    for _ in 0..40 {
        let o = elfo(&home, &["exec", "x", "/bin/busybox", "cat", "/tmp/a"]);
        if text(&o).contains("hi") {
            ready = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    assert!(ready, "exec never saw the file the container wrote");
    // exit code and environment of the command
    let o = elfo(
        &home,
        &[
            "exec",
            "-e",
            "K=7",
            "x",
            "/bin/busybox",
            "sh",
            "-c",
            "echo k=$K; exit 5",
        ],
    );
    assert_eq!(o.status.code(), Some(5), "{}", describe(&o));
    assert!(text(&o).contains("k=7"));
    // diff
    let d = text(&elfo(&home, &["diff", "x"]));
    assert!(d.contains("A /tmp/a"), "{d}");
    // cp both ways
    let host = ctx.join("up.txt");
    std::fs::write(&host, "from-host").expect("write");
    let o = elfo(
        &home,
        &["cp", host.to_str().expect("utf8"), "x:/tmp/up.txt"],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let o = elfo(&home, &["exec", "x", "/bin/busybox", "cat", "/tmp/up.txt"]);
    assert_eq!(text(&o).trim(), "from-host");
    let out = ctx.join("down");
    let o = elfo(&home, &["cp", "x:/tmp", out.to_str().expect("utf8")]);
    assert!(o.status.success(), "{}", describe(&o));
    assert_eq!(
        std::fs::read_to_string(out.join("a"))
            .expect("copied")
            .trim(),
        "hi"
    );
    // export is a tar with the file
    let o = elfo(&home, &["export", "x"]);
    assert!(
        o.stdout.windows(5).any(|w| w == b"tmp/a"),
        "export has no /tmp/a"
    );
    assert!(elfo(&home, &["rm", "-f", "x"]).status.success());
}

#[test]
fn cpu_limits_are_real() {
    let (home, ctx) = (folder("home-eng-cpu"), folder("ctx-eng-cpu"));
    if !image(&home, &ctx) {
        return;
    }
    // Like Docker, CPUs that do not exist are refused.
    let o = elfo(&home, &["run", "--cpus", "9999", "bb", "true"]);
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("Range of CPUs"),
        "{}",
        describe(&o)
    );
    let o = elfo(&home, &["run", "--cpuset-cpus", "9999", "bb", "true"]);
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("Requested CPUs are not available"),
        "{}",
        describe(&o)
    );
    let o = elfo(
        &home,
        &["run", "--cpus", "1", "--cpu-quota", "5000", "bb", "true"],
    );
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("Conflicting options"),
        "{}",
        describe(&o)
    );
    // The same work takes much longer under a hard cap.
    let work = [
        "bb",
        "sh",
        "-c",
        "i=0; while [ $i -lt 30000 ]; do i=$((i+1)); done; echo done",
    ];
    let time = |extra: &[&str]| {
        let mut a = vec!["run", "--rm"];
        a.extend_from_slice(extra);
        a.extend_from_slice(&work);
        let t = std::time::Instant::now();
        let o = elfo(&home, &a);
        assert!(text(&o).contains("done"), "{}", describe(&o));
        t.elapsed()
    };
    let free = time(&[]);
    let capped = time(&["--cpus", "0.25"]);
    assert!(
        capped > free * 3 / 2,
        "a cap of 0.25 CPU should slow it down: free {free:?}, capped {capped:?}"
    );
    // Affinity and shares are accepted and the program still runs.
    let o = elfo(
        &home,
        &[
            "run",
            "--rm",
            "--cpuset-cpus",
            "0",
            "--cpu-shares",
            "512",
            "bb",
            "echo",
            "ok",
        ],
    );
    assert!(text(&o).contains("ok"), "{}", describe(&o));
}

#[test]
fn exec_interactive_streams_stdin() {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};
    let (home, ctx) = (folder("home-engin"), folder("ctx-engin"));
    if !image(&home, &ctx) {
        return;
    }
    let o = elfo(&home, &["run", "-d", "--name", "s", "bb", "sleep", "60"]);
    assert!(o.status.success(), "{}", describe(&o));
    for _ in 0..40 {
        if elfo(&home, &["exec", "s", "/bin/busybox", "true"])
            .status
            .success()
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_loader"))
        .args([
            "exec",
            "-i",
            "s",
            "/bin/busybox",
            "sh",
            "-c",
            "read a; echo first=$a; read b; echo second=$b",
        ])
        .env("ELFO_HOME", &home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = child.stdout.take().expect("stdout");
    stdin.write_all(b"one\n").expect("write");
    stdin.flush().expect("flush");
    // The command answers the first line while the input is still open.
    let mut got = String::new();
    let mut buf = [0u8; 64];
    let start = std::time::Instant::now();
    while !got.contains("first=one") {
        assert!(start.elapsed().as_secs() < 20, "no streaming: {got:?}");
        let n = stdout.read(&mut buf).expect("read");
        assert!(n > 0, "closed early: {got:?}");
        got.push_str(&String::from_utf8_lossy(&buf[..n]));
    }
    stdin.write_all(b"two\n").expect("write");
    drop(stdin);
    let mut rest = String::new();
    stdout.read_to_string(&mut rest).expect("read");
    assert!(rest.contains("second=two"), "{rest:?}");
    assert!(child.wait().expect("wait").success());
    let _ = elfo(&home, &["rm", "-f", "s"]);
}

#[test]
fn terminal_is_simulated_only_with_t() {
    let (home, ctx) = (folder("home-engtty"), folder("ctx-engtty"));
    if !image(&home, &ctx) {
        return;
    }
    let o = elfo(&home, &["run", "-d", "--name", "tt", "bb", "sleep", "60"]);
    assert!(o.status.success(), "{}", describe(&o));
    for _ in 0..40 {
        if elfo(&home, &["exec", "tt", "/bin/busybox", "true"])
            .status
            .success()
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    let with = elfo(&home, &["exec", "-t", "tt", "/bin/busybox", "tty"]);
    assert_eq!(String::from_utf8_lossy(&with.stdout).trim(), "/dev/pts/0");
    let stty = elfo(&home, &["exec", "-t", "tt", "/bin/busybox", "stty", "-a"]);
    let text = String::from_utf8_lossy(&stty.stdout).to_string();
    assert!(
        text.contains("intr = ^C") && text.contains("icanon"),
        "{text}"
    );
    let without = elfo(&home, &["exec", "tt", "/bin/busybox", "tty"]);
    assert!(!without.status.success());
    // Docker: -it needs a terminal on the input.
    let o = elfo(&home, &["exec", "-it", "tt", "/bin/busybox", "true"]);
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("the input device is not a TTY"),
        "{}",
        describe(&o)
    );
    let _ = elfo(&home, &["rm", "-f", "tt"]);
}

#[test]
fn stopped_container_keeps_its_layer() {
    let (home, ctx) = (folder("home-englayer"), folder("ctx-englayer"));
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(ctx.join("gone"), "old\n").expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY gone /opt/gone\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("write");
    let o = elfo(&home, &["build", "-t", "bb", ctx.to_str().expect("utf8")]);
    assert!(o.status.success(), "{}", describe(&o));
    let o = elfo(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "l",
            "bb",
            "sh",
            "-c",
            "/bin/busybox mkdir /data; echo kept > /data/f; /bin/busybox rm /opt/gone; /bin/busybox sleep 60",
        ],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let mut ready = false;
    for _ in 0..40 {
        let o = elfo(&home, &["exec", "l", "/bin/busybox", "cat", "/data/f"]);
        if text(&o).contains("kept") {
            ready = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    assert!(ready, "the container never wrote the file");
    assert!(elfo(&home, &["stop", "-t", "1", "l"]).status.success());
    // Stopped: the layer is read from the record.
    let diff = text(&elfo(&home, &["diff", "l"]));
    assert!(diff.contains("A /data/f"), "{diff}");
    assert!(diff.contains("D /opt/gone"), "{diff}");
    let out = elfo(&home, &["cp", "l:/data/f", "-"]);
    assert!(text(&out).contains("kept"), "{}", describe(&out));
    let tar = elfo(&home, &["export", "l"]).stdout;
    let all = String::from_utf8_lossy(&tar);
    assert!(all.contains("data/f") && all.contains("bin/busybox"));
    assert!(
        !all.contains("opt/gone"),
        "the deleted file is still exported"
    );
    // Written while stopped; kept for the next start.
    let note = home.join("note.txt");
    std::fs::write(&note, "inserted\n").expect("write");
    let o = elfo(
        &home,
        &["cp", note.to_str().expect("utf8"), "l:/data/n.txt"],
    );
    assert!(o.status.success(), "{}", describe(&o));
    assert!(text(&elfo(&home, &["diff", "l"])).contains("A /data/n.txt"));
    // `start` brings the files back.
    assert!(elfo(&home, &["start", "l"]).status.success());
    std::thread::sleep(std::time::Duration::from_millis(1500));
    let o = elfo(
        &home,
        &["exec", "l", "/bin/busybox", "cat", "/data/f", "/data/n.txt"],
    );
    let t = text(&o);
    assert!(
        t.contains("kept") && t.contains("inserted"),
        "{}",
        describe(&o)
    );
    let o = elfo(&home, &["exec", "l", "/bin/busybox", "ls", "/opt/gone"]);
    assert!(!o.status.success(), "the deleted file came back");
    // Killed without warning: what the container had written is still there.
    assert!(
        elfo(
            &home,
            &[
                "exec",
                "l",
                "/bin/busybox",
                "sh",
                "-c",
                "echo late > /data/late"
            ]
        )
        .status
        .success()
    );
    assert!(elfo(&home, &["kill", "l"]).status.success());
    std::thread::sleep(std::time::Duration::from_millis(500));
    let diff = text(&elfo(&home, &["diff", "l"]));
    assert!(diff.contains("A /data/late"), "{diff}");
    assert!(elfo(&home, &["rm", "-f", "l"]).status.success());
}
