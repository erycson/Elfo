//! Parents that wait as `make` and shells do, while thousands of other processes come and go.

mod common;

use common::{describe, fixture};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

/// Far longer than any of these takes: what goes wrong here is a wait that never ends.
const DEADLINE: Duration = Duration::from_secs(120);

fn run(name: &str, args: &[&str], more: &[(&str, &str)]) -> Output {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-jobs-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .arg(fixture("musl/jobs"))
        .args(args)
        .env("ELFO_ROOT", &root)
        .env("ELFO_TMPFS", "/tmp")
        .env("ELFO_SANDBOX", "0")
        .envs(more.iter().copied())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id().to_string();
    let (tell, ended) = std::sync::mpsc::channel::<()>();
    let watch = std::thread::spawn(move || {
        if ended.recv_timeout(DEADLINE) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            let kill = ["/F", "/T", "/PID", &pid];
            let _ = Command::new("taskkill").args(kill).output();
        }
    });
    let out = child.wait_with_output().unwrap();
    drop(tell);
    watch.join().unwrap();
    std::fs::remove_dir_all(&root).ok();
    out
}

fn passes(name: &str, args: &[&str]) {
    let out = run(name, args, &[]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(text, format!("{name} ok\n"), "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

/// A child is found by its pid, reaped and named in `siginfo` however many ids were handed out
/// after its own: alive, killed, or ended before all of the others.
#[test]
fn a_child_older_than_thousands_of_others_is_reaped() {
    passes("old", &["old"]);
}

/// The same with the wait of GNU make 4.3, which looks for children once per `SIGCHLD`: a look
/// that finds nothing leaves it asleep forever, with no error and no processor time.
#[test]
fn make_hears_of_a_job_older_than_thousands_of_others() {
    passes("job", &["job"]);
}

/// A job server for a few seconds: jobs of short processes, many of which end at the same time.
#[test]
fn a_parallel_make_reaps_every_job() {
    passes("make", &["make", "10"]);
}

/// A parent that ends as soon as it is told of its child does not stop the thread that looks after
/// that child in the middle of its work on what the processes share: the next to come would find
/// half of it done, and die of it (`Aborted`, in the output of `make`).
#[test]
fn a_parent_that_ends_with_its_child_leaves_no_lock_behind() {
    let out = run("last", &["last", "15"], &[("LOADER_TRACE", "1")]);
    let (text, trace) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    let with = |what: &str| -> Vec<String> {
        let lines = trace.lines().filter(|l| l.contains(what));
        lines.map(str::to_owned).collect()
    };
    assert_eq!(with("panicked"), Vec::<String>::new());
    // It was over one a second. A thread can still take the lock as the process ends, but gives it
    // back with nothing changed, and is stopped in between once in a long while.
    let left = with("the lock was left by");
    assert!(left.len() <= 3, "{left:?}");
    assert_eq!(text, "last ok\n");
}
