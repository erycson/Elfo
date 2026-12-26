//! A parent is told of its child's end before Windows is done with the process: nothing the child
//! held may still be there.

mod common;

use common::{InTime, describe, fixture, run_loader};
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
        .output_in_time()
        .expect("run the loader")
}

/// Until `text` is in the log of `name`.
fn logged(home: &Path, name: &str, text: &str) {
    for _ in 0..200 {
        let log = elfo(home, &["logs", name]);
        if String::from_utf8_lossy(&log.stdout).contains(text) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("{name} never said {text:?}");
}

/// One that comes with `exec` has its parent outside the container: PPid 0, while its children are
/// its own and their orphans go to the first process. The same as the first process of a program.
#[test]
fn what_exec_starts_has_no_parent_in_the_container() {
    let seen = "parent 0 0 0\norphan 1\n";
    let direct = run_loader(&fixture("musl/procexec"), &["parent"], &[]);
    assert_eq!(
        String::from_utf8_lossy(&direct.stdout),
        seen,
        "{}",
        describe(&direct)
    );

    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-execppid-{}", std::process::id()));
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(fixture("musl/procexec"), ctx.join("procexec")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY procexec /procexec\nENTRYPOINT [\"/procexec\"]\n",
    )
    .expect("write");
    let built = elfo(&home, &["build", "-t", "p:1", ctx.to_str().expect("utf8")]);
    assert!(built.status.success(), "{}", describe(&built));
    elfo(&home, &["run", "-d", "--name", "elfopn-exec", "p:1"]);
    logged(&home, "elfopn-exec", "ready");
    let out = elfo(&home, &["exec", "elfopn-exec", "/procexec", "parent"]);
    let _ = elfo(&home, &["rm", "-f", "elfopn-exec"]);
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        seen,
        "{}",
        describe(&out)
    );
}

#[test]
fn the_first_process_of_the_namespace_waits_for_the_orphans_of_other_containers() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-pidshare-{}", std::process::id()));
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(fixture("musl/pidshare"), ctx.join("pidshare")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY pidshare /pidshare\nENTRYPOINT [\"/pidshare\"]\n",
    )
    .expect("write");
    let run = |args: &[&str]| {
        let o = elfo(&home, args);
        (
            o.status.code(),
            String::from_utf8_lossy(&o.stdout).to_string(),
        )
    };
    assert_eq!(
        run(&["build", "-t", "p:1", ctx.to_str().expect("utf8")]).0,
        Some(0)
    );
    run(&["run", "-d", "--name", "t", "p:1", "wait", "8"]);
    logged(&home, "t", "ready");
    // By way of one that joined: its namespace is the same.
    let joined = ["run", "-d", "--name", "k", "--pid", "container:t", "p:1"];
    run(&[&joined[..], &["pause"]].concat());
    let sharing = ["run", "--rm", "--pid", "container:k", "p:1"];
    let join = |what: &str| run(&[&sharing[..], &[what]].concat());
    let look = join("look").1;
    // While the first process of the container runs, and its orphans end one after the other.
    let gone = "first: -1 No child process\n";
    assert_eq!(
        join("leave"),
        (
            Some(0),
            format!("orphan 31: parent 1\n{gone}{gone}orphan 33: parent 1\n{gone}{gone}")
        )
    );
    logged(&home, "t", "code 34");
    // It ends, and what it leaves is killed, as Docker does with a shared namespace.
    assert_eq!(join("end").0, Some(5));
    logged(&home, "t", "code 35");
    // It is killed itself.
    let joined = ["run", "-d", "--name", "j", "--pid", "container:t", "p:1"];
    run(&[&joined[..], &["killed"]].concat());
    logged(&home, "j", "ready");
    let (code, _) = run(&["kill", "j"]);
    assert_eq!(code, Some(0));
    let ended = run(&["wait", "t"]);
    let log = run(&["logs", "t"]).1;
    // The namespace ended with its first process, and all in it with that.
    let ended = (ended, run(&["wait", "k"]).1);
    let _ = elfo(&home, &["rm", "-f", "j", "k", "t"]);
    let _ = std::fs::remove_dir_all(&root);
    let mut lines: Vec<&str> = log.lines().collect();
    // Those of `leave`, which goes on when the pipe of the orphan closes, and then two at a time:
    // in any order.
    for group in [1..5, 5..7, 7..9] {
        if let Some(p) = lines.get_mut(group) {
            p.sort_unstable();
        }
    }
    let line = |how: &str| format!("{how}: Z parent 1, SIGCHLD 1, reaped 1");
    let expected = [
        "ready".to_string(),
        line("code 31"),
        line("code 32"),
        line("code 33"),
        line("code 34"),
        line("code 35"),
        line("signal 9"),
        line("code 36"),
        line("signal 9"),
        "then -1 No child process".to_string(),
    ];
    assert_eq!(lines, expected, "{ended:?}");
    assert_eq!(ended.1, "137\n");
    // The guest shows only the start of each file: the last field is the -1 of no terminal.
    let shown = "stat: 1 (pidshare) S 0 1 1 0 -\nstatus: Name:\tpidshare\nmaps: ";
    assert!(look.starts_with(shown), "{look}");
    for text in [
        "limits: Limit ",
        "cgroup: 0::/\n",
        "io: rchar: ",
        "exe: /pidshare\nfd: opened\n",
        "kill 0: 0, parent 0, tasks 1\n",
    ] {
        assert!(look.contains(text), "{text:?} not in\n{look}");
    }
    assert!(!look.contains("No such file"), "{look}");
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
