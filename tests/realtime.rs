//! Real-time scheduling policies: with CAP_SYS_NICE or up to RLIMIT_RTPRIO, as on Linux.

mod common;

use common::{InTime, describe, fixture, run_loader};
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// Asks for the policy, reads it back in every way, and passes it on to threads, children and
/// the next program.
const CAPABLE: &str = "\
invalid -22 -22 -22 -22
start: 0 0, attr 0 0 0 0, stat 20 0 0 0, sched 0 120
fifo 0
fifo: 0x1 50, attr 1 50 0 0, stat -51 0 50 1, sched 1 49
param 0
thread: 0x1 60, attr 1 60 0 0, stat -61 0 60 1, sched 1 39
thread rr 0
thread: 0x2 10, attr 2 10 0 0, stat -11 0 10 2, sched 2 89
first: 0x1 60, attr 1 60 0 0, stat -61 0 60 1, sched 1 39
child: 0x1 60, attr 1 60 0 0, stat -61 0 60 1, sched 1 39
other: 0x1 60, attr 1 60 0 0, stat -61 0 60 1, sched 1 39
set other 0
other: 0x2 7, attr 2 7 0 0, stat -8 0 7 2, sched 2 92
back 0
renice 0 -5
changed: 0 0, attr 0 0 -5 0, stat 15 -5 0 0, sched 0 115
gone -3 -3
reset 0
reset: 0x40000002 5, attr 2 5 0 1, stat -6 0 5 2, sched 2 94
reset child: 0 0, attr 0 0 0 0, stat 20 0 0 0, sched 0 120
other 0
nice child: 0 0, attr 0 0 0 0, stat 20 0 0 0, sched 0 120
fifo 0
execve: 0x1 99, attr 1 99 0 0, stat -100 3 99 1, sched 1 0
";

#[test]
fn a_real_time_policy_needs_the_capability_or_the_limit() {
    let none = "none -1 -1 0\n";
    let out = run_loader(&fixture("musl/realtime"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        none,
        "{}",
        describe(&out)
    );

    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-realtime-{}", std::process::id()));
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(fixture("musl/realtime"), ctx.join("realtime")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY realtime /realtime\nENTRYPOINT [\"/realtime\"]\n",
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
    let built = elfo(&["build", "-t", "rt:1", ctx.to_str().expect("utf8")]);
    assert!(built.status.success(), "{}", describe(&built));
    let runs = [
        elfo(&["run", "--rm", "rt:1"]),
        elfo(&["run", "--rm", "--cap-add", "SYS_NICE", "rt:1", "capable"]),
        elfo(&["run", "--rm", "--ulimit", "rtprio=50", "rt:1", "limited"]),
    ];
    let _ = std::fs::remove_dir_all(&root);
    for (out, expected) in runs.iter().zip([none, CAPABLE, "limit -1 0 -1 -1 0 0\n"]) {
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            expected,
            "{}",
            describe(out)
        );
    }
}
