//! Docker-style container commands: run flags, create/start/stop/kill/rm, ps -a, inspect, logs, wait.

use std::os::windows::process::CommandExt;

/// Children that must never put a console window on the screen.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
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

fn text(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

/// Runs the command again until `ready` accepts its output: what a container started in the
/// background serves is there when it is there. The deadline is only a safety net.
fn until(home: &Path, args: &[&str], ready: impl Fn(&Output) -> bool) -> Output {
    let begin = std::time::Instant::now();
    loop {
        let o = elfo(home, args);
        if ready(&o) || begin.elapsed().as_secs() >= 60 {
            return o;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// The process that keeps container `name`: the one the registry knows it by.
fn launcher(home: &Path, name: &str) -> u32 {
    let line = format!("name={name}");
    std::fs::read_dir(home.join("run"))
        .expect("registry")
        .flatten()
        .find(|e| std::fs::read_to_string(e.path()).is_ok_and(|t| t.lines().any(|l| l == line)))
        .and_then(|e| e.file_name().to_str()?.parse().ok())
        .expect("a running container")
}

fn taskkill(pid: &str) {
    let killed = Command::new("taskkill")
        .args(["/F", "/PID", pid])
        .stdin(Stdio::null())
        .output_in_time()
        .expect("taskkill");
    assert!(killed.status.success(), "{}", describe(&killed));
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
    assert_eq!(text(&elfo(&home, &["wait", "d"])), "137\n");
    let all = text(&elfo(&home, &["ps", "-a"]));
    assert!(all.contains("Exited (137)"), "{all}");
    assert!(elfo(&home, &["start", "d"]).status.success());
    // The second run announces itself in the same log.
    let begin = std::time::Instant::now();
    while text(&elfo(&home, &["logs", "d"])).matches("up").count() < 2 {
        assert!(begin.elapsed().as_secs() < 60, "it never ran again");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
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

/// The environment a command gets, straight from `exec`, is a plain list: what the command
/// changes in it reaches what it runs, also after it wrote a title over its arguments.
#[test]
fn exec_gives_a_plain_environment_and_a_stack_of_its_own() {
    let (home, ctx) = (folder("home-eng-env"), folder("ctx-eng-env"));
    if !fixture("alpine/busybox").is_file() {
        return;
    }
    for f in ["alpine/busybox", "musl/environ"] {
        let name = f.rsplit('/').next().expect("name");
        std::fs::copy(fixture(f), ctx.join(name)).expect("copy");
    }
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\nCOPY environ /bin/environ\n\
         ENV PATH=/of/the/image:/bin KEPT=1 GONE=1\nCMD [\"/bin/busybox\", \"sleep\", \"120\"]\n",
    )
    .expect("write");
    let o = elfo(&home, &["build", "-t", "env", ctx.to_str().expect("utf8")]);
    assert!(o.status.success(), "{}", describe(&o));
    let file = ctx.join("vars");
    std::fs::write(&file, "FILE=file\nBOTH=file\n").expect("write");
    let file = file.to_str().expect("utf8");

    let check = |o: &Output, path: &str, gone: bool| {
        assert_eq!(o.status.code(), Some(0), "{}", describe(o));
        let all = text(o);
        let list = all.rsplit("after:\n").next().expect("list");
        let mut keys: Vec<_> = list.lines().filter_map(|l| l.split('=').next()).collect();
        let count = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), count, "a name twice: {all}");
        let has = |line: &str| list.lines().any(|l| l == line);
        assert!(has(&format!("PATH={path}")) && has("KEPT=1"), "{all}");
        assert!(has("BOTH=flag") && has("FILE=file"), "{all}");
        assert_eq!(has("GONE=1"), !gone, "{all}");
    };
    let flags = ["--env-file", file, "-e", "BOTH=flag"];
    let with = |head: &[&str], tail: &[&str]| elfo(&home, &[head, &flags[..], tail].concat());
    let run = |tail: &[&str]| with(&["run", "--rm"], &[&["env"][..], tail].concat());
    let exec = |tail: &[&str]| with(&["exec"], &[&["v"][..], tail].concat());

    let o = elfo(&home, &["run", "-d", "--name", "v", "env"]);
    assert!(o.status.success(), "{}", describe(&o));
    for way in [&run as &dyn Fn(&[&str]) -> Output, &exec] {
        check(&way(&["environ"]), "/of/the/image:/bin", false);
        check(&way(&["environ", "stretch"]), "/of/the/script:/bin", true);
        // Under a shell too, where memory of the container came right after the stack.
        for around in [
            &["environ", "around"][..],
            &["sh", "-c", "environ around; exit $?"],
        ] {
            let o = way(around);
            assert_eq!(text(&o), "below 0 above 0 far 0\n", "{}", describe(&o));
        }
    }
    // One that writes past its stack ends alone.
    for _ in 0..5 {
        let o = exec(&["environ", "past"]);
        assert_eq!(o.status.code(), Some(139), "{}", describe(&o));
    }
    let up = text(&elfo(&home, &["inspect", "-f", "{{.State.Status}}", "v"]));
    assert_eq!(up.trim(), "running");
    assert!(elfo(&home, &["rm", "-f", "v"]).status.success());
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
    // Neither makes a container, and `run` ends with 125 whatever the reason.
    for detached in ["-d", "-i"] {
        for (flags, said) in [
            (
                ["--rm", "--restart=always"],
                "Conflicting options: --restart and --rm",
            ),
            (
                ["--no-healthcheck", "--health-cmd=true"],
                "--no-healthcheck conflicts with --health-* options",
            ),
            (["--network=nowhere", "--init"], "network nowhere not found"),
        ] {
            let args = [&["run", detached, "--name", "refused"][..], &flags].concat();
            let o = elfo(&home, &[&args[..], &["bb", "true"]].concat());
            let err = String::from_utf8_lossy(&o.stderr);
            assert!(err.contains(said), "{}", describe(&o));
            assert_eq!(o.status.code(), Some(125), "{}", describe(&o));
        }
    }
    assert!(!elfo(&home, &["inspect", "refused"]).status.success());
    // The same work takes much longer under a hard cap. A few seconds of it are enough: an
    // iteration of the shell loop costs a few microseconds, so it takes many of them to be far
    // above the start of the container.
    let work = [
        "bb",
        "sh",
        "-c",
        "i=0; while [ $i -lt 800000 ]; do i=$((i+1)); done; echo done",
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
    // Measured again when the other tests took the processors during the free run.
    let mut times = Vec::new();
    let slowed = (0..3).any(|_| {
        let (free, capped) = (time(&[]), time(&["--cpus", "0.25"]));
        times.push((free, capped));
        capped > free * 2
    });
    assert!(
        slowed,
        "a cap of 0.25 CPU should slow it down (free, capped): {times:?}"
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
    let mut child = Command::new(env!("CARGO_BIN_EXE_elfo"))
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
        .spawn_in_time()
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
    // Also with nobody to look at it.
    let script = "/bin/busybox tty > /tty.new; /bin/busybox mv /tty.new /tty";
    let o = elfo(
        &home,
        &["exec", "-dt", "tt", "/bin/busybox", "sh", "-c", script],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let begin = std::time::Instant::now();
    loop {
        let o = elfo(&home, &["exec", "tt", "/bin/busybox", "cat", "/tty"]);
        if o.status.success() {
            assert_eq!(o.stdout.trim_ascii(), b"/dev/pts/0");
            break;
        }
        assert!(begin.elapsed().as_secs() < 60, "{}", describe(&o));
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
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
    let diff = elfo(&home, &["diff", "l"]);
    assert!(text(&diff).contains("A /data/f"), "{}", describe(&diff));
    assert!(text(&diff).contains("D /opt/gone"), "{}", describe(&diff));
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
    let o = until(
        &home,
        &["exec", "l", "/bin/busybox", "cat", "/data/f", "/data/n.txt"],
        |o| o.status.success(),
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

#[test]
fn cgroup_limits_are_real() {
    let (home, ctx) = (folder("home-englim"), folder("ctx-englim"));
    if !image(&home, &ctx) {
        return;
    }
    let err = |o: &Output| String::from_utf8_lossy(&o.stderr).to_string();
    // Errors as the Docker daemon gives them.
    let o = elfo(&home, &["run", "--memory-swap", "100m", "bb", "true"]);
    assert!(
        err(&o).contains("always set the Memory limit"),
        "{}",
        describe(&o)
    );
    let o = elfo(
        &home,
        &["run", "-m", "100m", "--memory-swap", "50m", "bb", "true"],
    );
    assert!(err(&o).contains("Minimum memoryswap"), "{}", describe(&o));
    let o = elfo(
        &home,
        &[
            "run",
            "-m",
            "10m",
            "--memory-reservation",
            "20m",
            "bb",
            "true",
        ],
    );
    assert!(err(&o).contains("memory reservation"), "{}", describe(&o));
    let o = elfo(&home, &["run", "--oom-score-adj", "5000", "bb", "true"]);
    assert!(err(&o).contains("oom score adj"), "{}", describe(&o));
    let o = elfo(&home, &["run", "--blkio-weight", "5", "bb", "true"]);
    assert!(err(&o).contains("blkio weight"), "{}", describe(&o));
    let o = elfo(&home, &["run", "--cpuset-mems", "3", "bb", "true"]);
    assert!(
        err(&o).contains("memory nodes are not available"),
        "{}",
        describe(&o)
    );
    // ulimits: getrlimit, /proc/self/limits and the descriptor table.
    let o = elfo(
        &home,
        &[
            "run",
            "--ulimit",
            "nofile=20:30",
            "--oom-score-adj",
            "300",
            "-m",
            "64m",
            "--pids-limit",
            "50",
            "--device-read-bps",
            "/dev/sda:1mb",
            "--shm-size",
            "1m",
            "bb",
            "sh",
            "-c",
            "B=/bin/busybox; ulimit -n; ulimit -Hn; $B cat /proc/self/limits;              $B cat /proc/self/oom_score_adj; $B cat /sys/fs/cgroup/memory.max;              $B cat /sys/fs/cgroup/pids.max; $B cat /sys/fs/cgroup/io.max;              $B dd if=/dev/zero of=/dev/shm/big bs=1000 count=2000 2>/dev/null; echo shm=$?;              echo 100 > /proc/self/oom_score_adj; echo oom=$?",
        ],
    );
    let t = text(&o);
    assert!(o.status.success(), "{}", describe(&o));
    assert!(t.starts_with("20\n30\n"), "{t}");
    assert!(t.contains("Max open files            20"), "{t}");
    assert!(t.contains("\n300\n67108864\n50\n"), "{t}");
    assert!(t.contains("rbps=1048576"), "{t}");
    assert!(t.contains("shm=1"), "{t}");
    assert!(t.contains("oom=1"), "{t}");
}

/// What a process had when it ended counts in the peak on top of what the others have, also where
/// the limit is shared among them and its part is a small one.
#[test]
fn the_peak_counts_what_a_part_of_the_limit_kept_out() {
    let (home, ctx) = (folder("home-engpeak"), folder("ctx-engpeak"));
    if !image(&home, &ctx) {
        return;
    }
    let script = "B=/bin/busybox; for i in 1 2 3 4 5 6 7 8 9 10; do $B sleep 20 & done; $B sleep 1; \
                  $B cat /sys/fs/cgroup/memory.current; \
                  $B dd if=/dev/zero of=/dev/null bs=100M count=1 2>/dev/null; \
                  $B cat /sys/fs/cgroup/memory.peak";
    for (limit, most) in [(&["-m", "110m"][..], Some(110 << 20)), (&[], None)] {
        let mut all = vec!["run", "--rm"];
        all.extend(limit);
        all.extend(["bb", "sh", "-c", script]);
        let o = elfo(&home, &all);
        let numbers: Vec<u64> = text(&o).lines().filter_map(|l| l.parse().ok()).collect();
        let &[before, peak] = &numbers[..] else {
            panic!("{}", describe(&o));
        };
        // The processes that count it have some of their own.
        let least = (before + (95 << 20)).min(most.unwrap_or(u64::MAX) - (4 << 20));
        assert!(peak >= least, "{}", describe(&o));
        assert!(most.is_none_or(|m| peak <= m), "{}", describe(&o));
    }
}

/// The memory files of the cgroup: what a process that ended had shows in the peak, with and
/// without a limit, and the other files are those of a cgroup nothing happened to.
#[test]
fn the_memory_files_of_the_cgroup_tell_what_was_used() {
    let (home, ctx) = (folder("home-engmem"), folder("ctx-engmem"));
    if !image(&home, &ctx) {
        return;
    }
    let script = "B=/bin/busybox; cd /sys/fs/cgroup; \
                  $B dd if=/dev/zero of=/dev/null bs=100M count=1 2>/dev/null; \
                  for f in memory.*; do echo \"= $f\"; $B cat $f; done";
    for (limit, max) in [(&[][..], "max"), (&["-m", "256m"], "268435456")] {
        let mut all = vec!["run", "--rm"];
        all.extend(limit);
        all.extend(["bb", "sh", "-c", script]);
        let o = elfo(&home, &all);
        let t = text(&o);
        let files: std::collections::BTreeMap<&str, &str> = t
            .split("= ")
            .filter_map(|f| f.split_once('\n'))
            .map(|(name, text)| (name, text.trim_end()))
            .collect();
        let number = |f: &str| files[f].parse::<u64>().expect(f);
        let (peak, now) = (number("memory.peak"), number("memory.current"));
        // With a limit too, where a process first gets a part of it and may end before it gets more.
        assert!(peak > 100 << 20 && peak <= 256 << 20, "{t}");
        assert!(now > 0 && now < 50 << 20, "{t}");
        assert_eq!(files["memory.max"], max, "{t}");
        for (file, content) in [
            ("memory.min", "0"),
            ("memory.low", "0"),
            ("memory.high", "max"),
            ("memory.oom.group", "0"),
            ("memory.swap.current", "0"),
            ("memory.swap.peak", "0"),
            ("memory.swap.high", "max"),
            ("memory.swap.max", max),
            ("memory.swap.events", "high 0\nmax 0\nfail 0"),
            (
                "memory.events",
                "low 0\nhigh 0\nmax 0\noom 0\noom_kill 0\noom_group_kill 0",
            ),
        ] {
            assert_eq!(files[file], content, "{file}: {t}");
        }
        assert_eq!(files["memory.events.local"], files["memory.events"]);
        let stat = |key: &str| {
            files["memory.stat"]
                .lines()
                .find_map(|l| l.strip_prefix(key)?.trim().parse::<u64>().ok())
                .expect(key)
        };
        assert!(stat("anon ") + stat("file ") < 50 << 20, "{t}");
        assert!(stat("pgfault ") > (100 << 20) / 4096, "{t}");
    }
}

#[test]
fn update_reaches_the_running_container_and_inspect_shows_limits() {
    let (home, ctx) = (folder("home-engupd"), folder("ctx-engupd"));
    if !image(&home, &ctx) {
        return;
    }
    let o = elfo(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "u",
            "-m",
            "64m",
            "--ulimit",
            "nofile=100:200",
            "--shm-size",
            "2m",
            "bb",
            "sleep",
            "60",
        ],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let cgroup = |file: &str| {
        text(&elfo(
            &home,
            &[
                "exec",
                "u",
                "/bin/busybox",
                "cat",
                &format!("/sys/fs/cgroup/{file}"),
            ],
        ))
    };
    let mut ready = false;
    for _ in 0..40 {
        if cgroup("memory.max").trim() == "67108864" {
            ready = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    assert!(ready, "the container never showed its limits");
    let host = |f: &str| text(&elfo(&home, &["inspect", "-f", f, "u"]));
    assert_eq!(host("{{.HostConfig.Memory}}").trim(), "67108864");
    assert_eq!(host("{{.HostConfig.ShmSize}}").trim(), "2097152");
    assert!(host("{{json .HostConfig.Ulimits}}").contains("nofile"));
    // Docker refuses what the daemon refuses.
    let o = elfo(&home, &["update", "--memory-swap", "10m", "u"]);
    assert!(!o.status.success(), "{}", describe(&o));
    let o = elfo(&home, &["update", "-m", "128m", "--pids-limit", "40", "u"]);
    assert!(o.status.success(), "{}", describe(&o));
    let mut updated = false;
    for _ in 0..40 {
        if cgroup("memory.max").trim() == "134217728" && cgroup("pids.max").trim() == "40" {
            updated = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    assert!(updated, "the update did not reach the container");
    assert_eq!(host("{{.HostConfig.Memory}}").trim(), "134217728");
    let _ = elfo(&home, &["rm", "-f", "u"]);
}

/// The first process ends as the command of an `exec` lets go of a pipe, which it does by ending:
/// what it wrote and its code get to who asked, although the container is gone at once.
#[test]
fn an_exec_that_ends_its_container_says_how_it_ended() {
    let (home, ctx) = (folder("home-engend"), folder("ctx-engend"));
    if !image(&home, &ctx) {
        return;
    }
    let first = "busybox mkfifo /f; read x </f; exit 5";
    for _ in 0..8 {
        let o = elfo(
            &home,
            &[
                "run", "-d", "--rm", "--name", "ends", "bb", "sh", "-c", first,
            ],
        );
        assert!(o.status.success(), "{}", describe(&o));
        let there = ["exec", "ends", "/bin/busybox", "test", "-e", "/f"];
        assert!(
            until(&home, &there, |o| o.status.success())
                .status
                .success()
        );
        let last = "exec 3>/f; echo bye; exit 7";
        let o = elfo(&home, &["exec", "ends", "/bin/busybox", "sh", "-c", last]);
        assert_eq!(
            (o.status.code(), text(&o).as_str()),
            (Some(7), "bye\n"),
            "{}",
            describe(&o)
        );
        // Gone, name and all, before the next one takes it.
        until(&home, &["ps", "-aq"], |o| text(o).is_empty());
    }
}

/// A `--rm` container goes when it ends, not when `restart` ends one of its runs.
#[test]
fn restart_keeps_a_container_that_is_removed_at_its_end() {
    let (home, ctx) = (folder("home-engrr"), folder("ctx-engrr"));
    if !image(&home, &ctx) {
        return;
    }
    let o = elfo(
        &home,
        &[
            "run",
            "-d",
            "--rm",
            "--name",
            "again",
            "bb",
            "sh",
            "-c",
            // It outlives the `exec` that makes /end, which would end with it.
            "busybox echo run >>/runs; while [ ! -e /end ]; do busybox sleep 0.1; done; \
             busybox sleep 2",
        ],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let id = |home: &Path| text(&elfo(home, &["inspect", "-f", "{{.Id}}", "again"]));
    let first = id(&home);
    for runs in 2..4 {
        let o = elfo(&home, &["restart", "-t", "1", "again"]);
        assert!(o.status.success(), "{}", describe(&o));
        // The same container, with what its last run wrote.
        assert_eq!(id(&home), first);
        let o = until(
            &home,
            &["exec", "again", "/bin/busybox", "cat", "/runs"],
            |o| text(o).lines().count() == runs,
        );
        assert_eq!(text(&o), "run\n".repeat(runs), "{}", describe(&o));
    }
    let o = elfo(&home, &["exec", "again", "/bin/busybox", "touch", "/end"]);
    assert!(o.status.success(), "{}", describe(&o));
    let o = until(&home, &["ps", "-aq"], |o| text(o).is_empty());
    assert_eq!(text(&o), "", "the container stayed after its end");
}

#[test]
fn nproc_and_io_rate_limits_are_enforced() {
    let (home, ctx) = (folder("home-engnp"), folder("ctx-engnp"));
    if !image(&home, &ctx) {
        return;
    }
    // One task only: the shell of a user cannot start another; root is not held to it.
    let o = elfo(
        &home,
        &[
            "run",
            "--ulimit",
            "nproc=1",
            "-u",
            "1000",
            "bb",
            "sh",
            "-c",
            "/bin/busybox true; echo rc=$?",
        ],
    );
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("Resource temporarily unavailable"),
        "{}",
        describe(&o)
    );
    let o = elfo(
        &home,
        &[
            "run",
            "--ulimit",
            "nproc=1",
            "bb",
            "sh",
            "-c",
            "/bin/busybox true; echo rc=$?",
        ],
    );
    assert!(text(&o).contains("rc=0"), "{}", describe(&o));
    // 100 KB/s of writes: 300 KB cannot take less than two seconds.
    let start = std::time::Instant::now();
    let o = elfo(
        &home,
        &[
            "run",
            "--device-write-bps",
            "/dev/sda:100kb",
            "bb",
            "sh",
            "-c",
            "/bin/busybox dd if=/dev/zero of=/dev/shm/x bs=10000 count=30 2>/dev/null; echo done",
        ],
    );
    assert!(text(&o).contains("done"), "{}", describe(&o));
    assert!(start.elapsed().as_secs_f64() > 1.5, "{:?}", start.elapsed());
}

#[test]
fn capabilities_groups_and_sysctls_are_real() {
    let (home, ctx) = (folder("home-engcap"), folder("ctx-engcap"));
    if !image(&home, &ctx) {
        return;
    }
    let run = |extra: &[&str], script: &str| {
        let mut a = vec!["run", "--rm"];
        a.extend_from_slice(extra);
        a.extend_from_slice(&["bb", "sh", "-c", script]);
        elfo(&home, &a)
    };
    let status = "/bin/busybox grep -E '^(CapEff|CapBnd|Groups|NoNewPrivs)' /proc/self/status";
    let o = run(&[], status);
    let t = text(&o);
    assert!(t.contains("CapBnd:\t00000000a80425fb"), "{}", describe(&o));
    assert!(t.contains("CapEff:\t00000000a80425fb"), "{}", describe(&o));
    let o = run(
        &["--cap-drop", "ALL", "--cap-add", "NET_BIND_SERVICE"],
        status,
    );
    assert!(
        text(&o).contains("CapBnd:\t0000000000000400"),
        "{}",
        describe(&o)
    );
    let o = run(&["--privileged"], status);
    assert!(
        text(&o).contains("CapEff:\t000001ffffffffff"),
        "{}",
        describe(&o)
    );
    let o = run(&["--cap-add", "NOPE"], status);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("Unknown capability to add"));
    let o = run(&["--security-opt", "no-new-privileges"], status);
    assert!(text(&o).contains("NoNewPrivs:\t1"), "{}", describe(&o));
    let o = run(&["--group-add", "20", "--group-add", "30"], status);
    assert!(text(&o).contains("Groups:\t0 20 30"), "{}", describe(&o));
    let o = run(&["--group-add", "nogroup-here"], status);
    assert!(String::from_utf8_lossy(&o.stderr).contains("Unable to find group"));
    // Without CAP_DAC_OVERRIDE root obeys the file modes.
    let o = run(
        &["--cap-drop", "ALL"],
        "echo x > /tmp/f; chmod 000 /tmp/f; /bin/busybox cat /tmp/f; echo rc=$?",
    );
    assert!(text(&o).contains("rc=1"), "{}", describe(&o));
    // sysctls
    let o = run(
        &["--sysctl", "net.core.somaxconn=1234"],
        "/bin/busybox cat /proc/sys/net/core/somaxconn /proc/sys/kernel/pid_max",
    );
    assert!(text(&o).contains("1234\n4194304"), "{}", describe(&o));
    let o = run(&["--sysctl", "vm.dirty_ratio=5"], "true");
    assert!(String::from_utf8_lossy(&o.stderr).contains("not whitelisted"));
    let o = run(&[], "echo 1 > /proc/sys/net/ipv4/ip_forward; echo rc=$?");
    assert!(!text(&o).contains("rc=0"), "{}", describe(&o));
    let o = run(
        &["--privileged"],
        "echo 1 > /proc/sys/net/ipv4/ip_forward; /bin/busybox cat /proc/sys/net/ipv4/ip_forward",
    );
    assert!(text(&o).trim().ends_with('1'), "{}", describe(&o));
}

#[test]
fn init_takes_pid_one() {
    let (home, ctx) = (folder("home-enginit"), folder("ctx-enginit"));
    if !image(&home, &ctx) {
        return;
    }
    let o = elfo(
        &home,
        &[
            "run",
            "--rm",
            "--init",
            "bb",
            "/bin/busybox",
            "sh",
            "-c",
            "echo pid=$$ ppid=$PPID; /bin/busybox cat /proc/1/comm; /bin/busybox tr '\\0' ' ' < /proc/1/cmdline; echo; /bin/busybox sh -c 'echo child=$$ parent=$PPID'; true",
        ],
    );
    let t = text(&o);
    assert!(t.contains("pid=2 ppid=1"), "{}", describe(&o));
    assert!(t.contains("docker-init"), "{}", describe(&o));
    assert!(
        t.contains("/sbin/docker-init -- /bin/busybox"),
        "{}",
        describe(&o)
    );
    assert!(
        t.contains(" parent=2") && t.contains("child="),
        "{}",
        describe(&o)
    );
    let o = elfo(
        &home,
        &[
            "run",
            "--rm",
            "bb",
            "/bin/busybox",
            "sh",
            "-c",
            "echo pid=$$ ppid=$PPID",
        ],
    );
    assert!(text(&o).contains("pid=1 ppid=0"), "{}", describe(&o));
}

#[test]
fn fixed_address_and_mac_are_real() {
    let (home, ctx) = (folder("home-engip"), folder("ctx-engip"));
    if !image(&home, &ctx) {
        return;
    }
    // Docker only allows a fixed address on a user-defined network.
    let o = elfo(&home, &["run", "--rm", "--ip", "10.9.0.5", "bb", "true"]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("user defined networks only"));
    let o = elfo(
        &home,
        &["run", "--rm", "--mac-address", "nonsense", "bb", "true"],
    );
    assert!(String::from_utf8_lossy(&o.stderr).contains("invalid MAC address"));
    let o = elfo(&home, &["network", "create", "nn"]);
    assert!(o.status.success(), "{}", describe(&o));
    let o = elfo(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "srv",
            "--network",
            "nn",
            "--ip",
            "10.9.0.5",
            "--mac-address",
            "02:42:0a:09:00:05",
            "bb",
            "/bin/busybox",
            "sh",
            "-c",
            "while true; do echo hello | /bin/busybox nc -l -p 8080; done",
        ],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let o = until(
        &home,
        &[
            "run",
            "--rm",
            "--network",
            "nn",
            "bb",
            "/bin/busybox",
            "sh",
            "-c",
            "/bin/busybox nc -w 3 10.9.0.5 8080 </dev/null; /bin/busybox cat /sys/class/net/eth0/address",
        ],
        |o| text(o).contains("hello"),
    );
    let t = text(&o);
    assert!(t.contains("hello"), "{}", describe(&o));
    assert!(t.contains("02:42:"), "{}", describe(&o));
    let f = |fmt: &str| text(&elfo(&home, &["inspect", "-f", fmt, "srv"]));
    assert_eq!(f("{{.NetworkSettings.IPAddress}}").trim(), "10.9.0.5");
    assert_eq!(
        f("{{.NetworkSettings.MacAddress}}").trim(),
        "02:42:0a:09:00:05"
    );
    let o = elfo(&home, &["exec", "srv", "/bin/busybox", "ip", "addr"]);
    assert!(text(&o).contains("inet 10.9.0.5/16"), "{}", describe(&o));
    let _ = elfo(&home, &["rm", "-f", "srv"]);
    let _ = elfo(&home, &["network", "rm", "nn"]);
}

#[test]
fn namespace_and_device_options_follow_docker() {
    let (home, ctx) = (folder("home-engns"), folder("ctx-engns"));
    if !image(&home, &ctx) {
        return;
    }
    let fails = |args: &[&str], want: &str| {
        let mut a = vec!["run", "--rm"];
        a.extend_from_slice(args);
        a.extend_from_slice(&["bb", "true"]);
        let o = elfo(&home, &a);
        assert!(!o.status.success(), "{args:?}");
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(err.contains(want), "{args:?}: {err}");
    };
    fails(&["--ipc", "bogus"], "invalid IPC mode: bogus");
    fails(&["--pid", "bogus"], "invalid PID mode: bogus");
    fails(&["--uts", "bogus"], "invalid UTS mode: bogus");
    fails(
        &["--runtime", "kata"],
        "unknown or invalid runtime name: kata",
    );
    fails(
        &["--device-cgroup-rule", "x 1:2 rwm"],
        "invalid device cgroup rule format: 'x 1:2 rwm'",
    );
    fails(
        &["--gpus", "driver=amd,count=1"],
        "could not select device driver",
    );
    fails(
        &["--storage-opt", "size=1G"],
        "supported only for overlay over xfs",
    );
    fails(
        &["--device", "/dev/nonexistent"],
        "error gathering device information while adding custom device \"/dev/nonexistent\"",
    );
    fails(&["--volume-driver", "foo"], "plugin \"foo\" not found");
    let o = elfo(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "ns1",
            "--annotation",
            "a=b",
            "--device-cgroup-rule",
            "c 1:3 rmw",
            "--device",
            "/dev/null:/dev/nil:r",
            "--runtime",
            "runc",
            "--ipc",
            "shareable",
            "bb",
            "sleep",
            "30",
        ],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let o = elfo(
        &home,
        &[
            "inspect",
            "--format",
            "{{.HostConfig.IpcMode}} {{.HostConfig.Runtime}}",
            "ns1",
        ],
    );
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "shareable runc");
    let o = elfo(
        &home,
        &["inspect", "--format", "{{json .HostConfig.Devices}}", "ns1"],
    );
    let devices: serde_json::Value = serde_json::from_slice(&o.stdout).expect("devices");
    assert_eq!(devices[0]["PathInContainer"], "/dev/nil", "{devices}");
    assert_eq!(devices[0]["CgroupPermissions"], "r", "{devices}");
    let _ = elfo(&home, &["rm", "-f", "ns1"]);
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&ctx);
}

#[test]
fn a_killed_container_does_not_take_the_next_one_of_its_name() {
    let (home, ctx) = (folder("home-engstale"), folder("ctx-engstale"));
    if !image(&home, &ctx) {
        return;
    }
    let o = elfo(
        &home,
        &["create", "--rm", "--name", "x", "bb", "sleep", "60"],
    );
    assert!(o.status.success(), "{}", describe(&o));
    // What `rm -f` leaves behind when it kills a loader before it can clean up after itself:
    // the entry of a dead process, under the name the new container has now.
    let mut dead = Command::new("cmd")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["/c", "exit"])
        .spawn_in_time()
        .expect("spawn");
    let pid = dead.id();
    dead.wait().expect("wait");
    std::fs::create_dir_all(home.join("run")).expect("mkdir");
    std::fs::write(
        home.join("run").join(pid.to_string()),
        format!("pid={pid}\nname=x\ncid=000000000000\n"),
    )
    .expect("write");
    // The first listing is what comes across the dead entry; the second shows what it left.
    let _ = elfo(&home, &["ps", "-a"]);
    let all = text(&elfo(&home, &["ps", "-a"]));
    assert!(all.lines().any(|l| l.ends_with(" x")), "{all}");
    assert!(all.contains("Created"), "{all}");
    let _ = elfo(&home, &["rm", "x"]);
}

#[test]
fn an_archive_of_several_images_loads_each_one() {
    let (home, ctx) = (folder("home-many"), folder("ctx-many"));
    if !image(&home, &ctx) {
        return;
    }
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/other\n",
    )
    .expect("write");
    let ok = |home: &Path, args: &[&str]| {
        let o = elfo(home, args);
        assert!(o.status.success(), "{}", describe(&o));
        text(&o)
    };
    ok(&home, &["build", "-t", "two", ctx.to_str().expect("utf8")]);
    let ids = |home: &Path| ["bb", "two"].map(|n| ok(home, &["image-inspect", "-f", "{{.Id}}", n]));
    let archive = ctx.join("both.tar");
    let archive = archive.to_str().expect("utf8");
    ok(&home, &["save", "-o", archive, "bb", "two"]);
    let other = folder("home-many-loaded");
    ok(&other, &["load", "-i", archive]);
    let (saved, loaded) = (ids(&home), ids(&other));
    assert_ne!(saved[0], saved[1]);
    assert_eq!(saved, loaded);
}

const LINKS: &str = "cd /v; echo content > data; /bin/busybox ln -s data rel; \
    /bin/busybox ln -s /v/data abs; /bin/busybox readlink rel; /bin/busybox readlink abs; \
    /bin/busybox cat rel abs; /bin/busybox dd if=/dev/zero of=holes bs=1 count=1 seek=1000000 2>/dev/null; \
    /bin/busybox stat -c %s holes";

/// The processes that `parent` started, with the names of their programs.
fn children(parent: u32) -> Vec<(u32, String)> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    // SAFETY: a new handle, owned from here on; the structure carries its own size.
    let (list, mut e) = unsafe {
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let h = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        (OwnedHandle::from_raw_handle(h.cast()), e)
    };
    let mut all = Vec::new();
    // SAFETY: valid snapshot and entry.
    let mut more = unsafe { Process32FirstW(list.as_raw_handle().cast(), &mut e) };
    while more != 0 {
        if e.th32ParentProcessID == parent {
            all.push((e.th32ProcessID, String::from_utf16_lossy(&e.szExeFile)));
        }
        // SAFETY: the same snapshot and entry.
        more = unsafe { Process32NextW(list.as_raw_handle().cast(), &mut e) };
    }
    all
}

/// Whether the sandboxed child of the loader `parent` is a less privileged AppContainer.
fn less_privileged(parent: u32) -> Option<bool> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TokenSecurityAttributes};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // The guest runs from the loader copy in the AppContainer folder (`elfo-<stamp>.exe`).
    let child = children(parent)
        .into_iter()
        .rfind(|(_, name)| name.starts_with("elfo-"))
        .map(|(pid, _)| pid);
    // SAFETY: handles checked by the calls that use them and closed when dropped; `buffer`
    // has the size given.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, child?);
        if process.is_null() {
            return None;
        }
        let process = OwnedHandle::from_raw_handle(process.cast());
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(process.as_raw_handle().cast(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let token = OwnedHandle::from_raw_handle(token.cast());
        let mut buffer = vec![0u64; 8192];
        let mut used = 0;
        if GetTokenInformation(
            token.as_raw_handle().cast(),
            TokenSecurityAttributes,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 8) as u32,
            &mut used,
        ) == 0
        {
            return None;
        }
        let units: Vec<u16> = buffer
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect::<Vec<u8>>()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        Some(String::from_utf16_lossy(&units).contains("WIN://NOALLAPPPKG"))
    }
}

#[test]
fn containers_are_less_privileged_unless_compat() {
    let (home, ctx) = (folder("home-englp"), folder("ctx-englp"));
    if !image(&home, &ctx) {
        return;
    }
    for (name, options, want) in [
        ("lp", &[][..], true),
        ("old", &["--isolation", "compat"][..], false),
        // Without any network capability Winsock makes no socket in an LPAC.
        ("off", &["--network", "none"][..], false),
    ] {
        let mut a = vec!["run", "-d", "--name", name];
        a.extend_from_slice(options);
        a.extend_from_slice(&["bb", "sleep", "30"]);
        let o = elfo(&home, &a);
        assert!(o.status.success(), "{}", describe(&o));
        let pid = launcher(&home, name);
        let mut got = None;
        for _ in 0..40 {
            got = less_privileged(pid);
            if got.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert_eq!(got, Some(want), "{name}");
        // Loopback sockets work in all of them.
        let o = elfo(
            &home,
            &[
                "exec",
                name,
                "/bin/busybox",
                "sh",
                "-c",
                "(echo hi | /bin/busybox nc -l -p 7000) & for i in 1 2 3 4 5 6 7 8 9; do /bin/busybox sleep 1; /bin/busybox nc 127.0.0.1 7000 </dev/null && break; done",
            ],
        );
        assert!(text(&o).contains("hi"), "{name}: {}", describe(&o));
        assert!(elfo(&home, &["rm", "-f", name]).status.success());
        // Links and holes in a volume: the broker does for an LPAC what Windows refuses it.
        let volume = folder(&format!("vol-englp-{name}"));
        let mount = format!("{}:/v", volume.display());
        let mut a = vec!["run", "--rm", "-v", &mount];
        a.extend_from_slice(options);
        a.extend_from_slice(&["bb", "sh", "-c", LINKS]);
        let o = elfo(&home, &a);
        assert_eq!(
            text(&o),
            "data\n/v/data\ncontent\ncontent\n1000001\n",
            "{name}: {}",
            describe(&o)
        );
    }
}

#[test]
fn network_connect_addresses_and_options_apply() {
    let (home, ctx) = (folder("home-engnet"), folder("ctx-engnet"));
    if !image(&home, &ctx) {
        return;
    }
    let ok = |args: &[&str]| {
        let o = elfo(&home, args);
        assert!(o.status.success(), "{args:?}: {}", describe(&o));
        text(&o)
    };
    ok(&["network", "create", "front"]);
    ok(&["network", "create", "--subnet", "10.5.0.0/24", "back"]);
    ok(&[
        "network",
        "create",
        "-o",
        "com.docker.network.bridge.enable_icc=false",
        "alone",
    ]);
    ok(&[
        "run",
        "-d",
        "--name",
        "srv",
        "--network",
        "front",
        "bb",
        "sh",
        "-c",
        "while true; do echo hello | /bin/busybox nc -l -p 8080; done",
    ]);
    let o = elfo(
        &home,
        &["network", "connect", "--ip", "10.9.0.1", "front", "srv"],
    );
    assert!(!o.status.success(), "already connected: {}", describe(&o));
    let o = elfo(
        &home,
        &["network", "connect", "--ip", "10.9.0.1", "back", "srv"],
    );
    assert!(String::from_utf8_lossy(&o.stderr).contains("no configured subnet contains"));
    ok(&["network", "connect", "--ip", "10.5.0.9", "back", "srv"]);
    let o = until(
        &home,
        &[
            "run",
            "--rm",
            "--network",
            "back",
            "bb",
            "sh",
            "-c",
            "/bin/busybox nc -w 3 10.5.0.9 8080 </dev/null",
        ],
        |o| text(o).contains("hello"),
    );
    assert!(text(&o).contains("hello"), "{}", describe(&o));
    // Without communication between containers the name is not even known.
    ok(&["network", "connect", "alone", "srv"]);
    let o = elfo(
        &home,
        &[
            "run",
            "--rm",
            "--network",
            "alone",
            "bb",
            "grep",
            "-c",
            "srv",
            "/etc/hosts",
        ],
    );
    assert_eq!(text(&o).trim(), "0", "{}", describe(&o));
    let _ = elfo(&home, &["rm", "-f", "srv"]);
}

#[test]
fn a_run_is_reused_until_what_it_came_from_changes() {
    let (home, ctx) = (folder("home-engcache"), folder("ctx-engcache"));
    if !image(&home, &ctx) {
        return;
    }
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM bb\nRUN [\"/bin/busybox\",\"sh\",\"-c\",\"/bin/busybox od -An -N8 -tx1 /dev/urandom > /stamp\"]\n\
         COPY f /f\nRUN [\"/bin/busybox\",\"sh\",\"-c\",\"/bin/busybox cat /f /stamp > /both\"]\n\
         ENTRYPOINT [\"/bin/busybox\",\"cat\",\"/both\"]\n",
    )
    .expect("write");
    let dir = ctx.to_str().expect("utf8");
    let build = |content: &str, extra: &[&str]| {
        std::fs::write(ctx.join("f"), content).expect("write");
        let mut args = vec!["build", "-t", "c"];
        args.extend_from_slice(extra);
        args.push(dir);
        let o = elfo(&home, &args);
        assert!(o.status.success(), "{}", describe(&o));
        let cached = String::from_utf8_lossy(&o.stderr).matches("CACHED").count();
        (cached, text(&elfo(&home, &["run", "--rm", "c"])))
    };
    let first = build("a\n", &[]);
    assert_eq!(first.0, 0);
    assert_eq!(build("a\n", &[]), (3, first.1.clone()));
    // Options of the RUN steps leave no container behind.
    build("c\n", &["--add-host", "h:10.0.0.1", "--shm-size", "32m"]);
    assert_eq!(text(&elfo(&home, &["ps", "-aq"])), "");
    assert_eq!(build("a\n", &[]), (3, first.1.clone()));
    // The changed file runs what comes after it, not what came before.
    let changed = build("b\n", &[]);
    assert_eq!(changed.0, 1);
    assert_eq!(changed.1, first.1.replacen('a', "b", 1));
    assert_ne!(build("a\n", &["--no-cache"]).1, first.1);
    let df = text(&elfo(&home, &["system", "df"]));
    assert!(df.contains("Build Cache"), "{df}");
    let o = elfo(&home, &["builder", "prune", "-f"]);
    assert!(text(&o).starts_with("Total:"), "{}", describe(&o));
    assert_eq!(build("a\n", &[]).0, 0);
}

#[test]
fn an_image_is_as_old_as_the_step_that_made_it() {
    let (home, ctx) = (folder("home-created"), folder("ctx-created"));
    if !image(&home, &ctx) {
        return;
    }
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM bb\nWORKDIR /w\nCOPY busybox f\nENV A=1\n",
    )
    .expect("write");
    let build = |extra: &[&str]| {
        let mut args = vec!["build", "-t", "c"];
        args.extend_from_slice(extra);
        args.push(ctx.to_str().expect("utf8"));
        let o = elfo(&home, &args);
        assert!(o.status.success(), "{}", describe(&o));
        let cached = String::from_utf8_lossy(&o.stderr).matches("CACHED").count();
        let o = elfo(&home, &["inspect", "c", "-f", "{{.Id}} {{.Created}}"]);
        let shown = text(&o);
        let (id, created) = shown.trim().split_once(' ').expect("id and created");
        (cached, id.to_string(), created.to_string())
    };
    let first = build(&[]);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    // From the cache it is the same image; done again, a newer one.
    assert_eq!(build(&[]), (2, first.1.clone(), first.2.clone()));
    let again = build(&["--no-cache"]);
    assert_eq!(again.0, 0);
    assert!(again.2 > first.2, "{} {}", again.2, first.2);
}

#[test]
fn cdi_devices_of_the_spec_folders_reach_containers_and_builds() {
    let (home, ctx) = (folder("home-cdi"), folder("ctx-cdi"));
    if !image(&home, &ctx) {
        return;
    }
    let data = ctx.join("data");
    let specs = home.join("etc").join("cdi");
    std::fs::create_dir_all(&data).expect("data");
    std::fs::create_dir_all(&specs).expect("specs");
    std::fs::write(data.join("f"), "from the host\n").expect("write");
    let spec = format!(
        "cdiVersion: \"0.6.0\"\nkind: elfo.test/dev\ndevices:\n  - name: a\n    \
         containerEdits:\n      env: [CDI_A=2]\n      mounts:\n        \
         - hostPath: '{}'\n          containerPath: /cdi\n          options: [ro]\n",
        data.display()
    );
    std::fs::write(specs.join("test.yaml"), spec).expect("spec");
    let script = "echo $CDI_A; /bin/busybox cat /cdi/f";
    let run = |device: &str| {
        let flag = format!("--device={device}");
        let args = [
            "run", "--rm", "-e", "CDI_A=1", &flag, "bb", "sh", "-c", script,
        ];
        elfo(&home, &args)
    };
    let o = run("elfo.test/dev=a");
    assert_eq!(text(&o), "2\nfrom the host\n", "{}", describe(&o));
    let o = run("elfo.test/dev=none");
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("unresolvable CDI devices"),
        "{}",
        describe(&o)
    );
    std::fs::write(
        ctx.join("Dockerfile"),
        format!(
            "FROM bb\nRUN --device=elfo.test/dev=a,required [\"/bin/busybox\",\"sh\",\"-c\",\"{script}\"]\n"
        ),
    )
    .expect("write");
    let dir = ctx.to_str().expect("utf8");
    let o = elfo(&home, &["build", "-t", "c", dir]);
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("needs the device entitlement"),
        "{}",
        describe(&o)
    );
    let o = elfo(&home, &["build", "--allow", "device", "-t", "c", dir]);
    let out = format!("{}{}", text(&o), String::from_utf8_lossy(&o.stderr));
    assert!(out.contains("from the host"), "{}", describe(&o));
}

/// The hooks of a CDI spec run at the OCI lifecycle points: programs of Windows on the host,
/// over a copy of the rootfs, and Linux ones inside the container.
#[test]
fn cdi_hooks_run_as_runc_runs_them() {
    let (home, ctx) = (folder("home-hooks"), folder("ctx-hooks"));
    if !image(&home, &ctx) {
        return;
    }
    let specs = home.join("etc").join("cdi");
    std::fs::create_dir_all(&specs).expect("specs");
    let log = ctx.join("win.log");
    // Each writes its stage to the log; the first two also change the copy of the rootfs.
    let batch = ctx.join("hook.cmd");
    std::fs::write(
        &batch,
        "@echo off\r\n\
         echo %1>> \"%LOG%\"\r\n\
         %SystemRoot%\\System32\\more.com >> \"%LOG%\"\r\n\
         if \"%1\"==\"createRuntime\" echo from-windows> rootfs\\seen\r\n\
         if \"%1\"==\"createContainer\" echo from-windows> win\r\n\
         if \"%1\"==\"poststop\" if exist rootfs\\from-run type rootfs\\from-run >> \"%LOG%\"\r\n\
         if \"%1\"==\"%FAIL%\" (echo boom-%1 1>&2 & exit /b 7)\r\n\
         exit /b 0\r\n",
    )
    .expect("write");
    let script = ctx.join("hook.sh");
    std::fs::write(
        &script,
        "#!/bin/busybox sh\nb=/bin/busybox\necho \"linux $1 $($b cat)\" >> /hook.log\n\
         [ $1 = createContainer ] && $b ln -s /bin/busybox /linked\n\
         [ $1 = \"$SLEEP\" ] && $b sleep 30\n\
         [ $1 = \"$FAIL\" ] && { echo boom-$1 >&2; exit 7; }\nexit 0\n",
    )
    .expect("write");
    let spec = |fail: &str, sleep: &str| {
        let windows = |stage: &str| {
            serde_json::json!({
                "hookName": stage,
                "path": r"C:\Windows\System32\cmd.exe",
                "args": ["cmd", "/c", batch, stage],
                "env": [format!("FAIL={fail}"), format!("LOG={}", log.display())],
            })
        };
        let linux = |stage: &str| {
            serde_json::json!({
                "hookName": stage,
                "path": script.to_string_lossy().replace('\\', "/"),
                "args": ["hook", stage],
                "env": [format!("FAIL={fail}"), format!("SLEEP={sleep}")],
                // Only for the one that is to run past it: the others take what the machine gives.
                "timeout": if sleep == "none" { 120 } else { 5 },
            })
        };
        // A path of the container, resolved inside it.
        let own = serde_json::json!({
            "hookName": "startContainer",
            "path": "/bin/busybox",
            "args": ["busybox", "sh", "-c", "echo own startContainer >> /hook.log"],
        });
        let spec = serde_json::json!({
            "cdiVersion": "0.6.0",
            "kind": "elfo.test/dev",
            "devices": [{"name": "a", "containerEdits": {"hooks": [
                windows("prestart"), windows("createRuntime"), windows("createContainer"),
                linux("createContainer"), own, linux("poststart"), windows("poststop"),
            ]}}],
        });
        std::fs::write(specs.join("test.json"), spec.to_string()).expect("spec");
        let _ = std::fs::remove_file(&log);
    };
    let ran = || {
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        let stages = ["prestart", "createRuntime", "createContainer", "poststop"];
        let lines = text.lines().map(str::trim_end);
        let found: Vec<_> = lines.filter(|l| stages.contains(l)).collect();
        (found.join(" "), text)
    };
    let device = "--device=elfo.test/dev=a";
    // `poststart` runs beside the program, which waits for it, and only then for what it ran
    // from to go: it is not there before the hook either.
    let show = "echo left-by-the-container > /from-run; i=0; \
                while [ $i -lt 600 ] && { ! /bin/busybox grep -q poststart /hook.log || \
                [ -e /.elfo-hooks ]; }; \
                do /bin/busybox sleep 0.1; i=$((i + 1)); done; /bin/busybox cat /seen /win /hook.log; \
                /bin/busybox readlink /linked; /bin/busybox ls /.elfo-hooks";
    spec("none", "none");
    let o = elfo(&home, &["run", "--rm", device, "bb", "sh", "-c", show]);
    let out = text(&o);
    let want = [
        "from-windows\r\nfrom-windows",
        "linux createContainer {",
        "\"status\":\"creating\"",
        "own startContainer\n",
        "linux poststart {",
        "\"status\":\"created\"",
        "/bin/busybox\n",
    ];
    for w in want {
        assert!(out.contains(w), "no {w:?}: {}", describe(&o));
    }
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("/.elfo-hooks: No such file"),
        "{}",
        describe(&o)
    );
    let (order, state) = ran();
    assert_eq!(order, "prestart createRuntime createContainer poststop");
    assert!(state.contains("\"status\":\"stopped\""), "{state}");
    // `poststop` sees the rootfs as the container left it.
    assert!(state.contains("left-by-the-container"), "{state}");

    // Hooks change a rootfs that the container then has read-only.
    let ro = "/bin/busybox cat /win; /bin/busybox touch /x";
    let o = elfo(
        &home,
        &["run", "--rm", "--read-only", device, "bb", "sh", "-c", ro],
    );
    assert_eq!(text(&o), "from-windows\r\n", "{}", describe(&o));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("Read-only file system"),
        "{}",
        describe(&o)
    );

    // A failing hook fails the start, with what it wrote; `poststop` still runs.
    for (stage, order) in [
        ("prestart", "prestart poststop"),
        (
            "createContainer",
            "prestart createRuntime createContainer poststop",
        ),
    ] {
        spec(stage, "none");
        let begin = std::time::Instant::now();
        let o = elfo(&home, &["run", "--rm", device, "bb", "echo", "started"]);
        // The end does not wait for the client, which waits for it: that took 10 s.
        assert!(begin.elapsed().as_secs() < 9, "{:?}", begin.elapsed());
        let err = String::from_utf8_lossy(&o.stderr);
        let want = format!("error running {stage} hook #0: exit status 7");
        assert!(
            err.contains(&want) && err.contains(&format!("boom-{stage}")),
            "{}",
            describe(&o)
        );
        assert_eq!((o.status.code(), text(&o).as_str()), (Some(125), ""));
        assert_eq!(ran().0, order, "{}", describe(&o));
    }
    spec("poststart", "none");
    let o = elfo(
        &home,
        &["run", "-d", "--name", "p", device, "bb", "sleep", "30"],
    );
    assert_eq!(o.status.code(), Some(125), "{}", describe(&o));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("error running poststart hook #0"),
        "{}",
        describe(&o)
    );
    spec("none", "createContainer");
    let begin = std::time::Instant::now();
    let o = elfo(&home, &["run", "--rm", device, "bb", "true"]);
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("hook ran past specified timeout of 5.0s"),
        "{}",
        describe(&o)
    );
    // What the hook had started ends with it.
    assert!(begin.elapsed().as_secs() < 25, "{:?}", begin.elapsed());
}

