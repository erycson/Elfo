//! A process stopped by a signal: none of its threads runs, and everything about it can still be
//! read and written, as on Linux.

mod common;

use common::{InTime, describe, fixture, run_loader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn a_stopped_process_can_be_looked_into() {
    let out = run_loader(&fixture("musl/stopped"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "stopped 1 19\n\
         state T T moved 0 0 read 0 left 1\n\
         read never used 4 zero 1 write 4\n\
         write code run 8 fresh 8\n\
         maps 1 at once 1\n\
         signal waits 1\n\
         continued 1 1\n\
         itself 1 19 ran 3 terms 1 got 1\n\
         moved 0\n\
         goes on 1 1\n\
         rounds 400 goes on 1 1\n\
         still there 1 ended by 1\n\
         forks 60 goes on 1\n\
         killed 9\n",
        "{}",
        describe(&out)
    );
}

#[test]
fn exec_works_while_the_first_process_is_stopped() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-stopped-{}", std::process::id()));
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(fixture("musl/pidshare"), ctx.join("pidshare")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY pidshare /pidshare\nENTRYPOINT [\"/pidshare\"]\n",
    )
    .expect("write");
    let elfo = |args: &[&str]| {
        let mut run = Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(args)
            .env("ELFO_HOME", &home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn_in_time()
            .expect("run the loader");
        let start = Instant::now();
        loop {
            if let Some(code) = run.try_wait().expect("wait") {
                return code.code();
            }
            if start.elapsed() > Duration::from_secs(20) {
                let _ = run.kill();
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let built = elfo(&["build", "-t", "p:1", ctx.to_str().expect("utf8")]);
    assert_eq!(built, Some(0));
    let started = elfo(&["run", "-d", "--name", "s", "p:1", "pause"]);
    std::thread::sleep(Duration::from_millis(300));
    let stopped = elfo(&["kill", "-s", "STOP", "s"]);
    std::thread::sleep(Duration::from_millis(300));
    let looked = elfo(&["exec", "s", "/pidshare", "look"]);
    let ended = elfo(&["rm", "-f", "s"]);
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(
        (started, stopped, looked, ended),
        (Some(0), Some(0), Some(0), Some(0))
    );
}
