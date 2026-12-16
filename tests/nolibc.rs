//! Linux programs without libc: only inline syscalls (covers the rewriting and the VEH without musl).

mod common;
use common::{describe, fixture, run_loader};

#[test]
fn hello_without_libc_writes_and_exits_with_zero() {
    let out = run_loader(&fixture("nolibc/hello"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "hello nolibc\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn exit_group_propagates_exit_code() {
    let out = run_loader(&fixture("nolibc/exit_code"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "exit 7\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(7), "{}", describe(&out));
}

#[test]
fn argv_reaches_the_program_intact() {
    let out = run_loader(&fixture("nolibc/argv"), &["first", "second arg"], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "first\nsecond arg\n",
        "{}",
        describe(&out)
    );
    // argc = program + 2 arguments = 3
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
}

#[test]
fn ram_file_memory_vanishes_and_returns_as_on_linux() {
    // 'o' runs all the checks; t, u, w and x make an access that kills the process on Linux.
    for step in ["kb:64", "mb:2"] {
        let env = [("ELFO_TMPFS", "/ram"), ("ELFO_GROWS", step)];
        let out = run_loader(&fixture("nolibc/memory"), &["o"], &env);
        assert_eq!(out.status.code(), Some(0), "{step} {}", describe(&out));
        for mode in ["t", "u", "w", "x"] {
            let out = run_loader(&fixture("nolibc/memory"), &[mode], &env);
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(!text.contains("FAILED"), "{step} {mode} {}", describe(&out));
            // Past the end of the file is SIGBUS (7); the rest is SIGSEGV (11), as on Linux.
            assert_eq!(
                out.status.code(),
                Some(128 + if mode == "t" { 7 } else { 11 }),
                "{step} {mode} {}",
                describe(&out)
            );
        }
    }
}

#[test]
fn a_syscall_on_a_tiny_stack_leaves_the_memory_below_it() {
    let out = run_loader(&fixture("nolibc/smallstack"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("{}\nstack intact\n", ".".repeat(100)),
        "{}",
        describe(&out)
    );
}

#[test]
fn a_script_runs_through_its_shebang_interpreter() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-shebang-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("script");
    // The program's folder is the guest root, so the interpreter goes next to the script.
    std::fs::copy(fixture("nolibc/argv"), dir.join("argv")).unwrap();
    std::fs::write(&script, "#!/argv -x\n").unwrap();
    let out = run_loader(&script, &["last"], &[]);
    std::fs::remove_dir_all(&dir).unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text == "-x\n/script\nlast\n", "{}", describe(&out));
}

/// Constants in the same segment as the code stay as they are, whatever bytes they have.
#[test]
fn constants_in_the_code_segment_are_not_rewritten() {
    let out = run_loader(&fixture("nolibc/rodata"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "9090909090909090909090900f05900f05c3\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