/// The hooks run in every mode of the sandbox, and a start that fails does not wait for the client
/// attached to it, which waits for the start.
#[test]
fn a_failed_attached_start_is_told_at_once_in_every_mode() {
    let (home, ctx) = (folder("home-told"), folder("ctx-told"));
    if !image(&home, &ctx) {
        return;
    }
    let script = ctx.join("hook.sh");
    std::fs::write(
        &script,
        "#!/bin/busybox sh\necho \"$1\" >> /hook.log\nexit $2\n",
    )
    .expect("write");
    let specs = home.join("etc").join("cdi");
    std::fs::create_dir_all(&specs).expect("specs");
    let hook = |stage: &str, status: &str| {
        serde_json::json!({
            "hookName": stage,
            "path": script.to_string_lossy().replace('\\', "/"),
            "args": ["hook", stage, status],
        })
    };
    let windows = serde_json::json!({
        "hookName": "prestart",
        "path": r"C:\Windows\System32\cmd.exe",
        "args": ["cmd", "/c", "echo from-windows> rootfs\\seen"],
    });
    let spec = serde_json::json!({
        "cdiVersion": "0.6.0",
        "kind": "elfo.test/dev",
        "devices": [
            {"name": "good", "containerEdits": {"hooks": [windows, hook("createContainer", "0")]}},
            {"name": "bad", "containerEdits": {"hooks": [hook("poststart", "7")]}},
        ],
    });
    std::fs::write(specs.join("test.json"), spec.to_string()).expect("spec");
    for mode in ["2", "1", "0"] {
        let run = |args: &[&str]| {
            let begin = std::time::Instant::now();
            let o = Command::new(env!("CARGO_BIN_EXE_elfo"))
                .args(["run", "--rm"])
                .args(args)
                .env("ELFO_HOME", &home)
                .env("ELFO_SANDBOX", mode)
                .stdin(Stdio::null())
                .output_in_time()
                .expect("run");
            (o, begin.elapsed().as_secs())
        };
        let show = "/bin/busybox cat /seen /hook.log";
        let (o, _) = run(&["--device=elfo.test/dev=good", "bb", "sh", "-c", show]);
        let want = "from-windows\r\ncreateContainer\n";
        assert_eq!(text(&o), want, "{mode}: {}", describe(&o));
        let failing: [(&[&str], i32, &str); 2] = [
            (
                &["--device=elfo.test/dev=bad", "bb", "sleep", "60"],
                125,
                "error running poststart hook #0: exit status 7",
            ),
            (&["--entrypoint", "/nope", "bb"], 127, "/nope"),
        ];
        for (args, status, why) in failing {
            let (o, took) = run(args);
            assert_eq!(o.status.code(), Some(status), "{mode}: {}", describe(&o));
            let err = String::from_utf8_lossy(&o.stderr);
            assert!(err.contains(why), "{mode}: {}", describe(&o));
            // It took 10 s, the longest the end waits for those attached to read it.
            assert!(took < 9, "{mode}: {took} s: {}", describe(&o));
        }
    }
}

