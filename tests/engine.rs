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
