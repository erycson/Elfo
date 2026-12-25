//! A parent is told of its child's end before Windows is done with the process: nothing the child
//! held may still be there.

mod common;

use common::{describe, fixture, run_loader};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

#[test]
fn wait_reports_a_child_that_holds_nothing() {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-reap-{}", std::process::id()));
    std::fs::create_dir_all(root.join("tmp")).expect("test root");
    let env = [("ELFO_ROOT", root.to_str().expect("path in UTF-8"))];
    let out = run_loader(&fixture("musl/reap"), &[], &env);
    let _ = std::fs::remove_dir_all(&root);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && text.contains("reaped ok"),
        "{}",
        describe(&out)
    );
}

/// What `orphans` says as pid 1.
const ORPHANS: &str = "\
reaper 1
running: child 1 code 7, orphan code 41, then ECHILD
zombie: child 1 code 7, orphan code 42, then ECHILD
killed: child 1 signal 9, orphan code 41, then ECHILD
by signal: child 1 code 7, orphan signal 15, then ECHILD
both killed: child 1 signal 9, orphan code 41, then ECHILD
zombie of killed: child 1 signal 9, orphan code 42, then ECHILD
family: 6 waited, 3 killed, codes add to 66, then No child process
own: 1 (orphans) Z parent 1 group 1 session 1
own: 1 cmdline 0 exe -1 listed 1 kill 0 group 1, reaped: listed 0 kill -1 tasks -1
taken: 1 (orphans) Z parent 1 group 1 session 1
taken: 1 cmdline 0 exe -1 listed 1 kill 0 group 1, reaped: listed 0 kill -1 tasks -1
many: 301, then No child process
signals: 2
ignored: -1 No child process
processes 1
";

#[test]
fn the_first_process_waits_for_the_orphans() {
    let out = run_loader(&fixture("musl/orphans"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        ORPHANS,
        "{}",
        describe(&out)
    );
}

#[test]
fn a_child_subreaper_waits_for_what_the_killed_leave() {
    let out = run_loader(&fixture("musl/orphans"), &["sub"], &[]);
    let expected = ORPHANS
        .replace("reaper 1", "reaper 2")
        .replace("processes 1", "processes 2");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "{}",
        describe(&out)
    );
}

fn elfo(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(args)
        .env("ELFO_HOME", home)
        .stdin(Stdio::null())
        .output()
        .expect("run the loader")
}

#[test]
fn the_command_of_a_container_waits_for_the_orphans() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-orphans-{}", std::process::id()));
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::copy(fixture("musl/orphans"), ctx.join("orphans")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY orphans /bin/orphans\nRUN [\"/bin/busybox\", \"--install\", \"-s\", \"/bin\"]\nENV PATH=/bin\n",
    )
    .expect("write");
    let ok = |args: &[&str]| {
        let o = elfo(&home, args);
        assert!(o.status.success(), "{args:?}: {}", describe(&o));
        String::from_utf8_lossy(&o.stdout).to_string()
    };
    ok(&["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);
    assert_eq!(ok(&["run", "--rm", "bb:1", "orphans"]), ORPHANS);
    // docker-init reaps them: the program below it never hears of them.
    assert_eq!(
        ok(&["run", "--rm", "--init", "bb:1", "orphans", "init"]),
        "reaper 1\n\
         init: child 1 code 7, waitpid=-1 No child process, then ECHILD\n\
         init: child 1 code 7, waitpid=-1 No child process, then ECHILD\n\
         processes 2\n"
    );
    // What a command of `exec` leaves is an orphan of the container.
    ok(&["run", "-d", "--name", "one", "bb:1", "orphans", "one"]);
    ok(&["exec", "one", "sh", "-c", "sh -c 'sleep 0.5; exit 5' &"]);
    ok(&["wait", "one"]);
    assert_eq!(ok(&["logs", "one"]), "one: code 5\n");
    let _ = std::fs::remove_dir_all(&root);
}
