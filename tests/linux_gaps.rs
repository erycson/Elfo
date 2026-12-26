//! Behaviour of Linux and of a Docker container that programs count on.

mod common;

use common::{InTime, describe, fixture, run_loader};
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessAffinityMask, SetProcessAffinityMask,
};

/// The output of a fixture that ran to the end.
fn output(name: &str, args: &[&str], env: &[(&str, &str)]) -> (String, String) {
    let out = run_loader(&fixture(name), args, env);
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn sched_attr_and_calls_a_container_does_not_have() {
    let (stdout, stderr) = output("musl/sched_attr", &[], &[]);
    let expected = "\
get 0 size 56 policy 0 nice 0 prio 0
get48 0 size 48 beyond 0xaaaaaaaa
small -22 flags -22
batch 0 policy 3 nice 5 scheduler 3 getpriority 5
lower -1
fifo -1
policy4 -22
short -7 size 56
unknown -7 size 56
zeros 0
landlock -38
landlock -38
landlock -38
rseq -38
unknown-call -38
";
    assert_eq!(stdout, expected);
    assert_eq!(
        stderr, "",
        "Linux prints nothing for a call it does not have"
    );
    let (_, traced) = output("musl/sched_attr", &[], &[("LOADER_TRACE", "1")]);
    assert!(traced.contains("[loader] syscall 1000 not implemented"));
}

#[test]
fn proc_entries_of_itself_and_of_another_process() {
    let (stdout, _) = output("musl/proc_entries", &[], &[]);
    let each = |who: &str| {
        format!(
            "{who} maps 1 stack 1\n{who} smaps 1 1 1\n{who} rollup 1 1\n{who} limits 1\n\
             {who} cgroup 0::/\n{who} auxv 4096\n{who} fd 1 1\n{who} fdinfo 5 1 1 1\n\
             {who} io 1 1 1\n{who} status 1 1 1\n{who} score 1\n"
        )
    };
    let denied: String = [
        "maps",
        "smaps",
        "smaps_rollup",
        "io",
        "auxv",
        "environ",
        "ns",
    ]
    .iter()
    .map(|n| format!("{n} errno 13\n"))
    .collect();
    let kinds = |who: &str| {
        format!("{who} files 1 1 1\n{who} program 1 1\n{who} memory 1 1 1 1\n{who} shared 1 1\n")
    };
    let expected = format!(
        "{}self ns 1 user:[4026531837]\nself rchar 1\n{}other ns 1 1\n{denied}world 1 1 1\n\
         {}{}self removed 1\n",
        each("self"),
        each("other"),
        kinds("self"),
        kinds("other")
    );
    assert_eq!(stdout, expected);
}

#[test]
fn zombies_and_a_users_threads_are_tasks() {
    let (stdout, _) = output("musl/tasks", &[], &[]);
    // 11 is EAGAIN.
    let expected = "alone 1\nzombie 2\nreaped 1\nignored 1\nroot 1\nthird 1\n\
                    fork -1 11\nthread 11\nthread 0\n";
    assert_eq!(stdout, expected);
}

/// `flag_nproc_exceeded` and the check of `do_execveat_common`: 50 is the program run.
#[test]
fn a_change_of_user_past_nproc_fails_at_the_next_execve() {
    let (stdout, _) = output("musl/nprocexec", &[], &[]);
    let expected = "past 1\nat 50\nraised 50\nagain 50\nlowered 50\nanother user 50\nroot 50\n";
    assert_eq!(stdout, expected);
}

#[test]
fn a_udev_monitor_opens_and_hears_nothing() {
    let (out, _) = output("musl/uevent", &[], &[]);
    assert_eq!(
        out,
        "filter=0\nbind=0\nname=0 family=16 pid=1\npasscred=0\nrcvbuf=0\nmember=0\npoll=0\n\
         epoll=0\nrecv=-1 EAGAIN\n"
    );
}

#[test]
fn a_child_subreaper_waits_for_the_orphans_below_it() {
    let (out, _) = output("musl/subreaper", &[], &[]);
    // Without a subreaper the orphan goes to pid 1, and the wait for it fails here.
    let expected = "\
flag=0
set=0
flag=1
inherited=0
running: child 1 code 7
running: waited the orphan, code 41
zombie: child 1 code 7
zombie: waited the orphan, code 43
signals=1
daemon: reaped 2, then ECHILD
unset=0
off: child 1 code 7
off: waitpid=-1 No child process
";
    assert_eq!(out, expected);
}

#[test]
fn locked_memory_page_tables_and_thread_self() {
    let (stdout, _) = output("musl/memlock", &[], &[]);
    assert_eq!(stdout, "end 0\n");
}

#[test]
fn pending_signals_are_limited_as_on_linux() {
    let (stdout, _) = output("musl/sigpending", &[], &[]);
    assert_eq!(stdout, "end 0\n");
}

#[test]
fn scheduling_calls_reach_another_process_as_on_linux() {
    let (stdout, _) = output("musl/sched_other", &[], &[]);
    assert_eq!(stdout, "end 0\n");

    // With CAP_SYS_NICE, for the real-time policies.
    capable("sched_other");
}

/// The threads of the loader that answer for a process are not held back by its `nice`: with the
/// run on one processor, which the guest keeps busy, a niced process is still asked about itself.
#[test]
fn a_niced_process_on_a_busy_processor_still_answers() {
    let child = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .arg(fixture("musl/sched_other"))
        .arg("busy")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_in_time()
        .expect("run the loader");
    // What the loader starts from now on inherits it; the guest waits before starting anything.
    // SAFETY: the handle of a child that was not waited for, and valid outputs.
    unsafe {
        let (mut own, mut system) = (0, 0);
        assert!(GetProcessAffinityMask(GetCurrentProcess(), &mut own, &mut system) != 0);
        let last = 1 << (usize::BITS - 1 - own.leading_zeros());
        assert!(SetProcessAffinityMask(child.as_raw_handle(), last) != 0);
    }
    let out = child.wait_with_output().expect("wait for the loader");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "end 0\n",
        "{}",
        describe(&out)
    );
}

/// Runs a fixture with `--cap-add SYS_NICE` and the argument `capable`, to the same end.
fn capable(name: &str) {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-{name}-{}", std::process::id()));
    let (home, context) = (root.join("home"), root.join("context"));
    std::fs::create_dir_all(&context).expect("create the folder");
    std::fs::copy(fixture(&format!("musl/{name}")), context.join("fixture")).expect("copy");
    std::fs::write(
        context.join("Dockerfile"),
        "FROM scratch\nCOPY fixture /fixture\nENTRYPOINT [\"/fixture\"]\n",
    )
    .expect("write");
    let elfo = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(args)
            .env("ELFO_HOME", &home)
            .stdin(Stdio::null())
            .output_in_time()
            .expect("run the loader")
    };
    let built = elfo(&["build", "-t", "capable:1", context.to_str().expect("utf8")]);
    assert!(built.status.success(), "{}", describe(&built));
    let run = elfo(&[
        "run",
        "--rm",
        "--cap-add",
        "SYS_NICE",
        "capable:1",
        "capable",
    ]);
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "end 0\n",
        "{}",
        describe(&run)
    );
}

#[test]
fn sched_deadline_is_accepted_and_refused_as_on_linux() {
    let (stdout, _) = output("musl/deadline", &[], &[]);
    assert_eq!(stdout, "end 0\n");
    capable("deadline");
}
