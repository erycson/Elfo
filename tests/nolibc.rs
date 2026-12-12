//! Programas Linux sem libc: só syscalls inline (cobre a reescrita e o VEH sem musl).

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
    let out = run_loader(&fixture("nolibc/argv"), &["primeiro", "segundo arg"], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "primeiro\nsegundo arg\n",
        "{}",
        describe(&out)
    );
    // argc = programa + 2 argumentos = 3
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
}

#[test]
fn ram_file_memory_vanishes_and_returns_as_on_linux() {
    // 'o' roda todas as checagens; t, u, w e x fazem um acesso que no Linux mata o processo.
    for step in ["kb:64", "mb:2"] {
        let env = [("ELFO_TMPFS", "/ram"), ("ELFO_CRESCE", step)];
        let out = run_loader(&fixture("nolibc/memory"), &["o"], &env);
        assert_eq!(out.status.code(), Some(0), "{step} {}", describe(&out));
        for mode in ["t", "u", "w", "x"] {
            let out = run_loader(&fixture("nolibc/memory"), &[mode], &env);
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(!text.contains("FALHOU"), "{step} {mode} {}", describe(&out));
            // Além do fim do arquivo é SIGBUS (7); o resto é SIGSEGV (11), como no Linux.
            assert_eq!(
                out.status.code(),
                Some(128 + if mode == "t" { 7 } else { 11 }),
                "{step} {mode} {}",
                describe(&out)
            );
        }
    }
}
