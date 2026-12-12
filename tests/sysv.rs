//! IPC SysV: memória compartilhada, semáforos e filas de mensagens entre processos.

mod common;
use common::{describe, fixture, run_loader};

fn run(fixt: &str, env: &[(&str, &str)]) {
    let out = run_loader(&fixture(fixt), &[], env);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && !text.contains("FALHOU") && text.ends_with("fim 0\n"),
        "{}",
        describe(&out)
    );
}

#[test]
fn sysv_between_processes() {
    run("musl/sysv", &[]);
    run("musl/sysv", &[("ELFO_NO_TRAMP", "1")]);
}

#[test]
fn posix_queues() {
    run("musl/mq", &[]);
    run("musl/mq", &[("ELFO_NO_TRAMP", "1")]);
}

#[test]
fn unshare_separates_names_and_ipc() {
    run("musl/unshare", &[]);
    run("musl/unshare", &[("ELFO_NO_TRAMP", "1")]);
}
