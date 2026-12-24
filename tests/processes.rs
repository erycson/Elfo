//! fork, exec, pipes, wait, basic signals, poll, select and epoll.

mod common;
use common::{describe, fixture, run_loader};
use std::path::PathBuf;

/// Own root: the test creates files in the guest's root.
fn root_with(origin: PathBuf, name: &str, destination: &str) -> (PathBuf, PathBuf) {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-{name}-{}", std::process::id()));
    let program = root.join(destination);
    std::fs::create_dir_all(program.parent().expect("program folder")).expect("create the root");
    std::fs::create_dir_all(root.join("tmp")).expect("create /tmp");
    std::fs::copy(origin, &program).expect("copy the program");
    (root, program)
}

fn processes(name: &str, extra: &[(&str, &str)]) {
    let (root, program) = root_with(fixture("musl/processes"), name, "processes");
    let mut env = vec![("ELFO_ROOT", root.to_str().expect("path in UTF-8"))];
    env.extend_from_slice(extra);
    let out = run_loader(&program, &[], &env);
    std::fs::remove_dir_all(&root).expect("clean up the root");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "processes: all good\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn with_trampolines() {
    processes("proc-tramp", &[]);
}

#[test]
fn without_trampolines() {
    processes("proc-veh", &[("ELFO_NO_TRAMP", "1")]);
}

#[test]
fn with_tmpfs_in_ram() {
    processes("proc-ram", &[("ELFO_TMPFS", "/ram")]);
}

#[test]
fn waits() {
    for (name, extra) in [
        ("wait-tramp", None),
        ("wait-veh", Some(("ELFO_NO_TRAMP", "1"))),
    ] {
        let (root, program) = root_with(fixture("musl/waits"), name, "waits");
        let mut env = vec![("ELFO_ROOT", root.to_str().expect("path in UTF-8"))];
        env.extend(extra);
        let out = run_loader(&program, &[], &env);
        std::fs::remove_dir_all(&root).expect("clean up the root");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "waits: all good\n",
            "{}",
            describe(&out)
        );
    }
}

#[test]
fn busybox_shell() {
    let origin = fixture("alpine/busybox");
    if !origin.exists() {
        eprintln!("no fixtures/alpine/busybox: test skipped");
        return;
    }
    let (root, program) = root_with(origin, "proc-ash", "bin/busybox");
    let env = [("ELFO_ROOT", root.to_str().expect("path in UTF-8"))];
    let install = run_loader(&program, &["--install", "-s", "/bin"], &env);
    assert_eq!(install.status.code(), Some(0), "{}", describe(&install));
    let script = r#"export PATH=/bin
echo a | cat
seq 1 30 | sort -rn | head -n 2
yes | head -n 2
x=$(echo inside); echo $x
(cd /tmp; echo f > f; cat f | tr a-z A-Z)
sleep 0 & wait $!; echo st=$?
sh -c "exit 5"; echo $?
trap "echo caught" INT; kill -INT $$; echo end
printf "one\ntwo\n" | while read v; do echo v=$v; done
read -t 1 v < /dev/null || echo no-input"#;
    let out = run_loader(&program, &["sh", "-c", script], &env);
    std::fs::remove_dir_all(&root).expect("clean up the root");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "a\n30\n29\ny\ny\ninside\nF\nst=0\n5\ncaught\nend\nv=one\nv=two\nno-input\n",
        "{}",
        describe(&out)
    );
}

/// Forks while a thread of the loader is busy: no child inherits one of its locks taken.
#[test]
fn forks_beside_the_loader_threads() {
    let out = run_loader(&fixture("musl/forkrace"), &["1500"], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "ok\n",
        "{}",
        describe(&out)
    );
}

#[test]
fn a_pending_connect_ends_in_the_fork_child_too() {
    let out = run_loader(&fixture("musl/forkconnect"), &[], &[]);
    let text = String::from_utf8_lossy(&out.stdout);
    // Without a network the connect fails at once and there is nothing to see.
    assert!(
        text == "child: ready 1 error yes\nok\n" || text == "not pending\n",
        "{}",
        describe(&out)
    );
}

/// A signal sent while the target is raising the int3 of a system call does not end the process.
#[test]
fn signals_during_system_calls() {
    let out = run_loader(
        &fixture("musl/sigstorm"),
        &["20000"],
        &[("ELFO_NO_TRAMP", "1")],
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "ok\n",
        "{}",
        describe(&out)
    );
}

/// As when pid 1 of a PID namespace ends. The children hold the output, so one that ran on would
/// show in it.
#[test]
fn what_is_left_ends_with_the_first_process() {
    let out = run_loader(&fixture("musl/leftover"), &[], &[("ELFO_SANDBOX", "0")]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "first process ends\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
}
