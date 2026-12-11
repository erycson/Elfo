//! IPC SysV: memória compartilhada, semáforos e filas de mensagens entre processos.

mod common;
use common::{describe, fixture, run_loader};

fn roda(fixt: &str, env: &[(&str, &str)]) {
    let out = run_loader(&fixture(fixt), &[], env);
    let texto = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && !texto.contains("FALHOU") && texto.ends_with("fim 0\n"),
        "{}",
        describe(&out)
    );
}

#[test]
fn sysv_entre_processos() {
    roda("musl/sysv", &[]);
    roda("musl/sysv", &[("ELFO_NO_TRAMP", "1")]);
}

#[test]
fn filas_posix() {
    roda("musl/mq", &[]);
    roda("musl/mq", &[("ELFO_NO_TRAMP", "1")]);
}

#[test]
fn unshare_separa_nomes_e_ipc() {
    roda("musl/unshare", &[]);
    roda("musl/unshare", &[("ELFO_NO_TRAMP", "1")]);
}
