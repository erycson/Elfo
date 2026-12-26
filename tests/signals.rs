//! Signals: siginfo/ucontext, faults, timers, interruption and signals between processes.

mod common;

use common::{InTime, describe, fixture, run_loader};
use std::os::windows::process::CommandExt;
use std::process::Command;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const OUTPUT: &str = "faults ok\nsiginfo ok\nclocks ok\navx ok\ndescriptor ok\nwaits ok\nrestarts ok\nthreads ok\nprocesses ok\nsignals: all good\n";

fn signals(env: &[(&str, &str)]) {
    let out = run_loader(&fixture("musl/signals"), &[], env);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        OUTPUT,
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn with_trampolines() {
    signals(&[]);
}

#[test]
fn without_trampolines() {
    signals(&[("ELFO_NO_TRAMP", "1")]);
}

/// The CPU timers count the work of a program and not its waits, and ITIMER_VIRTUAL not the system's.
#[test]
fn cpu_timers_count_the_work() {
    let out = run_loader(&fixture("musl/cputimer"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "waited: nearly free\nworked: in time\nvirtual: only the program\n",
        "{}",
        describe(&out)
    );
}

/// A signal is delivered to a thread that makes no call after it, wherever it was caught.
#[test]
fn a_signal_reaches_a_thread_that_only_computes() {
    let out = run_loader(&fixture("musl/late"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "0 late of 2000\n",
        "{}",
        describe(&out)
    );
}

/// A signal always ends the wait of a write in a full pipe, and what the reader took is counted.
#[test]
fn a_signal_ends_a_write_that_waits_in_a_pipe() {
    let out = run_loader(&fixture("musl/pipesignal"), &[], &[]);
    let mut lines: Vec<_> = std::str::from_utf8(&out.stdout)
        .expect("text")
        .lines()
        .collect();
    // The reader and the writer tell of it each when it is done.
    lines.sort_unstable();
    assert_eq!(
        lines,
        ["ended 20 of 20", "read 165536 same 1", "wrote 165536"],
        "{}",
        describe(&out)
    );
}

/// None waits for a system call that the program never makes.
#[test]
fn signals_reach_a_program_that_only_computes() {
    let out = run_loader(&fixture("musl/signals_computing"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "lost 0 enough 1\nended by 9\n",
        "{}",
        describe(&out)
    );
}

#[test]
fn parent_death_signal_and_sync_file_range() {
    let out = run_loader(&fixture("musl/pdeath"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "asked 10 got 10\nsync 0 0 -1\n",
        "{}",
        common::describe(&out)
    );
}

/// What `setpriv` and `gosu` do to leave root: the same answers as Linux.
#[test]
fn keepcaps_across_setresuid() {
    let out = run_loader(&fixture("musl/keepcaps"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "keep 0 bits 16 uid 0 eff 0 prm 1\ngid -1 then 0 groups 0 ambient 0 uid 999\n",
        "{}",
        describe(&out)
    );
}

/// A non-blocking AF_UNIX stream that fills up gives EAGAIN, never a broken pipe.
#[test]
fn unix_stream_keeps_flowing_when_full() {
    let out = run_loader(&fixture("musl/unixflow"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "got 4194304 bad -1 status 0\n",
        "{}",
        describe(&out)
    );
}

/// epoll, poll and select over several sockets: the same answers as Linux.
#[test]
fn readiness_of_many_sockets() {
    let out = run_loader(&fixture("musl/manysock"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "idle 0:\nwritten 3: 1=1 5=1 6=1\nagain 2: 1=1 6=1\nclosed 1: 3=11\n\
         connect 1: 8=1\noutput 1: 2=4\npoll 2: 5=1 7=1\nselect 2: 5 7\n",
        "{}",
        describe(&out)
    );
}

/// Little CPU and a timer firing: a local connect is not cut by it, and a forked child that
/// waits on a socket keeps its stack.
#[test]
fn unix_connect_under_signals_and_fork() {
    let root = concat!(env!("CARGO_TARGET_TMPDIR"), "/unixintr");
    std::fs::create_dir_all(root).unwrap();
    let env = [("ELFO_LIMIT_CPU_RATE", "50"), ("ELFO_ROOT", root)];
    let out = run_loader(&fixture("musl/unixintr"), &[], &env);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "bad=0\neintr=0\n",
        "{}",
        describe(&out)
    );
}

/// pid_namespaces(7): the first process gets from its own namespace only what it handles, not even
/// SIGKILL; its faults still end it.
#[test]
fn init_of_the_namespace_is_shielded_from_it() {
    for env in [
        &[][..],
        &[("ELFO_NO_TRAMP", "1")][..],
        &[("ELFO_SANDBOX", "0")][..],
    ] {
        let out = run_loader(&fixture("musl/pidone"), &[], env);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "pid1: all good\n",
            "{env:?} {}",
            describe(&out)
        );
    }
    // A fault with SIGSEGV ignored, and `abort`, whose last resort is a fault.
    for mode in ["segv", "abort"] {
        let out = run_loader(&fixture("musl/pidone"), &[mode], &[]);
        assert_eq!(out.status.code(), Some(139), "{mode} {}", describe(&out));
    }
}

/// Runs when dropped.
struct Ended<F: Fn()>(F);

impl<F: Fn()> Drop for Ended<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

/// `kill -s` and `stop` come from a parent namespace and reach pid 1 alone: without a handler it
/// drops them, and `stop` ends it with SIGKILL after the grace period. docker-init (`--init`)
/// hands them on to the program.
#[test]
fn signals_from_outside_the_container() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        eprintln!("no fixtures/alpine/busybox: test skipped");
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-sigpid1-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    // The shell of a `RUN` step is pid 1 of the step.
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\n\
         RUN kill -9 1; kill -TERM $$; /bin/busybox touch /ran-on\n",
    )
    .expect("write");
    let elfo = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(args)
            .env("ELFO_HOME", &home)
            .stdin(std::process::Stdio::null())
            .output_in_time()
            .expect("run the loader")
    };
    let ok = |args: &[&str]| {
        let out = elfo(args);
        assert!(out.status.success(), "{args:?} {}", describe(&out));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let logs_have = |name: &str, text: &str| {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !ok(&["logs", name]).contains(text) {
            assert!(std::time::Instant::now() < end, "{name}: no {text}");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };
    let running = |name: &str| ok(&["inspect", "-f", "{{.State.Running}}", name]);
    let code = |name: &str| ok(&["inspect", "-f", "{{.State.ExitCode}}", name]);
    let start = |name: &str, flags: &[&str], script: &str| {
        let mut args = vec!["run", "-d", "--name", name];
        args.extend_from_slice(flags);
        args.extend_from_slice(&["pid1:1", "/bin/sh", "-c", script]);
        ok(&args);
        logs_have(name, "ready");
    };
    ok(&["build", "-t", "pid1:1", ctx.to_str().expect("utf8")]);
    // Also after a failed check, so no container of the test runs on.
    let _ended = Ended(|| {
        for name in ["idle", "stop", "trap", "init"] {
            elfo(&["rm", "-f", &format!("elfosig-{name}")]);
        }
    });
    ok(&["run", "--rm", "pid1:1", "/bin/sh", "-c", "test -f /ran-on"]);

    // No handler: neither the signals from outside nor those of `exec` end it.
    let idle = "echo ready; while :; do /bin/busybox sleep 1; done";
    start("elfosig-idle", &[], idle);
    for signal in ["TERM", "QUIT", "HUP"] {
        ok(&["kill", "-s", signal, "elfosig-idle"]);
    }
    let inside = "kill -9 1 && kill -TERM 1 && echo sent";
    assert_eq!(
        ok(&["exec", "elfosig-idle", "/bin/sh", "-c", inside]),
        "sent"
    );
    // The control thread takes the signals within its quarter of a second.
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert_eq!(running("elfosig-idle"), "true");
    let begin = std::time::Instant::now();
    ok(&["stop", "-t", "2", "elfosig-idle"]);
    assert!(begin.elapsed() >= std::time::Duration::from_secs(2));
    assert_eq!(code("elfosig-idle"), "137");

    // SIGSTOP and SIGCONT from outside do act.
    let count = "echo ready; i=0; while :; do i=$((i+1)); echo tick$i; \
                 /bin/busybox sleep 0.1; done";
    start("elfosig-stop", &[], count);
    ok(&["kill", "-s", "STOP", "elfosig-stop"]);
    std::thread::sleep(std::time::Duration::from_secs(1));
    let before = ok(&["logs", "elfosig-stop"]);
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert_eq!(ok(&["logs", "elfosig-stop"]), before, "still running");
    ok(&["kill", "-s", "CONT", "elfosig-stop"]);
    let next = format!("tick{}", before.lines().count() + 2);
    logs_have("elfosig-stop", &next);
    ok(&["kill", "elfosig-stop"]);

    // A handler gets the signal, and only pid 1 does: the child lives on until pid 1 ends.
    let handled = "trap 'echo got; /bin/busybox sleep 0.3; kill -0 $p && exit 7' TERM; \
                   /bin/busybox sleep 30 & p=$!; echo ready; wait";
    start("elfosig-trap", &[], handled);
    ok(&["stop", "elfosig-trap"]);
    assert_eq!(code("elfosig-trap"), "7");

    // Under docker-init the program is an ordinary process: SIGTERM ends it, and killing pid 1
    // from inside does nothing.
    start(
        "elfosig-init",
        &["--init"],
        "kill -9 1; kill -STOP 1; echo ready; exec /bin/busybox sleep 30",
    );
    ok(&["kill", "-s", "TERM", "elfosig-init"]);
    assert_eq!(ok(&["wait", "elfosig-init"]), "143");

    drop(_ended);
    let _ = std::fs::remove_dir_all(&root);
}

/// Signals sent one after the other, faster than the container takes them, all arrive: none
/// overwrites another. Stopped, the container takes nothing until `SIGCONT`.
#[test]
fn signals_from_outside_are_queued() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfogap-queue-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).unwrap();
    std::fs::copy(&busybox, ctx.join("busybox")).unwrap();
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/sh\nCOPY busybox /bin/sleep\n",
    )
    .unwrap();
    let elfo = |args: &[&str]| {
        let o = std::process::Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(args)
            .env("ELFO_HOME", &home)
            .stdin(std::process::Stdio::null())
            .output_in_time()
            .expect("run the loader");
        assert!(o.status.success(), "{args:?}: {}", describe(&o));
        String::from_utf8_lossy(&o.stdout).to_string()
    };
    elfo(&["build", "-t", "q:1", ctx.to_str().unwrap()]);
    let script = "trap 'echo usr1' USR1; trap 'echo hup' HUP; trap 'echo term' TERM; echo ready; \
                  while :; do sleep 0.05; done";
    elfo(&[
        "run",
        "-d",
        "--name",
        "elfogap-queue",
        "q:1",
        "sh",
        "-c",
        script,
    ]);
    let said = |word: &str| {
        for _ in 0..100 {
            if elfo(&["logs", "elfogap-queue"]).contains(word) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        false
    };
    assert!(said("ready"));
    elfo(&["kill", "-s", "STOP", "elfogap-queue"]);
    // Time to be taken: from here on nothing is until `SIGCONT`.
    std::thread::sleep(std::time::Duration::from_millis(600));
    for signal in ["USR1", "HUP", "TERM", "CONT"] {
        elfo(&["kill", "-s", signal, "elfogap-queue"]);
    }
    for word in ["usr1", "hup", "term"] {
        assert!(said(word), "{word}: {}", elfo(&["logs", "elfogap-queue"]));
    }
    // `SIGKILL` right after another signal still ends it.
    elfo(&["kill", "-s", "USR1", "elfogap-queue"]);
    elfo(&["kill", "elfogap-queue"]);
    assert_eq!(elfo(&["wait", "elfogap-queue"]).trim(), "137");
    elfo(&["rm", "-f", "elfogap-queue"]);
    let _ = std::fs::remove_dir_all(root);
}

/// A signal always ends a read of the console, also when it arrives as the read begins.
#[test]
fn a_signal_ends_a_read_of_the_console() {
    let mut command = Command::new("cmd");
    // The console of its own that it gets has no window.
    command.creation_flags(CREATE_NO_WINDOW).raw_arg(format!(
        "/c \"\"{}\" \"{}\" 2000 <CON\"",
        env!("CARGO_BIN_EXE_elfo"),
        fixture("musl/readsignal").display()
    ));
    let out = command.output_in_time().expect("cmd");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "2000 ended\n",
        "{}",
        describe(&out)
    );
}