/// What the loader forks (`exec`, health checks, hooks) starts while the program is being replaced.
#[test]
fn exec_works_while_the_program_replaces_itself() {
    let (home, ctx) = (folder("home-swap"), folder("ctx-swap"));
    if !image(&home, &ctx) {
        return;
    }
    // Never the same process image for long: each turn is one more `execve` of the first process.
    let turn = "exec /bin/busybox sh -c \"$0\" \"$0\"";
    let o = elfo(
        &home,
        &["run", "-d", "--name", "s", "bb", "sh", "-c", turn, turn],
    );
    assert!(o.status.success(), "{}", describe(&o));
    for n in 0..40 {
        let o = elfo(&home, &["exec", "s", "/bin/busybox", "echo", "here"]);
        assert_eq!(text(&o), "here\n", "{n}: {}", describe(&o));
    }
    let o = elfo(&home, &["rm", "-f", "s"]);
    assert!(o.status.success(), "{}", describe(&o));
}

/// A Windows hook that runs past its time is ended with the processes it had started.
#[test]
fn a_late_windows_hook_takes_its_processes_with_it() {
    let (home, ctx) = (folder("home-late"), folder("ctx-late"));
    if !image(&home, &ctx) {
        return;
    }
    let (hook, late, mark) = (ctx.join("hook.cmd"), ctx.join("late.cmd"), ctx.join("mark"));
    let system = "%SystemRoot%\\System32";
    std::fs::write(&hook, format!("@{system}\\cmd.exe /c \"%LATE%\"\r\n")).expect("write");
    std::fs::write(
        &late,
        format!("@{system}\\ping.exe -n 5 127.0.0.1 >nul\r\n@echo late> \"%MARK%\"\r\n"),
    )
    .expect("write");
    let specs = home.join("etc").join("cdi");
    std::fs::create_dir_all(&specs).expect("specs");
    let spec = serde_json::json!({
        "cdiVersion": "0.6.0",
        "kind": "elfo.test/dev",
        "devices": [{"name": "late", "containerEdits": {"hooks": [{
            "hookName": "createRuntime",
            "path": r"C:\Windows\System32\cmd.exe",
            "args": ["cmd", "/c", hook],
            "env": [format!("LATE={}", late.display()), format!("MARK={}", mark.display())],
            "timeout": 1,
        }]}}],
    });
    std::fs::write(specs.join("late.json"), spec.to_string()).expect("spec");
    let o = elfo(
        &home,
        &["run", "--rm", "--device=elfo.test/dev=late", "bb", "true"],
    );
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("hook ran past specified timeout of 1.0s"),
        "{}",
        describe(&o)
    );
    // Past the moment the grandchild would have written.
    std::thread::sleep(std::time::Duration::from_secs(5));
    assert!(!mark.exists());
}

/// A loader that ends before its program started, with no time to say why, is a failed start: the
/// restart policy does not take it for a program that ended.
#[test]
fn a_loader_that_ends_on_the_way_is_a_failed_start() {
    use windows_sys::Win32::Foundation::{CloseHandle, STATUS_CONTROL_C_EXIT};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    let (home, ctx) = (folder("home-ended"), folder("ctx-ended"));
    if !image(&home, &ctx) {
        return;
    }
    // A hook that takes a while, before the program, to end the loader meanwhile.
    let specs = home.join("etc").join("cdi");
    std::fs::create_dir_all(&specs).expect("specs");
    let spec = serde_json::json!({
        "cdiVersion": "0.6.0",
        "kind": "elfo.test/dev",
        "devices": [{"name": "slow", "containerEdits": {"hooks": [{
            "hookName": "createRuntime",
            "path": r"C:\Windows\System32\ping.exe",
            "args": ["ping", "-n", "20", "127.0.0.1"],
        }]}}],
    });
    std::fs::write(specs.join("slow.json"), spec.to_string()).expect("spec");
    let device = "--device=elfo.test/dev=slow";
    let args = [
        "create",
        "--name",
        "x",
        "--restart",
        "always",
        device,
        "bb",
        "true",
    ];
    let o = elfo(&home, &args);
    assert!(o.status.success(), "{}", describe(&o));
    let start = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(["start", "x"])
        .env("ELFO_HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_in_time()
        .expect("start");
    // `start` -> what applies the policy -> the loader of the container -> the hook.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let (loader, hook) = loop {
        let found = children(start.id())
            .into_iter()
            .flat_map(|(policy, _)| children(policy))
            .find_map(|(loader, _)| {
                let hook = children(loader)
                    .into_iter()
                    .find(|(_, name)| name.to_lowercase().starts_with("ping"))?;
                Some((loader, hook.0))
            });
        if let Some(found) = found {
            break found;
        }
        assert!(std::time::Instant::now() < until, "the hook never ran");
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    for pid in [loader, hook] {
        // SAFETY: a handle closed at once.
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
            assert_ne!(TerminateProcess(h, STATUS_CONTROL_C_EXIT as u32), 0);
            CloseHandle(h);
        }
    }
    let o = start.wait_with_output().expect("wait");
    assert_eq!(o.status.code(), Some(1), "{}", describe(&o));
    let format = "{{.State.Status}}";
    let state = text(&elfo(&home, &["inspect", "-f", format, "x"]));
    assert_eq!(state.trim(), "created");
    let _ = elfo(&home, &["rm", "-f", "x"]);
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&ctx);
}

/// A start that fails leaves the container as Docker leaves it.
#[test]
fn a_failed_start_leaves_the_container_as_docker_does() {
    let (home, ctx) = (folder("home-failed"), folder("ctx-failed"));
    if !image(&home, &ctx) {
        return;
    }
    let state = |name: &str| {
        let format = "{{.State.Status}} {{.State.ExitCode}} {{.State.StartedAt}}";
        text(&elfo(&home, &["inspect", "-f", format, name]))
    };
    let events = |name: &str| events(&home, name);
    let never = "0001-01-01T00:00:00Z";
    for (name, args, run, inspect) in [
        (
            "missing",
            &["--entrypoint", "/nope", "bb"][..],
            127,
            "created 127",
        ),
        (
            "folder",
            &["--entrypoint", "/etc/hostname", "bb"],
            126,
            "created 126",
        ),
        (
            "user",
            &["--user", "nobodyx", "bb", "true"],
            125,
            "created 128",
        ),
        (
            "policy",
            &["--restart", "always", "--entrypoint", "/nope", "bb"],
            127,
            "created 127",
        ),
    ] {
        let o = elfo(&home, &[&["run", "-d", "--name", name], args].concat());
        assert_eq!(o.status.code(), Some(run), "{}", describe(&o));
        assert_eq!(text(&o).trim().len(), 12, "{}", describe(&o));
        assert_eq!(state(name), format!("{inspect} {never}\n"));
        let o = elfo(&home, &["start", name]);
        assert_eq!(o.status.code(), Some(1), "{}", describe(&o));
        assert_eq!(state(name), format!("{inspect} {never}\n"));
        // No `start` nor `die` for what never started.
        assert_eq!(events(name), "create\n");
    }
    let all = text(&elfo(&home, &["ps", "-a"]));
    assert_eq!(all.matches(" Created ").count(), 4, "{all}");
    // A device that is gone leaves it exited, as Docker does.
    let o = elfo(
        &home,
        &["run", "-d", "--name", "dev", "--device", "/dev/nope", "bb"],
    );
    assert_eq!(o.status.code(), Some(127), "{}", describe(&o));
    assert!(state("dev").starts_with("exited 127 2"), "{}", state("dev"));
    // And so does a container that had run before: here a hook fails its second start.
    let specs = home.join("etc").join("cdi");
    std::fs::create_dir_all(&specs).expect("specs");
    let spec = serde_json::json!({
        "cdiVersion": "0.6.0",
        "kind": "elfo.test/dev",
        "devices": [{"name": "once", "containerEdits": {"hooks": [{
            "hookName": "startContainer",
            "path": "/bin/busybox",
            "args": ["busybox", "sh", "-c", "[ ! -e /ran ]"],
        }]}}],
    });
    std::fs::write(specs.join("once.json"), spec.to_string()).expect("spec");
    let device = "--device=elfo.test/dev=once";
    let args = ["run", "--name", "ran", device, "bb", "touch", "/ran"];
    let o = elfo(&home, &args);
    assert_eq!(o.status.code(), Some(0), "{}", describe(&o));
    let o = elfo(&home, &["start", "ran"]);
    assert_eq!(o.status.code(), Some(1), "{}", describe(&o));
    assert!(state("ran").starts_with("exited 128 2"), "{}", state("ran"));
    assert_eq!(events("ran"), "create\nstart\ndie\n");
    // A start that works has its event by the time `run -d` returns.
    let o = elfo(&home, &["run", "-d", "--name", "up", "bb", "sleep", "60"]);
    assert_eq!(o.status.code(), Some(0), "{}", describe(&o));
    assert_eq!(events("up"), "create\nstart\n");
    let o = elfo(&home, &["rm", "-f", "up"]);
    assert_eq!(o.status.code(), Some(0), "{}", describe(&o));
    let args = [
        "run",
        "--rm",
        "-d",
        "--name",
        "gone",
        "--entrypoint",
        "/nope",
        "bb",
    ];
    let o = elfo(&home, &args);
    assert_eq!(o.status.code(), Some(127), "{}", describe(&o));
    assert!(!text(&elfo(&home, &["ps", "-a"])).contains("gone"));
}

