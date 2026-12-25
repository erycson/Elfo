//! What `/proc` and `getrusage` say a process uses, and the children it waited for.

mod common;

use common::{InTime, describe, fixture, run_loader};
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[test]
fn memory_and_what_the_children_used() {
    let out = run_loader(&fixture("musl/procusage"), &[], &[]);
    let memory = "rollup 1 1 1\nstatus 1 1 1 1\nstatm 1 1 1\nstat 1 1\n";
    let expected = format!(
        "{memory}shmem 1\n{memory}umask 1\nnot yet 1\nio 1\ntimes 1 1 1\nmaxrss 1 1\ncutime 1\n\
         stat 1\nignored 1\nversion 1 1 1\nvdso 0 1\n"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "{}",
        describe(&out)
    );
}

#[test]
fn the_init_of_a_container_has_a_cgroup_and_limits() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-procusage-{}", std::process::id()));
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(fixture("musl/procusage"), ctx.join("procusage")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY procusage /procusage\nENTRYPOINT [\"/procusage\"]\n",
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
    let built = elfo(&["build", "-t", "p:1", ctx.to_str().expect("utf8")]);
    assert!(built.status.success(), "{}", describe(&built));
    let out = elfo(&["run", "--rm", "--init", "p:1", "init"]);
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "0::/\nlimits 1\nmounts 1\n",
        "{}",
        describe(&out)
    );
}
