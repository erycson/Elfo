//! Programs and containers where Windows refuses memory: under a Job that bounds what all their
//! processes commit together, as that of a service does, or a machine that has no more.

mod common;
use common::{InTime, describe, fixture};
use std::path::PathBuf;
use std::process::{Command, Output};

const MB: usize = 1 << 20;

fn sharing(args: &[&str], bytes: usize) -> Output {
    Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(args)
        .output_sharing(bytes)
        .expect("run the loader")
}

/// Runs `args` of the fixture `name` in a container, all of it within `bytes`.
fn contained(name: &str, flags: &[&str], args: &[&str], bytes: usize) -> Option<Output> {
    let program = fixture(&format!("musl/{name}"));
    if !program.is_file() {
        return None;
    }
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-commit-{name}-{bytes}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(&program, ctx.join("program")).expect("copy");
    let text = "FROM scratch\nCOPY program /program\nENTRYPOINT [\"/program\"]\n";
    std::fs::write(ctx.join("Dockerfile"), text).expect("write");
    let elfo = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_elfo"));
        c.args(args).env("ELFO_HOME", &home);
        c
    };
    let o = elfo(&["build", "-t", "p:1", ctx.to_str().expect("utf8")])
        .output_in_time()
        .expect("build");
    assert!(o.status.success(), "{}", describe(&o));
    let all = [&["run", "--rm"][..], flags, &["p:1"], args].concat();
    let o = elfo(&all).output_sharing(bytes).expect("run");
    let _ = std::fs::remove_dir_all(&root);
    Some(o)
}

/// 24 GB of stacks: they are committed as they are touched, and what the loader needs is left.
#[test]
fn many_stacks_fit_in_little() {
    let program = fixture("musl/manythreads");
    if !program.is_file() {
        return;
    }
    for mb in [2048, 6144] {
        let o = sharing(&[program.to_str().expect("utf8"), "3000", "8192"], mb * MB);
        let out = String::from_utf8_lossy(&o.stdout);
        assert!(o.status.success(), "{mb}: {}", describe(&o));
        assert!(out.starts_with("threads=3000 error=none"), "{mb}: {out}");
    }
}

/// A stack that is committed as it is touched is there to its end, whether the program goes down it
/// a little at a time or in frames of half a megabyte.
#[test]
fn a_stack_grows_when_little_is_left() {
    let program = fixture("musl/deepstack");
    if !program.is_file() {
        return;
    }
    let program = program.to_str().expect("utf8");
    for (held, step, depth) in [
        ("300", "4", "8000"),
        ("300", "64", "8000"),
        ("300", "512", "7680"),
        ("1000", "4", "8000"),
        ("1880", "16", "7680"),
    ] {
        let o = sharing(&[program, held, step, depth], 2048 * MB);
        let frames: u64 = depth.parse::<u64>().unwrap() / step.parse::<u64>().unwrap();
        let out = String::from_utf8_lossy(&o.stdout);
        let case = format!("{held} {step} {depth}: {}", describe(&o));
        assert_eq!(out.trim(), format!("frames={frames}"), "{case}");
    }
}

/// Threads there is no room for are refused as Linux refuses them, and the others go on.
#[test]
fn a_thread_there_is_no_room_for_is_an_error() {
    let args = ["6000", "8192"];
    let Some(o) = contained("manythreads", &["--pids-limit", "-1"], &args, 1200 * MB) else {
        return;
    };
    let out = String::from_utf8_lossy(&o.stdout);
    let refused = out.contains("error=Resource temporarily unavailable");
    // The OOM killer may come first: the program is the only one there is to end.
    let killed = o.status.code() == Some(137);
    assert!(refused || killed, "{}", describe(&o));
}

/// More is touched than there is: the largest are killed, as when a cgroup above that of the
/// container is full, and the first process lives to tell.
#[test]
fn the_oom_killer_makes_room() {
    let Some(o) = contained("memhog", &[], &["100", "4", "400"], 1400 * MB) else {
        return;
    };
    let out = String::from_utf8_lossy(&o.stdout);
    let killed = (out.trim().split("killed=").nth(1)).and_then(|n| n.parse().ok());
    assert!(o.status.success(), "{}", describe(&o));
    assert!(killed.is_some_and(|n: u32| (1..4).contains(&n)), "{out}");
}

#[test]
fn a_container_alone_is_killed_when_there_is_no_more() {
    let Some(o) = contained("memhog", &[], &["3000", "0", "0"], 1024 * MB) else {
        return;
    };
    assert_eq!(o.status.code(), Some(137), "{}", describe(&o));
}

/// Linux promises more than there is however little is asked for: the program is killed when it
/// touches it, and is not told that there is no memory.
#[test]
fn small_pieces_are_promised_too() {
    let Some(o) = contained("smallmaps", &[], &["256", "3000"], 1024 * MB) else {
        return;
    };
    assert_eq!(o.status.code(), Some(137), "{}", describe(&o));
}