/// A process that ends while its parent sweeps the RAM files (another child just ended) keeps
/// what it holds there until it released it.
#[test]
fn a_dying_child_keeps_its_ram_files() {
    let (home, ctx) = (folder("home-sweep"), folder("ctx-sweep"));
    if !image(&home, &ctx) {
        return;
    }
    // Unlinked files live only while someone holds them; `head` ending makes the writer die by
    // SIGPIPE right when the shell sweeps.
    let script = r#"b=/bin/busybox
i=0
while $b [ $i -lt 30 ]; do
  $b sh -c 'for j in 3 4 5 6 7 8 9; do eval "exec $j>/dev/shm/x$$$j"; /bin/busybox rm /dev/shm/x$$$j
    done; while :; do echo y; done' | $b head -n 1 >/dev/null
  i=$((i+1))
done
echo done"#;
    let o = elfo(&home, &["run", "--rm", "bb", "sh", "-c", script]);
    assert_eq!(text(&o), "done\n", "{}", describe(&o));
    assert!(
        !String::from_utf8_lossy(&o.stderr).contains("Segmentation"),
        "{}",
        describe(&o)
    );
}

/// `--gpus` reaches the card of the host, and a process forked after using it gets none instead
/// of faulting in what it inherited of the driver of Windows.
#[test]
fn gpus_reach_the_card_and_forks_stay_alive() {
    let (home, ctx) = (folder("home-gpu"), folder("ctx-gpu"));
    std::fs::copy(fixture("musl/gpu"), ctx.join("gpu")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY gpu /gpu\nENTRYPOINT [\"/gpu\"]\n",
    )
    .expect("write");
    let o = elfo(&home, &["build", "-t", "gpu", ctx.to_str().expect("utf8")]);
    assert!(o.status.success(), "{}", describe(&o));
    let o = elfo(&home, &["run", "--rm", "--gpus", "all", "gpu"]);
    // A host without Vulkan, or with no card it can use.
    if !text(&o).starts_with("instance 0\n") {
        eprintln!("skipping: no card to use: {}", describe(&o));
        return;
    }
    // Also in a process whose parent never used the card: it has it, and its own child does not.
    for o in [
        o,
        elfo(&home, &["run", "--rm", "--gpus", "all", "gpu", "forked"]),
    ] {
        assert_eq!(
            text(&o),
            "instance 0\nchild -3 0 0\nstatus 0\n",
            "{}",
            describe(&o)
        );
    }
}

/// `--gpus` also gives CUDA, NVML and `nvidia-smi`, on a host with an NVIDIA card.
#[test]
fn gpus_give_cuda_nvml_and_nvidia_smi() {
    let ld = fixture("alpine-dyn/lib/ld-musl-x86_64.so.1");
    if !ld.is_file() {
        eprintln!("skipping: run fixtures/alpine-dyn/fetch.ps1");
        return;
    }
    let (home, ctx) = (folder("home-cuda"), folder("ctx-cuda"));
    std::fs::copy(fixture("musl/cuda"), ctx.join("cuda")).expect("copy");
    std::fs::copy(ld, ctx.join("ld-musl-x86_64.so.1")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY ld-musl-x86_64.so.1 /lib/\nCOPY cuda /cuda\nENTRYPOINT [\"/cuda\"]\n",
    )
    .expect("write");
    let o = elfo(&home, &["build", "-t", "cuda", ctx.to_str().expect("utf8")]);
    assert!(o.status.success(), "{}", describe(&o));
    let o = elfo(&home, &["run", "--rm", "--gpus", "all", "cuda"]);
    if text(&o).starts_with("no library\n") || text(&o).starts_with("cuInit ") {
        eprintln!("skipping: no CUDA card to use: {}", describe(&o));
        return;
    }
    assert_eq!(
        text(&o),
        "card 1 named\nkernel 42 callbacks 13\nby name 0 1\nnvml 0 1 0 0 named\nchild 3\nstatus 0\n",
        "{}",
        describe(&o)
    );
    let smi = ["run", "--rm", "--gpus", "all", "--entrypoint"];
    let o = elfo(
        &home,
        &[&smi[..], &["/usr/bin/nvidia-smi", "cuda", "-L"]].concat(),
    );
    assert!(text(&o).starts_with("GPU 0: "), "{}", describe(&o));
    let o = elfo(
        &home,
        &[&smi[..], &["/usr/bin/nvidia-smi", "cuda", "-pl", "100"]].concat(),
    );
    assert_eq!(o.status.code(), Some(4), "{}", describe(&o));
}

/// On a host with NVIDIA's Linux libraries (WSL), `--gpus` gives an image with glibc `/dev/dxg`
/// and those libraries, and the card also to a program executed after a `fork`.
#[test]
fn gpus_give_dxg_and_the_libraries_of_wsl() {
    let wsl =
        std::env::var_os("ProgramFiles").map(|p| PathBuf::from(p).join("WSL/lib/libdxcore.so"));
    let driver = std::env::var_os("SystemRoot")
        .map(|p| PathBuf::from(p).join("System32/lxss/lib/libcuda.so.1"));
    if !wsl.is_some_and(|p| p.is_file()) || !driver.is_some_and(|p| p.is_file()) {
        eprintln!("skipping: no NVIDIA libraries for WSL on this host");
        return;
    }
    let (home, ctx) = (folder("home-dxg"), folder("ctx-dxg"));
    std::fs::copy(fixture("musl/dxg"), ctx.join("dxg")).expect("copy");
    // Only its name matters: it is how an image with glibc is known.
    std::fs::write(ctx.join("ld"), "").expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY ld /lib64/ld-linux-x86-64.so.2\nCOPY dxg /dxg\nENTRYPOINT [\"/dxg\"]\n",
    )
    .expect("write");
    let o = elfo(&home, &["build", "-t", "dxg", ctx.to_str().expect("utf8")]);
    assert!(o.status.success(), "{}", describe(&o));
    let o = elfo(&home, &["run", "--rm", "--gpus", "all", "dxg"]);
    assert_eq!(
        text(&o),
        "adapters 1 libraries 1\nexecuted 1\nstatus 0\n",
        "{}",
        describe(&o)
    );
    let o = elfo(&home, &["run", "--rm", "dxg"]);
    assert_eq!(text(&o), "no dxg\n", "{}", describe(&o));
}

/// The heap grown again holds zeros, and mappings go on past the loader's first arena.
#[test]
fn memory_grows_and_is_given_back_as_on_linux() {
    let (home, ctx) = (folder("home-memory"), folder("ctx-memory"));
    std::fs::copy(fixture("musl/memory"), ctx.join("memory")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY memory /memory\nENTRYPOINT [\"/memory\"]\n",
    )
    .expect("write");
    let o = elfo(
        &home,
        &["build", "-t", "memory", ctx.to_str().expect("utf8")],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let o = elfo(&home, &["run", "--rm", "memory"]);
    assert_eq!(text(&o), "heap 0\nmapped 5\n", "{}", describe(&o));
}

/// What a container changed is back before its program is looked up on the next start.
#[test]
fn a_second_start_runs_the_entrypoint_the_container_left() {
    let (home, ctx) = (folder("home-entrypoint"), folder("ctx-entrypoint"));
    if !image(&home, &ctx) {
        return;
    }
    let state = |name: &str| {
        let format = "{{.State.Status}} {{.State.ExitCode}}";
        text(&elfo(&home, &["inspect", "-f", format, name]))
    };
    let script = "/bin/busybox rm /bin/busybox";
    let args = ["run", "--name", "deleted", "bb", "sh", "-c", script];
    let o = elfo(&home, &args);
    assert_eq!(o.status.code(), Some(0), "{}", describe(&o));
    let o = elfo(&home, &["start", "deleted"]);
    assert_eq!(o.status.code(), Some(1), "{}", describe(&o));
    assert_eq!(state("deleted"), "exited 127\n");
    // A script that rewrites itself: the second start runs what it wrote.
    let script = "#!/bin/busybox sh\necho first\n\
        echo '#!/bin/busybox sh' > /entry\necho 'echo replaced' >> /entry\n";
    std::fs::write(ctx.join("entry"), script).expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM bb\nCOPY --chmod=755 entry /entry\nENTRYPOINT [\"/entry\"]\n",
    )
    .expect("write");
    let o = elfo(
        &home,
        &["build", "-t", "entry", ctx.to_str().expect("utf8")],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let o = elfo(&home, &["run", "--name", "rewrite", "entry"]);
    assert_eq!(text(&o), "first\n", "{}", describe(&o));
    for args in [["start", "rewrite"], ["wait", "rewrite"]] {
        let o = elfo(&home, &args);
        assert!(o.status.success(), "{}", describe(&o));
    }
    assert_eq!(
        text(&elfo(&home, &["logs", "rewrite"])),
        "first\nreplaced\n"
    );
    let changes = text(&elfo(&home, &["diff", "rewrite"]));
    assert!(changes.contains("C /entry"), "{changes}");
}

fn events(home: &Path, name: &str) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs_f64()
        .to_string();
    let filter = format!("container={name}");
    let args = [
        "events", "--since", "0", "--until", &now, "--filter", &filter,
    ];
    text(&elfo(
        home,
        &[&args[..], &["--format", "{{.Action}}"]].concat(),
    ))
}

fn ran(o: &Output) -> (Option<i32>, String, String) {
    let error = String::from_utf8_lossy(&o.stderr).to_string();
    (o.status.code(), text(o), error)
}

/// `start -a`, `-ai` and `attach` show what Docker shows: the run they follow, each stream to
/// its own, and no name.
#[test]
fn an_attached_start_shows_only_the_run_it_follows() {
    let (home, ctx) = (folder("home-attach"), folder("ctx-attach"));
    if !image(&home, &ctx) {
        return;
    }
    let ok = |args: &[&str]| {
        let o = elfo(&home, args);
        assert!(o.status.success(), "{}", describe(&o));
        text(&o)
    };
    let script = "echo out; echo err >&2; /bin/busybox printf end; exit 4";
    ok(&["create", "--name", "a", "bb", "sh", "-c", script]);
    let expected = (Some(4), "out\nend".to_string(), "err\n".to_string());
    for _ in 0..2 {
        assert_eq!(ran(&elfo(&home, &["start", "-a", "a"])), expected);
    }
    assert_eq!(ok(&["start", "a"]), "a\n");
    let o = elfo(&home, &["start", "-a", "a", "a"]);
    assert_eq!(o.status.code(), Some(1), "{}", describe(&o));
    // With `--rm` the record is gone by the time it is over, not its output.
    ok(&["create", "--rm", "--name", "r", "bb", "echo", "bye"]);
    assert_eq!(ok(&["start", "-a", "r"]), "bye\n");
    // The input, with `-i`.
    ok(&["create", "-i", "--name", "i", "bb", "cat"]);
    let mut child = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(["start", "-ai", "i"])
        .env("ELFO_HOME", &home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn_in_time()
        .expect("run the loader");
    std::io::Write::write_all(&mut child.stdin.take().expect("stdin"), b"hello\n").expect("write");
    let o = child.wait_with_output().expect("wait");
    assert_eq!((o.status.code(), text(&o).as_str()), (Some(0), "hello\n"));
    // A running one: `start` does nothing, `-a` and `attach` follow what comes next.
    // It says `tick` until told to end, so whoever follows shows it does before the end comes.
    let script =
        "echo early; until [ -e /go ]; do echo tick; /bin/busybox sleep 0.1; done; echo late";
    ok(&["run", "-d", "--name", "u", "bb", "sh", "-c", script]);
    let begin = std::time::Instant::now();
    while !ok(&["logs", "u"]).starts_with("early\n") {
        assert!(begin.elapsed().as_secs() < 60, "no output");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(ok(&["start", "u"]), "u\n");
    let mut follower = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(["start", "-a", "u"])
        .env("ELFO_HOME", &home)
        .stdout(Stdio::piped())
        .spawn_in_time()
        .expect("run the loader");
    let mut out = std::io::BufReader::new(follower.stdout.take().expect("piped"));
    let mut followed = String::new();
    std::io::BufRead::read_line(&mut out, &mut followed).expect("read");
    ok(&["exec", "u", "/bin/busybox", "touch", "/go"]);
    std::io::Read::read_to_string(&mut out, &mut followed).expect("read");
    assert!(follower.wait().expect("wait").success());
    let before = followed.strip_suffix("late\n").expect("the end");
    assert!(
        !before.is_empty() && before.lines().all(|l| l == "tick"),
        "{followed:?}"
    );
}

/// A restart policy has a `start` and a `die` for each run, and `start -a` follows the first.
#[test]
fn a_restart_policy_has_the_events_of_each_run() {
    let (home, ctx) = (folder("home-policy"), folder("ctx-policy"));
    if !image(&home, &ctx) {
        return;
    }
    let script = "echo run; sleep 1; exit 3";
    let policy = ["--restart", "on-failure:2", "bb", "sh", "-c", script];
    let expected = "create\nstart\ndie\nstart\ndie\nstart\ndie\n";
    let over = |name: &str| {
        let begin = std::time::Instant::now();
        // Nothing more can come once nobody supervises it: it is no longer listed.
        let filter = format!("name={name}");
        while (events(&home, name) != expected
            || !text(&elfo(&home, &["ps", "-q", "-f", &filter])).is_empty())
            && begin.elapsed().as_secs() < 60
        {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert_eq!(events(&home, name), expected);
    };
    let o = elfo(
        &home,
        &[&["run", "-d", "--name", "kept"], &policy[..]].concat(),
    );
    assert!(o.status.success(), "{}", describe(&o));
    over("kept");
    let o = elfo(
        &home,
        &[&["create", "--name", "seen"], &policy[..]].concat(),
    );
    assert!(o.status.success(), "{}", describe(&o));
    let o = elfo(&home, &["start", "-a", "seen"]);
    assert_eq!((o.status.code(), text(&o).as_str()), (Some(3), "run\n"));
    over("seen");
}

/// Somebody else who has a file of the record open for a moment (another `elfo`, the antivirus)
/// does not leave the name taken: `--rm` returns once the record is gone.
#[test]
fn a_removed_record_is_gone_when_run_returns() {
    use std::os::windows::fs::OpenOptionsExt;
    let (home, ctx) = (folder("home-eng-rm"), folder("ctx-eng-rm"));
    if !image(&home, &ctx) {
        return;
    }
    let record = home.join("containers").join("held");
    let spec = record.join("spec");
    let holder = std::thread::spawn(move || {
        for _ in 0..3000 {
            // Read and write shared, but not delete.
            if record.join("log").is_file()
                && let Ok(f) = std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(3)
                    .open(&spec)
            {
                std::thread::sleep(std::time::Duration::from_secs(3));
                drop(f);
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    });
    let run = ["run", "--rm", "--name", "held", "bb", "sleep", "1"];
    let o = elfo(&home, &run);
    assert!(o.status.success(), "{}", describe(&o));
    assert!(holder.join().expect("holder"), "the record was never seen");
    assert!(!home.join("containers").join("held").exists());
    let again = elfo(&home, &["run", "--rm", "--name", "held", "bb", "true"]);
    assert!(again.status.success(), "{}", describe(&again));
}

/// What `exec` starts dies alone: neither its faults nor a signal to its group reach the program of
/// the container.
#[test]
fn what_exec_starts_dies_alone() {
    let (home, ctx) = (folder("home-engalone"), folder("ctx-engalone"));
    if !image(&home, &ctx) {
        return;
    }
    let crash = ctx.join("mnt");
    std::fs::create_dir_all(&crash).expect("create");
    std::fs::copy(fixture("musl/crash"), crash.join("crash")).expect("copy");
    let volume = format!("{}:/f:ro", crash.display());
    let program = "/bin/busybox sleep 600 & wait";
    let o = elfo(
        &home,
        &[
            "run", "-d", "--name", "m", "-v", &volume, "bb", "sh", "-c", program,
        ],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let state = || {
        let format = "{{.State.Status}} {{.State.Pid}} {{.State.StartedAt}} {{.State.ExitCode}}";
        text(&elfo(&home, &["inspect", "-f", format, "m"]))
    };
    let sh = |line: &str| elfo(&home, &["exec", "m", "/bin/busybox", "sh", "-c", line]);
    let before = state();
    assert!(before.starts_with("running "), "{before}");
    for i in 0..10 {
        let o = elfo(&home, &["exec", "m", "/f/crash"]);
        assert_eq!(o.status.code(), Some(139), "{i}: {}", describe(&o));
        assert_eq!(state(), before, "{i}");
    }
    // Leader of its own session and group.
    let o = sh(
        "read pid name state parent group session rest </proc/$$/stat; echo $((pid - group)) $((pid - session))",
    );
    assert_eq!(text(&o), "0 0\n", "{}", describe(&o));
    let o = sh("kill -9 0");
    assert_eq!(o.status.code(), Some(137), "{}", describe(&o));
    assert_eq!(state(), before);
    let o = sh("kill -0 2 && /bin/busybox cat /proc/2/cmdline");
    assert!(text(&o).contains("sleep"), "{}", describe(&o));
    assert!(elfo(&home, &["rm", "-f", "m"]).status.success());
}

#[test]
fn create_makes_the_working_folder() {
    let (home, ctx) = (folder("home-engwd"), folder("ctx-engwd"));
    if !image(&home, &ctx) {
        return;
    }
    let o = elfo(
        &home,
        &["create", "--name", "w", "-w", "/made/here", "bb", "true"],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let o = elfo(&home, &["diff", "w"]);
    assert!(text(&o).contains("A /made/here"), "{}", describe(&o));
    let _ = elfo(&home, &["rm", "-f", "w"]);
}

#[test]
fn a_paused_container_is_read_and_listed_and_refuses_exec() {
    let (home, ctx) = (folder("home-frozen"), folder("ctx-frozen"));
    if !image(&home, &ctx) {
        return;
    }
    let run = |args: &[&str]| {
        let o = elfo(&home, args);
        (
            o.status.code(),
            String::from_utf8_lossy(&o.stdout).replace('\r', ""),
            String::from_utf8_lossy(&o.stderr).replace('\r', ""),
        )
    };
    let ok = |args: &[&str]| {
        let (code, out, err) = run(args);
        assert_eq!(code, Some(0), "{args:?}: {out}{err}");
        out
    };
    let script = "trap 'echo asked; exit 7' TERM; while :; do echo tick; \
                  /bin/busybox sleep 0.2; done";
    ok(&["run", "-d", "--name", "p", "bb", "sh", "-c", script]);
    let ticks = || ok(&["logs", "p"]).matches("tick").count();
    let wait_for_more = |than: usize| {
        let begin = std::time::Instant::now();
        while ticks() <= than {
            assert!(begin.elapsed().as_secs() < 60, "nothing runs");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    };
    wait_for_more(2);
    ok(&["pause", "p"]);
    let held = ticks();
    let (code, _, err) = run(&["exec", "p", "/bin/busybox", "true"]);
    assert_eq!(code, Some(1));
    assert!(
        err.contains(
            "Error response from daemon: Container p is paused, unpause the container before exec"
        ),
        "{err}"
    );
    let top = ok(&["top", "p"]);
    assert!(top.lines().count() >= 2, "{top}");
    // What another container of its PID namespace reads of it, all of it from the process.
    let reads = "cd /proc/1; for f in status stat maps smaps_rollup cmdline environ io limits; \
                 do /bin/busybox cat $f >/dev/null && echo $f; done; \
                 /bin/busybox grep -c busybox maps >/dev/null && echo mapped; \
                 /bin/busybox grep State status; /bin/busybox ls fd";
    let seen = ok(&[
        "run",
        "--rm",
        "--pid",
        "container:p",
        "bb",
        "sh",
        "-c",
        reads,
    ]);
    let expected = "status\nstat\nmaps\nsmaps_rollup\ncmdline\nenviron\nio\nlimits\nmapped\n\
                    State:\tS (sleeping)\n0\n1\n2\n";
    assert!(seen.starts_with(expected), "{seen}");
    assert_eq!(ticks(), held, "it ran while paused");
    assert!(run(&["pause", "p"]).2.contains("already paused"));
    ok(&["unpause", "p"]);
    wait_for_more(held);
    // `stop` thaws it, and it gets the signal.
    ok(&["pause", "p"]);
    ok(&["stop", "-t", "30", "p"]);
    assert!(ok(&["logs", "p"]).contains("asked"));
    assert_eq!(ok(&["wait", "p"]).trim(), "7");
    ok(&["rm", "p"]);
}

/// `attach`, `start` and `kill` of a paused container, as the client and the daemon do them.
#[test]
fn a_paused_container_refuses_attach_and_gets_its_signals() {
    let (home, ctx) = (folder("home-held"), folder("ctx-held"));
    if !image(&home, &ctx) {
        return;
    }
    let run = |args: &[&str]| {
        let o = elfo(&home, args);
        let err = String::from_utf8_lossy(&o.stderr).replace('\r', "");
        (o.status.code(), text(&o), err)
    };
    let ok = |args: &[&str]| {
        let (code, out, err) = run(args);
        assert_eq!(code, Some(0), "{args:?}: {out}{err}");
        out
    };
    let state = |name: &str| {
        let status = ok(&["inspect", "-f", "{{.State.Status}}", name]);
        status.trim().to_string()
    };
    let wait_for = |name: &str, what: &str| {
        let begin = std::time::Instant::now();
        while !ok(&["logs", name]).contains(what) {
            assert!(begin.elapsed().as_secs() < 60, "no {what} from {name}");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    };
    let script = "trap 'echo one' USR1; trap 'echo two; exit 7' USR2; echo up; \
                  while :; do /bin/busybox sleep 0.1; done";
    // `free` says nothing of the signal that stops it; `told` does.
    ok(&["run", "-d", "--name", "free", "bb", "sh", "-c", script]);
    let stop = "--stop-signal=USR2";
    ok(&[
        "run", "-d", stop, "--name", "told", "bb", "sh", "-c", script,
    ]);
    for name in ["free", "told"] {
        wait_for(name, "up");
        ok(&["pause", name]);
        assert_eq!(state(name), "paused");
    }
    let refused = |args: &[&str], what: &str| {
        let (code, out, err) = run(args);
        assert_eq!(code, Some(1), "{args:?}: {out}{err}");
        assert!(err.contains(what), "{args:?}: {err}");
    };
    refused(
        &["rm", "free"],
        "Error response from daemon: cannot remove container \"/free\": container is paused and must be unpaused first",
    );
    refused(
        &["attach", "free"],
        "You cannot attach to a paused container, unpause it first",
    );
    refused(
        &["start", "-a", "free"],
        "container free is paused, unpause the container before attach",
    );
    refused(
        &["start", "free"],
        "cannot start a paused container, try unpause instead",
    );
    assert_eq!(state("free"), "paused");

    ok(&["kill", "-s", "USR1", "free"]);
    assert_eq!(state("free"), "running");
    wait_for("free", "one");

    // Not the signal that stops it: it waits.
    ok(&["kill", "-s", "USR1", "told"]);
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert_eq!(state("told"), "paused");
    assert!(!ok(&["logs", "told"]).contains("one"));
    ok(&["unpause", "told"]);
    wait_for("told", "one");
    ok(&["pause", "told"]);
    ok(&["kill", "-s", "USR2", "told"]);
    assert_eq!(ok(&["wait", "told"]).trim(), "7");

    ok(&["pause", "free"]);
    ok(&["kill", "free"]);
    assert_eq!(ok(&["wait", "free"]).trim(), "137");
    refused(
        &["attach", "free"],
        "You cannot attach to a stopped container, start it first",
    );
    ok(&["rm", "free", "told"]);
}

/// What Docker's daemon refuses is written as its client does, and what the client itself refuses
/// has nothing before it.
#[test]
fn refusals_are_written_as_docker_does() {
    let (home, ctx) = (folder("home-refusals"), folder("ctx-refusals"));
    if !image(&home, &ctx) {
        return;
    }
    let ok = |args: &[&str]| {
        let o = elfo(&home, args);
        assert!(o.status.success(), "{args:?}: {}", describe(&o));
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    ok(&["run", "-d", "--name", "up", "bb", "sleep", "600"]);
    ok(&["create", "--name", "down", "bb", "true"]);
    let id = ok(&["inspect", "-f", "{{.Id}}", "up"]);
    let check = |args: &[&str], code: i32, said: &[&str]| {
        let o = elfo(&home, args);
        let err = String::from_utf8_lossy(&o.stderr).replace('\r', "");
        assert_eq!(err.lines().collect::<Vec<_>>(), said, "{args:?}");
        assert_eq!(o.status.code(), Some(code), "{args:?}: {err}");
    };
    let daemon = |args: &[&str], code: i32, said: &str| {
        check(
            args,
            code,
            &[&format!("Error response from daemon: {said}")],
        );
    };
    for command in ["stop", "rm", "pause", "logs", "top", "attach", "restart"] {
        daemon(&[command, "none"], 1, "No such container: none");
    }
    daemon(&["exec", "none", "true"], 1, "No such container: none");
    daemon(
        &["exec", "down", "true"],
        1,
        "container down is not running",
    );
    daemon(&["top", "down"], 1, "container down is not running");
    daemon(&["unpause", "up"], 1, "Container up is not paused");
    let said = "cannot kill container: down: container down is not running";
    daemon(&["kill", "down"], 1, said);
    let said = "cannot remove container \"/up\": container is running: stop the container before \
                removing or force remove";
    daemon(&["rm", "up"], 1, said);
    let taken = format!(
        "Conflict. The container name \"/up\" is already in use by container \"{id}\". You have to \
         remove (or rename) that container to be able to reuse that name."
    );
    daemon(&["create", "--name", "up", "bb"], 1, &taken);
    daemon(&["run", "-d", "--name", "up", "bb"], 125, &taken);
    let said = format!("Error when allocating new name: {taken}");
    daemon(&["rename", "down", "up"], 1, &said);
    let said = "Renaming a container with the same name as its current name";
    daemon(&["rename", "up", "up"], 1, said);
    daemon(&["image", "inspect", "none"], 1, "No such image: none");
    daemon(&["rmi", "none"], 1, "No such image: none");
    let said = "network none-such not found";
    daemon(&["run", "--network=none-such", "bb"], 125, said);
    let said = "conflicting options: hostname and the network mode";
    let joined = ["--network=container:up", "--hostname=h", "bb"];
    daemon(&[&["run"][..], &joined].concat(), 125, said);
    daemon(&[&["create"][..], &joined].concat(), 1, said);
    let said = "invalid IPC mode: bogus";
    daemon(&["run", "--ipc=bogus", "bb"], 125, said);
    check(
        &["start", "none"],
        1,
        &[
            "Error response from daemon: No such container: none",
            "Error: failed to start containers: none",
        ],
    );
    check(&["inspect", "none"], 1, &["Error: No such object: none"]);
    let said = "Error: No public port '80/tcp' published for up";
    check(&["port", "up", "80"], 1, &[said]);
    let said = "You cannot attach to a stopped container, start it first";
    check(&["attach", "down"], 1, &[said]);
    // `State.Error` is what the daemon says, without the words of the client.
    let o = elfo(
        &home,
        &["run", "-d", "--name", "bad", "--entrypoint=/none", "bb"],
    );
    let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
    assert!(err.starts_with("Error response from daemon: "), "{err}");
    let kept = ok(&["inspect", "-f", "{{.State.Error}}", "bad"]);
    assert!(
        !kept.is_empty() && !kept.contains("Error response"),
        "{kept}"
    );
    ok(&["rm", "-f", "up", "down", "bad"]);
}

/// `top`, as the `ps` of the daemon's machine shows the processes of a container.
#[test]
fn top_shows_the_commands_of_the_guest() {
    let (home, ctx) = (folder("home-top"), folder("ctx-top"));
    if !image(&home, &ctx) {
        return;
    }
    let ok = |args: &[&str]| {
        let o = elfo(&home, args);
        assert!(o.status.success(), "{args:?}: {}", describe(&o));
        text(&o)
    };
    // `sleep 501` is left by its parent, and the first process takes it.
    let script = "(/bin/busybox sleep 501 &); /bin/busybox sleep 502 & wait";
    ok(&["run", "-d", "--name", "t", "bb", "sh", "-c", script]);
    ok(&["exec", "-dt", "t", "/bin/busybox", "sleep", "503"]);
    let commands = |options: &[&str]| -> Vec<Vec<String>> {
        let out = ok(&[&["top", "t"], options].concat());
        let mut lines = out.lines().map(|l| {
            (l.split("  ").map(str::trim).filter(|w| !w.is_empty()))
                .map(str::to_string)
                .collect::<Vec<String>>()
        });
        let titles = lines.next().expect("the titles");
        std::iter::once(titles).chain(lines).collect()
    };
    let begin = std::time::Instant::now();
    let seen = loop {
        let seen = commands(&[]);
        if ["501", "502", "503"].iter().all(|n| {
            let whole = format!("/bin/busybox sleep {n}");
            seen.iter().any(|l| l.last() == Some(&whole))
        }) {
            break seen;
        }
        assert!(begin.elapsed().as_secs() < 60, "{seen:?}");
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    let titles = ["UID", "PID", "PPID", "C", "STIME", "TTY", "TIME", "CMD"];
    assert_eq!(seen[0], titles);
    let find = |what: &str| {
        let found = seen.iter().find(|l| l[7].ends_with(what));
        found.unwrap_or_else(|| panic!("no {what}: {seen:?}"))
    };
    let first = find(script);
    assert_eq!((&*first[0], &*first[5]), ("root", "?"));
    assert_eq!(find("sleep 501")[2], first[1]);
    assert_eq!(find("sleep 502")[2], first[1]);
    assert_eq!(find("sleep 503")[5], "pts/0");
    assert_eq!(seen.len(), 5, "{seen:?}");
    // The numbers are those that the container itself knows them by.
    assert_eq!((&*first[1], &*first[2]), ("1", "0"));
    let own = ok(&["exec", "t", "/bin/busybox", "ps", "-o", "pid,ppid,args"]);
    let own: Vec<Vec<&str>> = own
        .lines()
        .map(|l| l.split_whitespace().collect())
        .collect();
    for n in ["501", "502", "503"] {
        let there = own.iter().find(|l| l.last() == Some(&n));
        let there = there.unwrap_or_else(|| panic!("no {n}: {own:?}"));
        let here = find(&format!("sleep {n}"));
        assert_eq!([&*here[1], &*here[2]], there[..2], "{own:?}");
    }

    ok(&["pause", "t"]);
    assert_eq!(commands(&[]).len(), 5);
    let users = commands(&["aux"]);
    assert_eq!(users[0][0], "USER");
    assert!(users[1].last().is_some_and(|c| c.ends_with(script)));
    let few = commands(&["-eo", "pid,comm"]);
    assert_eq!(few[0], ["PID", "COMMAND"]);
    assert_eq!(few[1], [first[1].as_str(), "busybox"]);
    let o = elfo(&home, &["top", "t", "-o", "comm"]);
    assert_eq!(o.status.code(), Some(1));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains("Couldn't find PID field in ps output"),
        "{err}"
    );
    ok(&["rm", "-f", "t"]);
}

/// What the record of the run of container `name` is, and the number of the run.
fn record(home: &Path, name: &str) -> (PathBuf, u32) {
    let wanted = format!("name={name}");
    std::fs::read_dir(home.join("run"))
        .expect("the records")
        .filter_map(Result::ok)
        .find_map(|e| {
            let id: u32 = e.file_name().to_str()?.parse().ok()?;
            let text = std::fs::read_to_string(e.path()).ok()?;
            text.lines().any(|l| l == wanted).then(|| (e.path(), id))
        })
        .expect("the record of the container")
}

fn forget(record: &Path, key: &str) {
    let text = std::fs::read_to_string(record).expect("the record");
    let kept: String = (text.lines())
        .filter(|l| l.split_once('=').is_none_or(|(k, _)| k != key))
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(record, kept).expect("write the record");
}

/// The record as a version of Elfo with other structures in shared memory writes it.
fn of_another_shape(record: &Path) {
    let text = std::fs::read_to_string(record).expect("the record");
    let other: String = (text.lines())
        .map(|l| match l.split_once('=') {
            Some((k @ ("tree" | "heap"), _)) => format!("{k}=0123456789abcdef\n"),
            _ => format!("{l}\n"),
        })
        .collect();
    assert_ne!(text, other, "no shape in the record");
    std::fs::write(record, other).expect("write the record");
}

/// As `elfo pause` of 0.2.4 and before: every process of the run is suspended.
fn suspend_all(root: u32) {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SUSPEND_RESUME};
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtSuspendProcess(process: HANDLE) -> i32;
    }
    let mut left = vec![root];
    while let Some(pid) = left.pop() {
        left.extend(children(pid).into_iter().map(|c| c.0));
        // SAFETY: a handle opened and closed here, of a process the test started.
        unsafe {
            let h = OpenProcess(PROCESS_SUSPEND_RESUME, 0, pid);
            if !h.is_null() {
                NtSuspendProcess(h);
                CloseHandle(h);
            }
        }
    }
}

/// A command line of one version meets a container of another: nothing of the other's process
/// table is read, and a pause made by either is undone by the other.
#[test]
fn containers_and_commands_of_0_2_4_meet_these_without_being_misread() {
    let (home, ctx) = (folder("home-versions"), folder("ctx-versions"));
    if !image(&home, &ctx) {
        return;
    }
    let ok = |args: &[&str]| {
        let o = elfo(&home, args);
        assert_eq!(o.status.code(), Some(0), "{args:?}: {}", describe(&o));
        text(&o)
    };
    let script = "trap 'exit 7' TERM; while :; do echo tick; /bin/busybox sleep 0.2; done";
    ok(&["run", "-d", "--name", "p", "bb", "sh", "-c", script]);
    let ticks = || ok(&["logs", "p"]).matches("tick").count();
    let goes_on = |after: &str| {
        let (had, begin) = (ticks(), std::time::Instant::now());
        while ticks() <= had + 2 {
            assert!(begin.elapsed().as_secs() < 60, "nothing runs after {after}");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    };
    goes_on("the start");
    let (at, id) = record(&home, "p");

    // The `unpause` of 0.2.4 knows only of suspended processes: it takes the record back.
    ok(&["pause", "p"]);
    forget(&at, "paused");
    goes_on("the unpause of 0.2.4");

    // A container of 0.2.4 says nothing of its version.
    forget(&at, "tree");
    let join = elfo(
        &home,
        &["run", "--rm", "--pid", "container:p", "bb", "true"],
    );
    assert_ne!(join.status.code(), Some(0), "{}", describe(&join));
    assert!(
        String::from_utf8_lossy(&join.stderr).contains("another version of Elfo"),
        "{}",
        describe(&join)
    );
    ok(&["pause", "p"]);
    ok(&["unpause", "p"]);
    goes_on("an unpause of an older container");

    // Paused by the command line of 0.2.4.
    suspend_all(id);
    let mut lines = std::fs::read_to_string(&at).expect("the record");
    lines.push_str("paused=1\n");
    std::fs::write(&at, lines).expect("write the record");
    let held = ticks();
    std::thread::sleep(std::time::Duration::from_millis(700));
    assert_eq!(ticks(), held);
    ok(&["unpause", "p"]);
    goes_on("the unpause of a pause of 0.2.4");
    ok(&["rm", "-f", "p"]);
}

/// What needs the structures of a container of another version says so; the rest works, and it
/// can be stopped, killed and removed.
#[test]
fn a_container_of_another_shape_is_told_and_can_be_ended() {
    let (home, ctx) = (folder("home-shapes"), folder("ctx-shapes"));
    if !image(&home, &ctx) {
        return;
    }
    let ok = |args: &[&str]| {
        let o = elfo(&home, args);
        assert_eq!(o.status.code(), Some(0), "{args:?}: {}", describe(&o));
        text(&o)
    };
    let told = |o: &Output| String::from_utf8_lossy(&o.stderr).contains("another version of Elfo");
    let refused = |args: &[&str]| {
        let o = elfo(&home, args);
        assert_ne!(o.status.code(), Some(0), "{args:?}: {}", describe(&o));
        assert!(told(&o), "{args:?}: {}", describe(&o));
    };
    for name in ["mem", "mem2"] {
        let kind = ["--opt", "type=tmpfs", "--opt", "device=tmpfs", name];
        ok(&[&["volume", "create"][..], &kind].concat());
    }
    let script = "trap 'exit 7' TERM; echo up > /m/file; echo ready; \
                  while :; do /bin/busybox sleep 0.1; done";
    let start = |name: &str| {
        let with = ["--name", name, "--ipc", "shareable", "-v", "mem:/m"];
        ok(&[&["run", "-d"][..], &with, &["bb", "sh", "-c", script]].concat());
        let o = until(&home, &["logs", name], |o| text(o).contains("ready"));
        assert!(text(&o).contains("ready"), "{}", describe(&o));
        record(&home, name).0
    };
    let stats = |name: &str| elfo(&home, &["stats", "--no-stream", name]);

    // One of this version: all of it.
    let at = start("p");
    ok(&["run", "--rm", "--ipc", "container:p", "bb", "true"]);
    let seen = ok(&["run", "--rm", "-v", "mem:/x", "bb", "cat", "/x/file"]);
    assert_eq!(seen, "up\n");
    let o = stats("p");
    let pids = text(&o).split_whitespace().last().map(str::to_string);
    let pids = pids.and_then(|n| n.parse::<u32>().ok());
    assert!(pids.is_some_and(|n| n > 0) && !told(&o), "{}", describe(&o));

    ok(&[
        "run", "-d", "--name", "h", "--ipc", "host", "bb", "sleep", "60",
    ]);
    let host = |mode: &str| elfo(&home, &["run", "--rm", mode, "host", "bb", "true"]);
    for mode in ["--pid", "--ipc"] {
        let o = host(mode);
        assert!(o.status.success() && !told(&o), "{mode}: {}", describe(&o));
    }

    of_another_shape(&at);
    of_another_shape(&record(&home, "h").0);
    for (mode, names) in [
        ("--pid", "pid: host leaves out h, p:"),
        ("--ipc", "ipc: host leaves out h:"),
    ] {
        let o = host(mode);
        let err = String::from_utf8_lossy(&o.stderr).to_string();
        assert!(o.status.success(), "{mode}: {}", describe(&o));
        assert_eq!(err.matches(names).count(), 1, "{mode}: {err}");
        assert_eq!(
            err.matches("another version of Elfo").count(),
            1,
            "{mode}: {err}"
        );
    }
    ok(&["rm", "-f", "h"]);
    let o = stats("p");
    assert_eq!(o.status.code(), Some(0), "{}", describe(&o));
    assert_eq!(
        text(&o).split_whitespace().last(),
        Some("--"),
        "{}",
        describe(&o)
    );
    assert!(told(&o), "{}", describe(&o));
    refused(&["run", "--rm", "--pid", "container:p", "bb", "true"]);
    refused(&["run", "--rm", "--ipc", "container:p", "bb", "true"]);
    refused(&["run", "--rm", "-v", "mem:/x", "bb", "true"]);
    ok(&["run", "--rm", "-v", "mem2:/x", "bb", "true"]);
    let o = elfo(&home, &["volume", "rm", "mem"]);
    let says = String::from_utf8_lossy(&o.stderr).contains("volume is in use");
    assert!(says && o.status.code() != Some(0), "{}", describe(&o));
    ok(&["volume", "rm", "mem2"]);
    // What the container answers itself, or is in files, is as for any other.
    assert!(ok(&["top", "p"]).contains("sleep"));
    assert_eq!(ok(&["exec", "p", "/bin/busybox", "cat", "/m/file"]), "up\n");
    assert!(ok(&["ps"]).contains(" p"));
    assert!(ok(&["logs", "p"]).contains("ready"));
    assert_eq!(
        ok(&["inspect", "-f", "{{.State.Running}}", "p"]).trim(),
        "true"
    );
    ok(&["pause", "p"]);
    ok(&["unpause", "p"]);
    ok(&["stop", "p"]);
    let state = ["inspect", "-f", "{{.State.Status}} {{.State.ExitCode}}"];
    assert_eq!(ok(&[&state[..], &["p"]].concat()).trim(), "exited 7");
    ok(&["rm", "p"]);

    // 0.2.4 says nothing of its shape, and does not answer for its processes.
    let at = start("old");
    forget(&at, "tree");
    forget(&at, "heap");
    refused(&["top", "old"]);
    refused(&["run", "--rm", "-v", "mem:/x", "bb", "true"]);
    ok(&["kill", "old"]);
    ok(&["wait", "old"]);
    assert_eq!(ok(&[&state[..], &["old"]].concat()).trim(), "exited 137");
    ok(&["rm", "old"]);
    of_another_shape(&start("q"));
    ok(&["rm", "-f", "q"]);
    assert_eq!(ok(&["ps", "-aq"]), "");
    // Nobody holds the memory any more.
    ok(&["run", "--rm", "-v", "mem:/x", "bb", "true"]);
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&ctx);
}

/// `attach` to a container created with `-i` types into it. Created detached, its input stays
/// open when that of the client ends, and the client stays for its status.
#[test]
fn an_attached_client_types_into_the_container() {
    let (home, ctx) = (folder("home-type"), folder("ctx-type"));
    if !image(&home, &ctx) {
        return;
    }
    let attach = |args: &[&str], input: &[u8]| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(args)
            .env("ELFO_HOME", &home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn_in_time()
            .expect("run the loader");
        let mut stdin = child.stdin.take().expect("stdin");
        std::io::Write::write_all(&mut stdin, input).expect("write");
        child
    };
    let ended = |child: std::process::Child| ran(&child.wait_with_output().expect("wait"));
    let script = "read a; echo got=$a; read b; echo got=$b >&2; exit 5";
    let ok = |args: &[&str]| {
        let o = elfo(&home, args);
        assert!(o.status.success(), "{}", describe(&o));
        text(&o)
    };
    ok(&["run", "-di", "--name", "d", "bb", "sh", "-c", script]);
    // This one sees everything and types nothing.
    let mut watcher = attach(&["attach", "--no-stdin", "d"], b"not this\n");
    std::thread::sleep(std::time::Duration::from_millis(1500));
    assert!(watcher.try_wait().expect("wait").is_none());
    let mut first = attach(&["attach", "d"], b"one\n");
    std::thread::sleep(std::time::Duration::from_millis(1500));
    // The end of its input ended the attachment, not the container or the client.
    assert!(first.try_wait().expect("wait").is_none());
    let state = ["inspect", "-f", "{{.State.Running}}", "d"];
    assert_eq!(ok(&state).trim(), "true");
    let second = attach(&["attach", "--sig-proxy=false", "d"], b"two\n");
    assert_eq!(ended(first).0, Some(5));
    assert_eq!(ended(second).0, Some(5));
    let all = (Some(5), "got=one\n".to_string(), "got=two\n".to_string());
    assert_eq!(ended(watcher), all);
    ok(&["rm", "d"]);

    // Created to be attached to, its input ends with the client's.
    ok(&["create", "-i", "--name", "c", "bb", "wc", "-c"]);
    let big = vec![b'x'; 3 << 20];
    let mut child = attach(&["start", "-ai", "c"], &big);
    drop(child.stdin.take());
    assert_eq!(ended(child).1.trim(), (3 << 20).to_string());
    // Without `-i` there is no input to type into.
    ok(&[
        "run",
        "-d",
        "--name",
        "n",
        "bb",
        "sh",
        "-c",
        "/bin/busybox sleep 2; /bin/busybox wc -c",
    ]);
    assert_eq!(ended(attach(&["attach", "n"], b"lost\n")).1.trim(), "0");
}

/// Runs the loader with `input` in a pipe that ends after it, as `echo | elfo ...` does.
fn piped(home: &Path, args: &[&str], input: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(args)
        .env("ELFO_HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_in_time()
        .expect("run the loader");
    let mut stdin = child.stdin.take().expect("stdin");
    std::io::Write::write_all(&mut stdin, input).expect("write");
    drop(stdin);
    child.wait_with_output().expect("wait")
}

/// Reads a line and answers, some time after the client's input is over.
const ANSWER: &str = "read l; /bin/busybox sleep 0.3; echo \"got $l\"; echo err >&2; exit 7";

/// What the container writes after the end of the client's input still reaches the client, with the
/// status of the container.
#[test]
fn the_output_outlives_the_input_of_an_attached_client() {
    let (home, ctx) = (folder("home-drain"), folder("ctx-drain"));
    if !image(&home, &ctx) {
        return;
    }
    let o = elfo(
        &home,
        &["run", "-di", "--name", "x", "bb", "sh", "-c", ANSWER],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let all = (Some(7), "got hello\n".to_string(), "err\n".to_string());
    assert_eq!(ran(&piped(&home, &["attach", "x"], b"hello\n")), all);
}

/// The same when the record goes away with the container.
#[test]
fn a_removed_container_still_gives_its_client_output_and_status() {
    let (home, ctx) = (folder("home-drain-rm"), folder("ctx-drain-rm"));
    if !image(&home, &ctx) {
        return;
    }
    let options = ["run", "-di", "--rm", "--name", "x", "bb", "sh", "-c"];
    let o = elfo(&home, &[&options[..], &[ANSWER]].concat());
    assert!(o.status.success(), "{}", describe(&o));
    let all = (Some(7), "got hello\n".to_string(), "err\n".to_string());
    assert_eq!(ran(&piped(&home, &["attach", "x"], b"hello\n")), all);
    assert!(!home.join("containers").join("x").exists());
}

/// `--no-stdin`: what is in the pipe stays there, and the output comes all the same.
#[test]
fn a_client_without_stdin_types_nothing() {
    let (home, ctx) = (folder("home-no-stdin"), folder("ctx-no-stdin"));
    if !image(&home, &ctx) {
        return;
    }
    let o = elfo(
        &home,
        &["run", "-di", "--name", "x", "bb", "sh", "-c", ANSWER],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let all = (Some(7), "got second\n".to_string(), "err\n".to_string());
    std::thread::scope(|s| {
        let first = s.spawn(|| piped(&home, &["attach", "--no-stdin", "x"], b"first\n"));
        std::thread::sleep(std::time::Duration::from_secs(1));
        assert!(!first.is_finished());
        assert_eq!(ran(&piped(&home, &["attach", "x"], b"second\n")), all);
        assert_eq!(ran(&first.join().expect("client")), all);
    });
}

/// A foreground `run` is a client of its container, also without a terminal: others attach to it and
/// type, and it goes on when that client is killed.
#[test]
fn a_foreground_run_is_apart_from_its_client() {
    let (home, ctx) = (folder("home-front"), folder("ctx-front"));
    if !image(&home, &ctx) {
        return;
    }
    let share = folder("share-front");
    let volume = format!("{}:/share", share.display());
    // Its input ends with that client: it goes on until the test has seen it, however long that
    // takes, and leaves by itself if the test does not come.
    let script = "read a; echo a=$a; read b; n=0; while [ ! -e /share/$0 ] && [ $n -lt 600 ]; do \
                  /bin/busybox sleep 0.1; n=$((n+1)); done; echo b=$b; exit 7";
    for sandbox in ["2", "1", "0"] {
        let name = format!("f{sandbox}");
        let mut client = Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(["run", "-i", "--name", &name, "-v", &volume])
            .args(["bb", "sh", "-c", script, &name])
            .env("ELFO_HOME", &home)
            .env("ELFO_SANDBOX", sandbox)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn_in_time()
            .expect("run the loader");
        // `run -i` alone ends the input with its client's: this one does not end it.
        let typed = client.stdin.take().expect("stdin");
        until(&home, &["ps", "-q", "-f", &format!("name={name}")], |o| {
            !text(o).trim().is_empty()
        });
        let mut other = Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(["attach", &name])
            .env("ELFO_HOME", &home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn_in_time()
            .expect("run the loader");
        let mut to = other.stdin.take().expect("stdin");
        std::io::Write::write_all(&mut to, b"one\n").expect("write");
        let o = until(&home, &["logs", &name], |o| text(o).contains("a=one"));
        assert_eq!(text(&o), "a=one\n", "{sandbox}: {}", describe(&o));
        client.kill().expect("kill the client");
        client.wait().expect("wait");
        drop(typed);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!text(&elfo(&home, &["ps", "-q"])).trim().is_empty());
        std::fs::write(share.join(&name), "").expect("write");
        // Its input was closed with the client that was killed, as with Docker (`StdinOnce`).
        drop(to);
        let all = (Some(7), "a=one\nb=\n".to_string(), String::new());
        assert_eq!(ran(&other.wait_with_output().expect("wait")), all, "{name}");
        // The record says how the program ended, whatever process keeps it.
        let o = elfo(&home, &["wait", &name]);
        assert_eq!(text(&o), "7\n", "{name}: {}", describe(&o));
    }
}

/// Output, input and status go the same way with less of the sandbox, or none.
#[test]
fn without_the_sandbox_attach_is_the_same() {
    let (home, ctx) = (folder("home-bare"), folder("ctx-bare"));
    if !image(&home, &ctx) {
        return;
    }
    let bare = |sandbox: &str, args: &[&str], input: &[u8]| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(args)
            .env("ELFO_HOME", &home)
            .env("ELFO_SANDBOX", sandbox)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn_in_time()
            .expect("run the loader");
        std::io::Write::write_all(&mut child.stdin.take().expect("stdin"), input).expect("write");
        ran(&child.wait_with_output().expect("wait"))
    };
    let all = (Some(7), "got hello\n".to_string(), "err\n".to_string());
    for sandbox in ["0", "1"] {
        let front = ["run", "-i", "--rm", "bb", "sh", "-c", ANSWER];
        assert_eq!(bare(sandbox, &front, b"hello\n"), all, "{sandbox}");
        for more in [&["--rm"][..], &["--restart", "no"]] {
            let back = [&["run", "-di", "--name", "x"], more, &["bb", "sh", "-c"]].concat();
            let o = bare(sandbox, &[&back[..], &[ANSWER]].concat(), b"");
            assert_eq!(o.0, Some(0), "{o:?}");
            assert_eq!(bare(sandbox, &["attach", "x"], b"hello\n"), all);
        }
        let log = elfo(&home, &["logs", "x"]);
        assert_eq!(
            (text(&log).as_str(), &log.stderr[..]),
            ("got hello\n", &b"err\n"[..])
        );
        assert!(elfo(&home, &["rm", "x"]).status.success());
        // A policy has a process above the ones that hold each run.
        let back = ["run", "-di", "--restart", "always", "--name", "x", "bb"];
        let o = bare(sandbox, &[&back[..], &["sh", "-c", ANSWER]].concat(), b"");
        assert_eq!(o.0, Some(0), "{o:?}");
        assert_eq!(bare(sandbox, &["attach", "x"], b"hello\n"), all);
        assert!(elfo(&home, &["rm", "-f", "x"]).status.success());
    }
}

/// `rm -f` of a container whose restart policy is about to bring it back: no run begins after it.
#[test]
fn a_removed_container_is_not_brought_back() {
    let (home, ctx) = (folder("home-back"), folder("ctx-back"));
    if !image(&home, &ctx) {
        return;
    }
    let beats = home.join("beats");
    std::fs::create_dir_all(&beats).expect("create the folder");
    let volume = format!("{}:/beats", beats.display());
    // The first run ends at once; the next one stays, says that it is there and ignores the
    // signal of `stop`.
    let script = "trap '' TERM; [ -e /beats/$0.first ] || { echo > /beats/$0.first; exit 3; }; \
                  while :; do echo > /beats/$0; /bin/busybox sleep 0.1; done";
    let mut names = Vec::new();
    for sandbox in ["0", "1", "2"] {
        for delay in [0, 40, 80, 120, 160, 200] {
            let name = format!("s{sandbox}d{delay}");
            let run = ["run", "-d", "--restart", "always", "--name", &name];
            let program = ["-v", &volume, "bb", "sh", "-c", script, &name];
            let o = elfo_boxed(&home, sandbox, &[&run[..], &program].concat());
            assert!(o.status.success(), "{}", describe(&o));
            let first = beats.join(format!("{name}.first"));
            let begin = std::time::Instant::now();
            while !first.is_file() && begin.elapsed().as_secs() < 60 {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            std::thread::sleep(std::time::Duration::from_millis(delay));
            let o = elfo(&home, &["rm", "-f", &name]);
            assert!(o.status.success(), "{name}: {}", describe(&o));
            let _ = std::fs::remove_file(beats.join(&name));
            names.push(name);
        }
    }
    std::thread::sleep(std::time::Duration::from_secs(2));
    names.retain(|n| beats.join(n).exists());
    assert_eq!(names, Vec::<String>::new(), "still running");
    assert_eq!(text(&elfo(&home, &["ps", "-aq"])), "");
}

/// A restart policy brings the container back with an input for the next to attach.
#[test]
fn each_run_of_a_restart_policy_has_its_input() {
    let (home, ctx) = (folder("home-again"), folder("ctx-again"));
    if !image(&home, &ctx) {
        return;
    }
    let script = "echo up; read a; echo got=$a; exit 5";
    let options = ["run", "-di", "--restart", "always", "--name", "r"];
    let o = elfo(&home, &[&options[..], &["bb", "sh", "-c", script]].concat());
    assert!(o.status.success(), "{}", describe(&o));
    for turn in 1..=2 {
        let o = until(&home, &["logs", "r"], |o| {
            text(o).matches("up").count() == turn
        });
        assert_eq!(text(&o).matches("up").count(), turn, "{}", describe(&o));
        let mut child = Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(["attach", "r"])
            .env("ELFO_HOME", &home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn_in_time()
            .expect("run the loader");
        let line = format!("turn{turn}\n");
        let mut stdin = child.stdin.take().expect("stdin");
        std::io::Write::write_all(&mut stdin, line.as_bytes()).expect("write");
        let o = child.wait_with_output().expect("wait");
        let expected = (Some(5), format!("got={line}"));
        assert_eq!((o.status.code(), text(&o)), expected);
    }
    assert!(elfo(&home, &["rm", "-f", "r"]).status.success());
}

/// A published host port that is free now.
fn free_port() -> u16 {
    let l = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a port");
    l.local_addr().expect("address").port()
}

/// What the server behind the host's `port` says, within the deadline.
fn fetched(port: u16) -> String {
    use std::io::Read;
    let wait = std::time::Duration::from_secs(10);
    let begin = std::time::Instant::now();
    loop {
        let mut answer = String::new();
        if let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", port)) {
            let _ = s.set_read_timeout(Some(wait));
            let _ = s.read_to_string(&mut answer);
        }
        if !answer.is_empty() || begin.elapsed() > wait * 3 {
            return answer;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// A server on `ip:port` that says `word` to whoever connects.
fn server(word: &str, ip: &str, port: u16) -> String {
    format!(
        "exec /bin/busybox timeout -k 5 100 \
         /bin/busybox nc -lk -s {ip} -p {port} -e /bin/busybox echo {word}"
    )
}

/// What the server on `ip:port` says, asked until it is served.
fn get(ip: &str, port: u16) -> String {
    format!(
        "i=0; until said=$(/bin/busybox nc -w 5 {ip} {port} </dev/null) && [ -n \"$said\" ]; do \
         i=$((i+1)); [ $i -lt 300 ] || exit 1; /bin/busybox sleep 0.1; done; echo \"$said\""
    )
}

#[test]
fn network_of_another_container() {
    let (home, ctx) = (folder("home-netns"), folder("ctx-netns"));
    if !image(&home, &ctx) {
        return;
    }
    let ok = |args: &[&str]| {
        let o = elfo(&home, args);
        assert!(o.status.success(), "{args:?}: {}", describe(&o));
        text(&o)
    };
    let port = free_port();
    let publish = format!("{port}:8000");
    ok(&[
        "run",
        "-d",
        "--name",
        "elfonc-t",
        "-h",
        "shared-host",
        "--add-host",
        "db:10.1.2.3",
        "-p",
        &publish,
        "bb",
        "sh",
        "-c",
        // It serves on its loopback, and asks what a joined container serves there.
        &format!(
            "{{ {}; }} & {}; wait",
            server("target", "127.0.0.1", 7000),
            get("127.0.0.1", 8000)
        ),
    ]);
    let id = ok(&["inspect", "-f", "{{.Id}}", "elfonc-t"]);
    let id = id.trim();

    // Its loopback, names and interfaces.
    let script = format!(
        "{}; /bin/busybox hostname; /bin/busybox cat /etc/hosts /etc/resolv.conf; \
         /bin/busybox ip addr",
        get("127.0.0.1", 7000)
    );
    let own = ok(&["exec", "elfonc-t", "/bin/busybox", "ip", "addr"]);
    let seen = ok(&[
        "run",
        "--rm",
        "--name",
        "elfonc-a",
        "--network",
        "container:elfonc-t",
        "bb",
        "sh",
        "-c",
        &script,
    ]);
    assert!(seen.starts_with("target\nshared-host\n"), "{seen}");
    assert!(seen.contains("10.1.2.3\tdb"), "{seen}");
    for line in own.lines().filter(|l| l.contains("inet ")) {
        assert!(seen.contains(line), "{line:?} is not in {seen}");
    }

    // The other way, and the port the target publishes leads to whoever listens in it.
    ok(&[
        "run",
        "-d",
        "--name",
        "elfonc-b",
        "--net=container:elfonc-t",
        "bb",
        "sh",
        "-c",
        &server("joined", "0.0.0.0", 8000),
    ]);
    let got = until(&home, &["logs", "elfonc-t"], |o| text(o).contains("joined"));
    assert_eq!(text(&got), "joined\n", "{}", describe(&got));
    let answer = fetched(port);
    assert!(answer.contains("joined"), "{answer:?}");

    // /etc/hosts, /etc/hostname and /etc/resolv.conf are the same files in both.
    for (writer, reader) in [("elfonc-b", "elfonc-t"), ("elfonc-t", "elfonc-b")] {
        let write =
            format!("for f in hosts hostname resolv.conf; do echo '# {writer}' >> /etc/$f; done");
        ok(&["exec", writer, "/bin/busybox", "sh", "-c", &write]);
        for file in ["/etc/hosts", "/etc/hostname", "/etc/resolv.conf"] {
            let read = ok(&["exec", reader, "/bin/busybox", "cat", file]);
            assert!(read.contains(&format!("# {writer}\n")), "{file}: {read}");
        }
    }

    // One that joins a joined container is in the same namespace.
    let got = ok(&[
        "run",
        "--rm",
        "--name",
        "elfonc-c",
        "--network",
        "container:elfonc-b",
        "bb",
        "sh",
        "-c",
        &get("127.0.0.1", 7000),
    ]);
    assert_eq!(got, "target\n");

    // A port that one of them listens on is taken in the others, on any address of theirs.
    for taken in ["0.0.0.0 -p 7000", "127.0.0.1 -p 7000"] {
        let bind = format!("/bin/busybox timeout -k 5 20 /bin/busybox nc -l -s {taken}");
        let o = elfo(
            &home,
            &["exec", "elfonc-b", "/bin/busybox", "sh", "-c", &bind],
        );
        assert!(!o.status.success(), "{taken}: {}", describe(&o));
        assert!(
            String::from_utf8_lossy(&o.stderr).contains("in use"),
            "{taken}: {}",
            describe(&o)
        );
    }
    for taken in ["0.0.0.0 -p 8000", "127.0.0.1 -p 8000"] {
        let bind = format!("/bin/busybox timeout -k 5 20 /bin/busybox nc -l -s {taken}");
        let o = elfo(
            &home,
            &["exec", "elfonc-t", "/bin/busybox", "sh", "-c", &bind],
        );
        assert!(!o.status.success(), "{taken}: {}", describe(&o));
    }

    // The target starts again in a network of its own: who joined the one before is left with
    // the loopback, until it too starts again.
    let addresses = || ok(&["exec", "elfonc-b", "/bin/busybox", "ip", "addr"]);
    let outside = |all: &str| {
        all.lines()
            .any(|l| l.contains("inet ") && !l.contains("127."))
    };
    assert!(outside(&addresses()));
    ok(&["restart", "-t", "1", "elfonc-t"]);
    let alone = until(
        &home,
        &["exec", "elfonc-b", "/bin/busybox", "ip", "addr"],
        |o| !outside(&text(o)),
    );
    assert!(!outside(&text(&alone)), "{}", describe(&alone));
    let gone = "/bin/busybox nc -w 2 127.0.0.1 7000 </dev/null; echo end";
    let said = ok(&["exec", "elfonc-b", "/bin/busybox", "sh", "-c", gone]);
    assert_eq!(said, "end\n");
    ok(&["restart", "-t", "1", "elfonc-b"]);
    assert!(outside(&addresses()));
    let said = ok(&[
        "exec",
        "elfonc-b",
        "/bin/busybox",
        "sh",
        "-c",
        &get("127.0.0.1", 7000),
    ]);
    assert_eq!(said, "target\n");

    for name in ["elfonc-t", "elfonc-b"] {
        let mode = ok(&["inspect", "-f", "{{.HostConfig.NetworkMode}}", name]);
        let wanted = if name == "elfonc-t" {
            "bridge".to_string()
        } else {
            format!("container:{id}")
        };
        assert_eq!(mode.trim(), wanted, "{name}");
    }
    let o = elfo(&home, &["network", "connect", "bridge", "elfonc-b"]);
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("cannot be connected to any other network"),
        "{}",
        describe(&o)
    );
    ok(&["rm", "-f", "elfonc-b", "elfonc-t"]);
}

/// Without an interface, or with the machine's.
#[test]
fn network_of_a_container_without_networks() {
    let (home, ctx) = (folder("home-netns2"), folder("ctx-netns2"));
    if !image(&home, &ctx) {
        return;
    }
    let ok = |args: &[&str]| {
        let o = elfo(&home, args);
        assert!(o.status.success(), "{args:?}: {}", describe(&o));
        text(&o)
    };
    for mode in ["none", "host"] {
        let target = format!("elfonc-{mode}");
        let port = free_port();
        ok(&[
            "run",
            "-d",
            "--name",
            &target,
            "--network",
            mode,
            "bb",
            "sh",
            "-c",
            &server(mode, "127.0.0.1", port),
        ]);
        let network = format!("container:{target}");
        let script = format!("{}; /bin/busybox ip -o link", get("127.0.0.1", port));
        let seen = ok(&[
            "run",
            "--rm",
            "--network",
            &network,
            "bb",
            "sh",
            "-c",
            &script,
        ]);
        assert!(seen.starts_with(&format!("{mode}\n")), "{seen}");
        assert_eq!(seen.contains("eth0"), mode == "host", "{seen}");
        ok(&["rm", "-f", &target]);
    }
}

#[test]
fn network_of_another_container_refusals() {
    let (home, ctx) = (folder("home-netns3"), folder("ctx-netns3"));
    if !image(&home, &ctx) {
        return;
    }
    let ok = |args: &[&str]| {
        let o = elfo(&home, args);
        assert!(o.status.success(), "{args:?}: {}", describe(&o));
        text(&o)
    };
    let told = |args: &[&str], message: &str| {
        let o = elfo(&home, args);
        assert!(!o.status.success(), "{args:?}: {}", describe(&o));
        let said = String::from_utf8_lossy(&o.stderr).into_owned();
        assert!(said.contains(message), "{args:?}: {said}");
    };
    let joined = "--network=container:elfonc-s";
    told(&["create", joined, "bb"], "No such container: elfonc-s");
    told(
        &["create", "--network=container:", "bb"],
        "No such container: ",
    );
    ok(&["create", "--name", "elfonc-s", "bb", "true"]);
    let id = ok(&["inspect", "-f", "{{.Id}}", "elfonc-s"]);
    let not_running = format!(
        "cannot join network of a non running container: {}",
        id.trim()
    );
    for (option, message) in [
        (
            "-p=8080:80",
            "port publishing and the container type network mode",
        ),
        ("-P", "port publishing and the container type network mode"),
        (
            "--expose=80",
            "port exposing and the container type network mode",
        ),
        ("--hostname=h", "hostname and the network mode"),
        (
            "--add-host=a:1.2.3.4",
            "custom host-to-IP mapping and the network mode",
        ),
        ("--dns=1.1.1.1", "dns and the network mode"),
        (
            "--mac-address=02:42:ac:11:00:09",
            "mac-address and the network mode",
        ),
        (
            "--link=elfonc-s:x",
            "container type network can't be used with links",
        ),
        (
            "--network-alias=x",
            "network-scoped aliases are only supported for user-defined networks",
        ),
        (
            "--ip=172.17.0.9",
            "user specified IP address is supported on user defined",
        ),
        (
            "--network=mine",
            "cannot attach both user-defined and non-user-defined",
        ),
    ] {
        told(&["create", joined, option, "bb"], message);
    }
    // The creation succeeds, as in Docker; the start does not.
    told(
        &["run", "--name", "elfonc-r", joined, "bb", "true"],
        &not_running,
    );
    told(&["start", "elfonc-r"], &not_running);
    told(
        &["run", "-d", "--name", "elfonc-d", joined, "bb", "true"],
        &not_running,
    );
    let status = ok(&["inspect", "-f", "{{.State.Status}}", "elfonc-r"]);
    assert_eq!(status.trim(), "created");

    // A target that another version of Elfo started.
    ok(&["rm", "elfonc-s"]);
    ok(&[
        "run",
        "-d",
        "--name",
        "elfonc-s",
        "bb",
        "timeout",
        "-k",
        "5",
        "100",
        "/bin/busybox",
        "sleep",
        "90",
    ]);
    let (path, _) = record(&home, "elfonc-s");
    let other = "cannot join network of container elfonc-s: \
                 another version of Elfo started it, restart it with this one";
    forget(&path, "netns");
    told(&["run", "--rm", joined, "bb", "true"], other);
    ok(&["restart", "-t", "1", "elfonc-s"]);
    let (path, _) = record(&home, "elfonc-s");
    of_another_shape(&path);
    told(&["run", "--rm", joined, "bb", "true"], other);
    ok(&["rm", "-f", "elfonc-s", "elfonc-r", "elfonc-d"]);
}

/// Compose reaches it the same way, and recreates who joined a container it recreated.
#[test]
fn compose_network_of_another_service() {
    let (home, ctx) = (folder("home-netns4"), folder("ctx-netns4"));
    if !image(&home, &ctx) {
        return;
    }
    let file = ctx.join("compose.yaml");
    let yaml = format!(
        "name: elfonc\nservices:\n  web:\n    image: bb\n    entrypoint: [\"/bin/busybox\", \"sh\", \"-c\"]\n    \
         command: ['{}']\n  side:\n    image: bb\n    network_mode: service:web\n    \
         entrypoint: [\"/bin/busybox\", \"sh\", \"-c\"]\n    command: ['{}; exec /bin/busybox sleep 90']\n",
        server("web", "127.0.0.1", 7000).replace('$', "$$"),
        get("127.0.0.1", 7000).replace('$', "$$"),
    );
    std::fs::write(&file, yaml).expect("write");
    let f = file.to_str().expect("utf8");
    let ok = |args: &[&str]| {
        let o = elfo(&home, args);
        assert!(o.status.success(), "{args:?}: {}", describe(&o));
        text(&o)
    };
    let joined = |web: &str| {
        let mode = ok(&[
            "inspect",
            "-f",
            "{{.HostConfig.NetworkMode}}",
            "elfonc-side-1",
        ]);
        assert_eq!(mode.trim(), format!("container:{}", web.trim()));
        let logs = until(&home, &["logs", "elfonc-side-1"], |o| {
            text(o).contains("web")
        });
        assert!(text(&logs).contains("web"), "{}", describe(&logs));
    };
    let web = || ok(&["inspect", "-f", "{{.Id}}", "elfonc-web-1"]);
    ok(&["compose", "-f", f, "up", "-d"]);
    let first = web();
    joined(&first);
    ok(&["compose", "-f", f, "up", "-d", "--force-recreate", "web"]);
    ok(&["compose", "-f", f, "up", "-d"]);
    let second = web();
    assert_ne!(first, second);
    joined(&second);
    ok(&["compose", "-f", f, "down", "-t", "1"]);
}

/// `nc -lk -e` leaves descriptor 0 of the first process free: the input, output and error of an
/// `exec` and of a health check are their own all the same.
#[test]
fn exec_beside_a_first_process_without_a_standard_input() {
    let (home, ctx) = (folder("home-exec0"), folder("ctx-exec0"));
    if !image(&home, &ctx) {
        return;
    }
    let ok = |args: &[&str]| {
        let o = elfo(&home, args);
        assert!(o.status.success(), "{args:?}: {}", describe(&o));
        text(&o)
    };
    ok(&[
        "run",
        "-d",
        "--name",
        "elfonc-x",
        "--health-cmd",
        "/bin/busybox echo healthy",
        "--health-interval",
        "1s",
        "bb",
        "sh",
        "-c",
        // The health check is run by the shell of the image.
        &format!(
            "/bin/busybox ln -s busybox /bin/sh; {}",
            server("served", "127.0.0.1", 7000)
        ),
    ]);
    assert_eq!(
        ok(&["exec", "elfonc-x", "/bin/busybox", "echo", "plain"]),
        "plain\n"
    );
    let health = "{{range .State.Health.Log}}{{.Output}}{{end}}";
    let got = until(&home, &["inspect", "-f", health, "elfonc-x"], |o| {
        text(o).contains("healthy")
    });
    assert!(text(&got).contains("healthy"), "{}", describe(&got));
    ok(&["rm", "-f", "elfonc-x"]);
}

/// `elfo` with `ELFO_SANDBOX` as given ("" leaves it unset).
fn elfo_boxed(home: &Path, sandbox: &str, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_elfo"));
    command
        .args(args)
        .env("ELFO_HOME", home)
        .env_remove("ELFO_SANDBOX")
        .stdin(Stdio::null());
    if !sandbox.is_empty() {
        command.env("ELFO_SANDBOX", sandbox);
    }
    command.output_in_time().expect("run the loader")
}

/// The image `ru`: busybox and the `reuse` fixture.
fn reuse_image(home: &Path, ctx: &Path) -> bool {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return false;
    }
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::copy(fixture("musl/reuse"), ctx.join("reuse")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY reuse /bin/reuse\n",
    )
    .expect("write");
    let o = elfo(home, &["build", "-t", "ru", ctx.to_str().expect("utf8")]);
    assert!(o.status.success(), "{}", describe(&o));
    true
}

/// `EADDRINUSE` where Linux gives it and only there, in one container and in two of a network;
/// a joined container left alone gives the published ports back.
#[test]
fn ports_taken_as_linux_takes_them() {
    let (home, ctx) = (folder("home-reuse"), folder("ctx-reuse"));
    if !reuse_image(&home, &ctx) {
        return;
    }
    for sandbox in ["", "0"] {
        let run = |args: &[&str]| elfo_boxed(&home, sandbox, args);
        let ok = |args: &[&str]| {
            let o = run(args);
            assert!(o.status.success(), "{args:?}: {}", describe(&o));
            text(&o)
        };
        let rules = ok(&["run", "--rm", "ru", "/bin/reuse", "rules"]);
        assert_eq!(rules, "rules ok\n");

        let (port, shared) = (free_port(), free_port());
        let (publish, publish_shared) = (format!("{port}:7000"), format!("{shared}:7300"));
        ok(&[
            "run",
            "-d",
            "--name",
            "elfonc-t",
            "-p",
            &publish,
            "-p",
            &publish_shared,
            "ru",
            "/bin/reuse",
            "hold",
            "tcp",
            "0.0.0.0",
            "7300",
            "p",
            "90",
            "first",
        ]);
        ok(&[
            "run",
            "-d",
            "--name",
            "elfonc-j",
            "--network",
            "container:elfonc-t",
            "ru",
            "/bin/reuse",
            "hold",
            "tcp",
            "0.0.0.0",
            "7000",
            "-",
            "90",
            "joined",
        ]);
        assert_eq!(fetched(port), "joined\n");
        assert_eq!(fetched(shared), "first\n");
        for (address, options, answer) in [
            ("0.0.0.0", "p", "ok\n"),
            ("0.0.0.0", "-", "EADDRINUSE\n"),
            ("0.0.0.0", "a", "EADDRINUSE\n"),
            ("0.0.0.0", "pu", "EADDRINUSE\n"),
            ("127.0.0.1", "-", "EADDRINUSE\n"),
        ] {
            let o = run(&[
                "exec",
                "elfonc-j",
                "/bin/reuse",
                "try",
                "tcp",
                address,
                "7300",
                options,
            ]);
            assert_eq!(text(&o), answer, "{address} {options}: {}", describe(&o));
        }
        // A second listener with SO_REUSEPORT, in the other container: the port is served.
        ok(&[
            "exec",
            "-d",
            "elfonc-j",
            "/bin/reuse",
            "hold",
            "tcp",
            "0.0.0.0",
            "7300",
            "p",
            "60",
            "second",
        ]);
        assert!(["first\n", "second\n"].contains(&fetched(shared).as_str()));

        // A published port, served by the second of two sockets bound to it. Without the
        // sandbox its host port is the first one's from `bind` on.
        let late = free_port();
        let publish_late = format!("{late}:7400");
        ok(&[
            "run",
            "-d",
            "--name",
            "elfonc-l",
            "-p",
            &publish_late,
            "ru",
            "/bin/reuse",
            "late",
            "tcp",
            "0.0.0.0",
            "7400",
            "a",
            "60",
            "late",
        ]);
        if sandbox.is_empty() {
            assert_eq!(fetched(late), "late\n");
        }
        let inside = ok(&[
            "exec",
            "elfonc-l",
            "/bin/busybox",
            "sh",
            "-c",
            &get("127.0.0.1", 7400),
        ]);
        assert_eq!(inside, "late\n", "{sandbox}");
        ok(&["rm", "-f", "elfonc-l"]);

        // The published port the joined container served is the restarted target's to serve.
        ok(&["restart", "-t", "1", "elfonc-t"]);
        assert_eq!(fetched(shared), "first\n", "{sandbox}");
        ok(&[
            "exec",
            "-d",
            "elfonc-t",
            "/bin/reuse",
            "hold",
            "tcp",
            "0.0.0.0",
            "7000",
            "-",
            "60",
            "target",
        ]);
        assert_eq!(fetched(port), "target\n", "{sandbox}");
        // The joined one still serves itself on its own loopback.
        let inside = ok(&[
            "exec",
            "elfonc-j",
            "/bin/busybox",
            "sh",
            "-c",
            &get("127.0.0.1", 7000),
        ]);
        assert_eq!(inside, "joined\n");
        ok(&["rm", "-f", "elfonc-t", "elfonc-j"]);
    }
}

/// What the networks of a container say of its published ports, with and without the sandbox:
/// the address they are bound to, and none on an internal,
/// macvlan or ipvlan network.
#[test]
fn network_rules_of_a_plain_run() {
    let (home, ctx) = (folder("home-rules"), folder("ctx-rules"));
    if !reuse_image(&home, &ctx) {
        return;
    }
    // An address of the machine besides the loopback, if it has one.
    let lan = std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| s.connect("10.255.255.255:1").and_then(|()| s.local_addr()))
        .ok()
        .map(|a| a.ip())
        .filter(|ip| !ip.is_loopback() && !ip.is_unspecified());
    let reached = |ip: std::net::IpAddr, port| {
        let to = std::net::SocketAddr::new(ip, port);
        std::net::TcpStream::connect_timeout(&to, std::time::Duration::from_secs(5)).is_ok()
    };
    for args in [
        &["network", "create", "--internal", "inside"][..],
        &[
            "network",
            "create",
            "-o",
            "com.docker.network.bridge.host_binding_ipv4=127.0.0.1",
            "local",
        ],
        &["network", "create", "-d", "macvlan", "wire"],
        &["network", "create", "-d", "ipvlan", "link"],
    ] {
        let o = elfo(&home, args);
        assert!(o.status.success(), "{args:?}: {}", describe(&o));
    }
    for sandbox in ["", "0"] {
        for (network, ip, published) in [
            ("bridge", "127.0.0.1:", true),
            ("local", "", true),
            ("inside", "", false),
            ("wire", "", false),
            ("link", "", false),
        ] {
            let port = free_port();
            let publish = format!("{ip}{port}:7000");
            let o = elfo_boxed(
                &home,
                sandbox,
                &[
                    "run",
                    "-d",
                    "--name",
                    "elfonc-r",
                    "--network",
                    network,
                    "-p",
                    &publish,
                    "ru",
                    "/bin/reuse",
                    "hold",
                    "tcp",
                    "0.0.0.0",
                    "7000",
                    "-",
                    "60",
                    "hi",
                ],
            );
            assert!(o.status.success(), "{}", describe(&o));
            let logs = until(&home, &["logs", "elfonc-r"], |o| text(o).contains("ok"));
            assert_eq!(text(&logs), "ok\n");
            let local = reached([127, 0, 0, 1].into(), port);
            assert_eq!(local, published, "{network} {sandbox}");
            if let Some(lan) = lan {
                assert!(!reached(lan, port), "{network} {sandbox}");
            }
            let o = elfo(&home, &["rm", "-f", "elfonc-r"]);
            assert!(o.status.success(), "{}", describe(&o));
        }
    }
}

/// The writable layer stays across every way a container runs again, with and without the
/// sandbox, also one that ends before the first periodic save.
#[test]
fn files_stay_when_a_container_runs_again() {
    let (home, ctx) = (folder("home-kept"), folder("ctx-kept"));
    if !image(&home, &ctx) {
        return;
    }
    // Each run adds a mark and says how many there are.
    let mark = "echo x >>/marks; echo $(/bin/busybox wc -l </marks)";
    let stays = format!("{mark}; exec /bin/busybox sleep 60");
    for sandbox in ["", "0", "1"] {
        let ok = |args: &[&str]| {
            let o = elfo_boxed(&home, sandbox, args);
            assert!(o.status.success(), "{args:?}: {}", describe(&o));
            text(&o)
        };
        let marks = |count: usize| {
            let want: String = (1..=count).map(|n| format!("{n}\n")).collect();
            let logs = until(&home, &["logs", "elfonc-k"], |o| {
                text(o).len() >= want.len()
            });
            assert_eq!(text(&logs), want, "sandbox {sandbox}: {}", describe(&logs));
        };
        ok(&["run", "-d", "--name", "elfonc-k", "bb", "sh", "-c", &stays]);
        marks(1);
        ok(&["restart", "-t", "1", "elfonc-k"]);
        marks(2);
        ok(&["stop", "-t", "1", "elfonc-k"]);
        ok(&["start", "elfonc-k"]);
        marks(3);
        ok(&["kill", "elfonc-k"]);
        ok(&["wait", "elfonc-k"]);
        ok(&["start", "elfonc-k"]);
        marks(4);
        // Ended by itself: the record has the layer when `wait` is back.
        ok(&["rm", "-f", "elfonc-k"]);
        assert_eq!(
            ok(&["run", "--name", "elfonc-k", "bb", "sh", "-c", mark]),
            "1\n"
        );
        let again = ok(&["start", "-a", "elfonc-k"]);
        assert!(again.ends_with("2\n"), "sandbox {sandbox}: {again}");
        ok(&["rm", "elfonc-k"]);
        // Run again by its restart policy, and then by hand.
        let fails = format!("{mark}; exit 1");
        ok(&[
            "run",
            "-d",
            "--name",
            "elfonc-k",
            "--restart",
            "on-failure:2",
            "bb",
            "sh",
            "-c",
            &fails,
        ]);
        let logs = until(&home, &["logs", "elfonc-k"], |o| text(o).contains('3'));
        let said = text(&logs);
        let counted: Vec<&str> = said.lines().filter(|l| !l.starts_with('[')).collect();
        assert_eq!(counted, ["1", "2", "3"], "sandbox {sandbox}: {said}");
        ok(&["wait", "elfonc-k"]);
        ok(&["rm", "-f", "elfonc-k"]);
    }
}

/// The loader is killed by force (Task Manager, a crash): the container keeps what it saved last,
/// in the AppContainer and without it, and no layer file is left behind.
#[test]
fn a_killed_loader_keeps_the_last_save() {
    let (home, ctx) = (folder("home-crash"), folder("ctx-crash"));
    if !image(&home, &ctx) {
        return;
    }
    let stays = "echo x >>/marks; echo $(/bin/busybox wc -l </marks); exec /bin/busybox sleep 60";
    for sandbox in ["", "0", "1"] {
        let ok = |args: &[&str]| {
            let o = elfo_boxed(&home, sandbox, args);
            assert!(o.status.success(), "{args:?}: {}", describe(&o));
            text(&o)
        };
        ok(&["run", "-d", "--name", "elfonc-c", "bb", "sh", "-c", stays]);
        let id = &launcher(&home, "elfonc-c").to_string();
        // The autosave: a list of changes with the file in it.
        let entry = std::fs::read_to_string(home.join("run").join(id)).expect("registry");
        let field = |key: &str| entry.lines().find_map(|l| l.strip_prefix(key));
        let dir = field("layer_dir=")
            .or_else(|| field("ctl_dir="))
            .expect("a folder");
        let saved = Path::new(dir).join(format!("elfo-layer-{id}.changes"));
        let begin = std::time::Instant::now();
        while !std::fs::read_to_string(&saved).is_ok_and(|t| t.contains("/marks")) {
            assert!(begin.elapsed().as_secs() < 60, "{sandbox}: no autosave");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        taskkill(id);
        let state = until(
            &home,
            &[
                "inspect",
                "-f",
                "{{.State.Status}} {{.State.ExitCode}}",
                "elfonc-c",
            ],
            |o| text(o).starts_with("exited"),
        );
        assert_eq!(text(&state), "exited 137\n", "sandbox {sandbox}");
        ok(&["start", "elfonc-c"]);
        let logs = until(&home, &["logs", "elfonc-c"], |o| text(o).contains('2'));
        assert_eq!(text(&logs), "1\n2\n", "sandbox {sandbox}");
        ok(&["rm", "-f", "elfonc-c"]);
        let left: Vec<_> = std::fs::read_dir(home.join("layers"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert!(left.is_empty(), "sandbox {sandbox}: {left:?}");
    }
}

/// The loader is killed by force the moment after it wrote: the process above it, which holds the
/// files in memory with it, writes the layer. New, changed and deleted files, links, holes and what
/// is larger than a segment come back as they were.
#[test]
fn what_a_killed_loader_just_wrote_is_kept() {
    let (home, ctx) = (folder("home-salvage"), folder("ctx-salvage"));
    if !image(&home, &ctx) {
        return;
    }
    let guest = "B=/bin/busybox; \
        if [ ! -e /big ]; then \
            $B dd if=/dev/urandom of=/big bs=1024 count=5000 2>/dev/null; \
            $B dd of=/holes bs=1 seek=3000000 count=1 if=/dev/urandom 2>/dev/null; \
            $B mkdir /d; $B ln -s /big /d/l; $B rm /bin/sh; \
        fi; \
        echo x >>/marks; \
        echo $($B cat /d/l /holes | $B md5sum) $([ -e /bin/sh ] || echo gone) $($B wc -l </marks); \
        exec $B sleep 60";
    for sandbox in ["", "0", "1"] {
        let ok = |args: &[&str]| {
            let o = elfo_boxed(&home, sandbox, args);
            assert!(o.status.success(), "{args:?}: {}", describe(&o));
            text(&o)
        };
        ok(&[
            "run",
            "-d",
            "--name",
            "elfonc-s",
            "bb",
            "/bin/busybox",
            "sh",
            "-c",
            guest,
        ]);
        let first = until(&home, &["logs", "elfonc-s"], |o| text(o).contains('\n'));
        let first = text(&first);
        assert!(first.ends_with(" gone 1\n"), "sandbox {sandbox}: {first}");
        // The process that runs the guest, not the one above it, which outside a sandbox is not
        // the one the registry knows a detached container by either.
        let loader = ok(&["inspect", "-f", "{{.State.Pid}}", "elfonc-s"]);
        let keeps = launcher(&home, "elfonc-s").to_string();
        assert_eq!(loader.trim() == keeps, sandbox == "0", "sandbox {sandbox}");
        taskkill(loader.trim());
        until(
            &home,
            &["inspect", "-f", "{{.State.Status}}", "elfonc-s"],
            |o| text(o).starts_with("exited"),
        );
        ok(&["start", "elfonc-s"]);
        let logs = until(&home, &["logs", "elfonc-s"], |o| {
            text(o).lines().count() >= 2
        });
        let again = first.replace(" gone 1\n", " gone 2\n");
        assert_eq!(text(&logs), format!("{first}{again}"), "sandbox {sandbox}");
        ok(&["rm", "-f", "elfonc-s"]);
        let left: Vec<_> = std::fs::read_dir(home.join("layers"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert!(left.is_empty(), "sandbox {sandbox}: {left:?}");
    }
}

/// The same with Elfo started right inside a Job with limits of its own, as the runners of a CI and
/// the service managers do, and for a container with processors of its own.
#[test]
fn what_a_killed_loader_wrote_is_kept_inside_a_job_with_limits() {
    use windows_sys::Win32::System::JobObjects as jobs;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask};
    let (home, ctx) = (folder("home-injob"), folder("ctx-injob"));
    if !image(&home, &ctx) {
        return;
    }
    let (mut mine, mut all) = (0, 0);
    // SAFETY: valid pointers, and the pseudo-handle of this process.
    assert!(unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut mine, &mut all) } != 0);
    let guest = "/bin/busybox echo x >>/marks; echo $(/bin/busybox wc -l </marks); \
        exec /bin/busybox sleep 60";
    let cpu = mine.trailing_zeros().to_string();
    for sandbox in ["", "0", "1"] {
        for limits in [
            "processors",
            "memory and processes",
            "all",
            "of the container",
        ] {
            let what = format!("sandbox {sandbox}, limits: {limits}");
            let run = |args: &[&str]| {
                let mut command = Command::new(env!("CARGO_BIN_EXE_elfo"));
                command.args(args).env("ELFO_HOME", &home);
                command.env_remove("ELFO_SANDBOX");
                if !sandbox.is_empty() {
                    command.env("ELFO_SANDBOX", sandbox);
                }
                let o = command.output_under(|l| {
                    let basic = &mut l.BasicLimitInformation;
                    if ["processors", "all"].contains(&limits) {
                        basic.LimitFlags |= jobs::JOB_OBJECT_LIMIT_AFFINITY;
                        basic.Affinity = mine;
                    }
                    if ["memory and processes", "all"].contains(&limits) {
                        basic.LimitFlags |= jobs::JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                            | jobs::JOB_OBJECT_LIMIT_JOB_MEMORY
                            | jobs::JOB_OBJECT_LIMIT_PROCESS_MEMORY;
                        basic.ActiveProcessLimit = 60;
                        l.JobMemoryLimit = 12 << 30;
                        l.ProcessMemoryLimit = 6 << 30;
                    }
                });
                let o = o.expect("run the loader");
                assert!(o.status.success(), "{what}: {args:?}: {}", describe(&o));
                text(&o)
            };
            let mut args = vec!["run", "-d", "--name", "elfonc-j"];
            if limits == "of the container" {
                args.extend_from_slice(&["--cpuset-cpus", &cpu]);
            }
            args.extend_from_slice(&["bb", "sh", "-c", guest]);
            run(&args);
            let logs = until(&home, &["logs", "elfonc-j"], |o| text(o).contains('\n'));
            assert_eq!(text(&logs), "1\n", "{what}: {}", describe(&logs));
            taskkill(run(&["inspect", "-f", "{{.State.Pid}}", "elfonc-j"]).trim());
            until(
                &home,
                &["inspect", "-f", "{{.State.Status}}", "elfonc-j"],
                |o| text(o).starts_with("exited"),
            );
            run(&["start", "elfonc-j"]);
            let logs = until(&home, &["logs", "elfonc-j"], |o| {
                text(o).lines().count() >= 2
            });
            assert_eq!(text(&logs), "1\n2\n", "{what}: {}", describe(&logs));
            run(&["rm", "-f", "elfonc-j"]);
        }
    }
}

/// `State.Pid` is the process that runs the guest, also under a restart policy, and the commands
/// that look for the processes of a container find them.
#[test]
fn state_pid_is_the_process_of_the_guest() {
    let (home, ctx) = (folder("home-statepid"), folder("ctx-statepid"));
    if !image(&home, &ctx) {
        return;
    }
    // A file written in a run is there in the next one.
    let guest = "B=/bin/busybox; echo x >>/marks; $B sleep 120 & echo $($B wc -l </marks); wait";
    for sandbox in ["", "0", "1"] {
        for policy in ["no", "always"] {
            let what = format!("sandbox {sandbox}, restart {policy}");
            let ok = |args: &[&str]| {
                let o = elfo_boxed(&home, sandbox, args);
                assert!(o.status.success(), "{what}: {args:?}: {}", describe(&o));
                text(&o)
            };
            let pid = || ok(&["inspect", "-f", "{{.State.Pid}}", "elfonc-p"]);
            // Without the line that says it is started again.
            let marks = |o: &Output| {
                let said = text(o);
                let lines = said.lines().filter(|l| !l.starts_with("[loader]"));
                lines.map(|l| format!("{l}\n")).collect::<String>()
            };
            let ready = |lines: usize| {
                let logs = until(&home, &["logs", "elfonc-p"], |o| {
                    marks(o).lines().count() >= lines
                });
                let want: String = (1..=lines).map(|n| format!("{n}\n")).collect();
                assert_eq!(marks(&logs), want, "{what}");
            };
            let found = || {
                let stats = ["stats", "--no-stream", "--format", "{{.PIDs}}", "elfonc-p"];
                assert_eq!(ok(&stats).trim(), "2", "{what}");
                let top = ok(&["top", "elfonc-p", "-o", "pid,comm"]);
                assert_eq!(top.lines().count(), 3, "{what}: {top}");
                let sees = "ls -d /proc/[0-9]* | /bin/busybox wc -l; \
                    /bin/busybox tr '\\0' ' ' </proc/1/cmdline";
                let sees = ok(&[
                    "run",
                    "--rm",
                    "--pid",
                    "container:elfonc-p",
                    "bb",
                    "sh",
                    "-c",
                    &sees.replace("ls -d", "/bin/busybox ls -d"),
                ]);
                assert!(sees.contains("marks"), "{what}: {sees}");
            };
            let mut run = vec!["run", "-d", "--name", "elfonc-p", "--restart", policy];
            run.extend_from_slice(&["bb", "sh", "-c", guest]);
            ok(&run);
            ready(1);
            found();
            let first = pid();
            assert_eq!(
                first.trim() == launcher(&home, "elfonc-p").to_string(),
                sandbox == "0" && policy == "no",
                "{what}"
            );
            // The container answers to that number too.
            let name = ok(&["inspect", "-f", "{{.Name}}", first.trim()]);
            assert_eq!(name.trim(), "/elfonc-p", "{what}");
            taskkill(first.trim());
            if policy == "no" {
                let ended = ["inspect", "-f", "{{.State.Status}}", "elfonc-p"];
                until(&home, &ended, |o| text(o).starts_with("exited"));
                assert_eq!(pid().trim(), "0", "{what}");
                ok(&["start", "elfonc-p"]);
            }
            ready(2);
            found();
            assert!(!["0", first.trim()].contains(&pid().trim()), "{what}");
            // `kill` ends it for good, as Docker's does with a policy.
            ok(&["kill", pid().trim()]);
            let state = until(
                &home,
                &[
                    "inspect",
                    "-f",
                    "{{.State.Status}} {{.State.Pid}}",
                    "elfonc-p",
                ],
                |o| text(o).starts_with("exited"),
            );
            assert_eq!(text(&state), "exited 0\n", "{what}");
            ok(&["rm", "-f", "elfonc-p"]);
        }
    }
}

/// A container whose loader is killed from outside ended with 137, as Docker says of a `SIGKILL`,
/// and not with what Windows says of it, which a program may end with too.
#[test]
fn a_loader_killed_from_outside_ends_with_137() {
    let (home, ctx) = (folder("home-outside"), folder("ctx-outside"));
    if !image(&home, &ctx) {
        return;
    }
    let state = "{{.State.Status}} {{.State.ExitCode}} {{.State.OOMKilled}} {{.RestartCount}}";
    // It is up, and stays so until it is killed.
    let guest = "echo up; exec /bin/busybox sleep 120";
    for sandbox in ["", "0", "1"] {
        let ok = |args: &[&str]| {
            let o = elfo_boxed(&home, sandbox, args);
            assert!(o.status.success(), "{args:?}: {}", describe(&o));
            text(&o)
        };
        let ups = |n: usize| {
            until(&home, &["logs", "elfonc-k"], |o| {
                text(o).lines().filter(|l| *l == "up").count() >= n
            })
        };
        let kill = || {
            taskkill(ok(&["inspect", "-f", "{{.State.Pid}}", "elfonc-k"]).trim());
        };
        for (policy, restarts) in [
            ("no", 0),
            ("on-failure:1", 1),
            ("always", usize::MAX),
            ("unless-stopped", usize::MAX),
        ] {
            let what = format!("sandbox {sandbox}, restart {policy}");
            let since = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("a clock")
                .as_secs_f64()
                .to_string();
            let mut run = vec!["run", "-d", "--name", "elfonc-k", "--restart", policy];
            run.extend_from_slice(&["bb", "sh", "-c", guest]);
            ok(&run);
            ups(1);
            let waits = Command::new(env!("CARGO_BIN_EXE_elfo"))
                .args(["wait", "elfonc-k"])
                .env("ELFO_HOME", &home)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .spawn_in_time()
                .expect("wait");
            kill();
            for n in 1..=restarts.min(2) {
                let logs = ups(n + 1);
                let said = "[loader] container exited with 137; restarting";
                let all = text(&logs) + &String::from_utf8_lossy(&logs.stderr);
                assert_eq!(all.matches(said).count(), n, "{what}: {all}");
                let now = text(&until(&home, &["inspect", "-f", state, "elfonc-k"], |o| {
                    text(o).starts_with("running")
                }));
                assert!(now.starts_with("running "), "{what}: {now}");
                assert!(now.ends_with(&format!(" false {n}\n")), "{what}: {now}");
                if restarts < 2 || n < 2 {
                    kill();
                }
            }
            if restarts < 2 {
                let ended = until(&home, &["inspect", "-f", state, "elfonc-k"], |o| {
                    text(o).starts_with("exited")
                });
                let want = format!("exited 137 false {restarts}\n");
                assert_eq!(text(&ended), want, "{what}");
                let ps = ok(&["ps", "-a", "--format", "{{.Names}} {{.Status}}"]);
                assert!(ps.contains("elfonc-k Exited (137)"), "{what}: {ps}");
                assert_eq!(ok(&["wait", "elfonc-k"]), "137\n", "{what}");
            } else {
                ok(&["stop", "-t", "1", "elfonc-k"]);
            }
            let waited = waits.wait_with_output().expect("wait");
            assert_eq!(text(&waited), "137\n", "{what}: the wait from before");
            let until_now = ["events", "--since", &since, "--until", "0s"];
            let filters = ["--filter", "container=elfonc-k", "--filter", "event=die"];
            let died = ok(&[&until_now[..], &filters[..]].concat());
            let runs = if restarts < 2 { restarts + 1 } else { 3 };
            assert_eq!(died.lines().count(), runs, "{what}: {died}");
            assert_eq!(died.matches("exitCode=137").count(), runs, "{what}: {died}");
            ok(&["rm", "-f", "elfonc-k"]);
        }
        // Its own ends keep their codes, also the one that a killed process of Windows leaves.
        for code in [0, 1, 134] {
            let guest = format!("exit {code}");
            let o = elfo_boxed(
                &home,
                sandbox,
                &["run", "--name", "elfonc-k", "bb", "sh", "-c", &guest],
            );
            assert_eq!(o.status.code(), Some(code), "{}", describe(&o));
            let ended = ok(&["inspect", "-f", state, "elfonc-k"]);
            assert_eq!(ended, format!("exited {code} false 0\n"), "{sandbox}");
            ok(&["rm", "elfonc-k"]);
        }
        // The client that waits for it, also of one that is removed when it ends.
        let mut client = Command::new(env!("CARGO_BIN_EXE_elfo"));
        client
            .args(["run", "--rm", "--name", "elfonc-k", "bb", "sh", "-c", guest])
            .env("ELFO_HOME", &home)
            .env_remove("ELFO_SANDBOX")
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        if !sandbox.is_empty() {
            client.env("ELFO_SANDBOX", sandbox);
        }
        let mut client = client.spawn_in_time().expect("run");
        until(&home, &["ps", "--format", "{{.Names}}"], |o| {
            text(o).contains("elfonc-k")
        });
        ups(1);
        kill();
        let status = client.wait().expect("run");
        assert_eq!(status.code(), Some(137), "sandbox {sandbox}");
        assert_eq!(ok(&["ps", "-aq"]), "", "sandbox {sandbox}");
    }
}

/// The other processes of a container end with the first one, also when it is killed from outside.
#[test]
fn nothing_of_a_container_outlives_its_killed_loader() {
    let (home, ctx) = (folder("home-outlive"), folder("ctx-outlive"));
    if !image(&home, &ctx) {
        return;
    }
    let guest = "while :; do echo x >>/v/beats; /bin/busybox sleep 0.1; done & \
        exec /bin/busybox sleep 120";
    for sandbox in ["", "0", "1"] {
        let ok = |args: &[&str]| {
            let o = elfo_boxed(&home, sandbox, args);
            assert!(o.status.success(), "{args:?}: {}", describe(&o));
            text(&o)
        };
        let shared = ctx.join(format!("v{sandbox}"));
        std::fs::create_dir_all(&shared).expect("folder");
        let beats = || std::fs::metadata(shared.join("beats")).map_or(0, |m| m.len());
        let volume = format!("{}:/v", shared.display());
        let mut run = vec!["run", "-d", "--name", "elfonc-o", "-v", &volume];
        run.extend_from_slice(&["bb", "sh", "-c", guest]);
        ok(&run);
        let begin = std::time::Instant::now();
        while beats() < 6 {
            assert!(
                begin.elapsed().as_secs() < 60,
                "sandbox {sandbox}: no beats"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        taskkill(ok(&["inspect", "-f", "{{.State.Pid}}", "elfonc-o"]).trim());
        until(
            &home,
            &["inspect", "-f", "{{.State.Status}}", "elfonc-o"],
            |o| text(o).starts_with("exited"),
        );
        // What ends the others may still be at it.
        std::thread::sleep(std::time::Duration::from_millis(500));
        let last = beats();
        std::thread::sleep(std::time::Duration::from_secs(2));
        assert_eq!(beats(), last, "sandbox {sandbox}: it goes on");
        ok(&["rm", "-f", "elfonc-o"]);
    }
}

/// What nothing can still want is swept at a start: in the home and, from older builds, in
/// `%TEMP%` (here one of the test).
#[test]
fn a_start_sweeps_orphaned_layer_files() {
    let (home, ctx, temp) = (
        folder("home-orphans"),
        folder("ctx-orphans"),
        folder("temp-orphans"),
    );
    if !image(&home, &ctx) {
        return;
    }
    std::fs::create_dir_all(home.join("layers")).expect("folder");
    // No process has an id that is not a multiple of four.
    let gone = [
        temp.join("elfo-layer-4294967293.none"),
        temp.join("elfo-layer-4294967293.tar"),
        home.join("layers").join("elfo-restore-4294967293.changes"),
    ];
    // In `%TEMP%`, which other homes use too: kept while it is new, while its process is there, and
    // while a registry of the default home has its run.
    let user = temp.join("user");
    std::fs::create_dir_all(user.join(".elfo").join("run")).expect("folder");
    std::fs::write(user.join(".elfo").join("run").join("4294967285"), b"").expect("write");
    let fresh = temp.join("elfo-layer-4294967281.tar");
    let elsewhere = temp.join("elfo-layer-4294967285.tar");
    // This process was there before the file: it may be of a container it runs.
    let ours = temp.join(format!("elfo-layer-{}.tar", std::process::id()));
    let days_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 24 * 60 * 60);
    for path in gone.iter().chain([&fresh, &elsewhere, &ours]) {
        std::fs::write(path, b"x").expect("write");
        if path != &fresh {
            age(path, days_ago);
        }
    }
    let o = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(["run", "--rm", "bb", "true"])
        .env("ELFO_HOME", &home)
        .env("TEMP", &temp)
        .env("TMP", &temp)
        .env("USERPROFILE", &user)
        .env_remove("ELFO_KEEP_TEMP")
        .stdin(Stdio::null())
        .output_in_time()
        .expect("run the loader");
    assert!(o.status.success(), "{}", describe(&o));
    for path in &gone {
        assert!(!path.exists(), "{}", path.display());
    }
    for path in [&fresh, &elsewhere, &ours] {
        assert!(path.exists(), "{}", path.display());
    }
}

/// Makes the file as old as `at`: when it was made and last written.
fn age(path: &Path, at: std::time::SystemTime) {
    use std::os::windows::fs::FileTimesExt;
    let times = std::fs::FileTimes::new().set_modified(at).set_created(at);
    std::fs::File::options()
        .write(true)
        .open(path)
        .and_then(|f| f.set_times(times))
        .expect("set the times");
}
