//! Who may look into another process: Linux's ptrace access check, with Yama's `ptrace_scope` 1
//! for what reaches into the memory, and the owners and modes of `/proc/<pid>`.

mod common;

use common::{InTime, describe, fixture, run_loader};
use std::path::PathBuf;
use std::process::{Command, Stdio};

const ALL: &str = "environ 1 maps 1 io 1 auxv 1 fd 1 fdinfo 1 exe 1 cwd 1 status 1 cmdline 1";
const DENIED: &str = "reach -1 environ -13 maps -13 io -13 auxv -13 fd -13 fdinfo 1 exe -13 \
                      cwd -13 status 1 cmdline 1";

#[test]
fn only_an_ancestor_or_the_named_reaches_into_a_process() {
    let out = run_loader(&fixture("musl/attach"), &[], &[]);
    let expected = format!(
        "dumpable 1
owners: . 0:0 555 environ 0:0 400 status 0:0 444 comm 0:0 644 fd 0:0 500 exe 0:0 777
parent: reach 4 {ALL}
sibling: reach -1 {ALL}
anyone 0
sibling: reach 4 {ALL}
sibling to its child: reach -1 {ALL}
nobody 0
sibling: reach -1 {ALL}
no such -22
named 0
not named: reach -1 {ALL}
named: reach 4 {ALL}
child of the named: reach 4 {ALL}
after its end: reach -1 {ALL}
dumpable off 0, 2 -22
parent: {}
owners: . 0:0 555 environ 0:0 400 status 0:0 444 comm 0:0 644 fd 0:0 500 exe 0:0 777
itself 11
dumpable on 0
parent: reach 4 {ALL}
trace: me -38 attach -1 seize -38 nobody -3 cont -3
setuid 0 dumpable 0
owners: . 1000:1000 555 environ 0:0 400 status 0:0 444 comm 0:0 644 fd 0:0 500 exe 0:0 777
same user: {DENIED}
itself -3
owners: . 1000:1000 555 environ 1000:1000 400 status 1000:1000 444 comm 1000:1000 644 \
         fd 1000:1000 500 exe 1000:1000 777
same user, dumpable: reach 4 {ALL}
other user: {DENIED}
",
        // Root opens the folder, and does not follow what is in it.
        DENIED.replace("fd -13", "fd 1"),
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "{}",
        describe(&out)
    );
}

#[test]
fn cap_sys_ptrace_reaches_into_all() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-attach-{}", std::process::id()));
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(fixture("musl/attach"), ctx.join("attach")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY attach /attach\nENTRYPOINT [\"/attach\"]\n",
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
    let built = elfo(&["build", "-t", "a:1", ctx.to_str().expect("utf8")]);
    assert!(built.status.success(), "{}", describe(&built));
    let out = elfo(&["run", "--rm", "--cap-add", "SYS_PTRACE", "a:1"]);
    let _ = std::fs::remove_dir_all(&root);
    let text = String::from_utf8_lossy(&out.stdout);
    // Those that kept the capability: they are of root.
    let looks: Vec<&str> = text
        .lines()
        .filter(|l| l.contains(": reach") && !l.contains(" user"))
        .collect();
    assert_eq!(looks.len(), 11, "{}", describe(&out));
    for l in looks {
        assert!(l.ends_with(&format!(": reach 4 {ALL}")), "{l}");
    }
    assert!(
        text.contains(&format!("same user: {DENIED}\n")),
        "{}",
        describe(&out)
    );
}
