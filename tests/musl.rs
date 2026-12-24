//! Linux programs linked with static musl (stdio, getenv, TLS via fs:).

mod common;
use common::{describe, fixture, run_loader};

#[test]
fn hello_musl_prints_and_exits_with_zero() {
    let out = run_loader(&fixture("musl/hello"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Hello from musl static!\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn fs_0_read_returns_self_pointer() {
    let out = run_loader(&fixture("musl/fs"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "fs0 ok\nforms ok\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn args_and_environment_reach_musl() {
    let out = run_loader(
        &fixture("musl/args"),
        &["x", "y"],
        &[("LOADER_TEST_VAR", "value-42")],
    );
    let expected = "argc=3\nargv[1]=x\nargv[2]=y\nenv=value-42\n";
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(2), "{}", describe(&out));
}

#[test]
fn constants_among_the_code_are_not_patched() {
    // Also where `fs:` accesses are patched to be emulated.
    let ways: [&[(&str, &str)]; 3] = [&[], &[("ELFO_NO_FSGSBASE", "1")], &[("ELFO_NO_TRAMP", "1")]];
    for env in ways {
        let out = run_loader(&fixture("musl/constants"), &[], env);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "0 of 310 constants changed\ncalls 1, jumps 1, signals 1, generated 1\n",
            "{env:?}: {}",
            describe(&out)
        );
        assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    }
}
