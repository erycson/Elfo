//! Sinais: siginfo/ucontext, falhas, temporizadores, interrupção e sinais entre processos.

mod common;

use common::{describe, fixture, run_loader};

const SAIDA: &str = "falhas ok\nsiginfo ok\nrelogios ok\navx ok\ndescritor ok\nesperas ok\nthreads ok\nprocessos ok\nsinais: tudo certo\n";

fn sinais(env: &[(&str, &str)]) {
    let out = run_loader(&fixture("musl/sinais"), &[], env);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        SAIDA,
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn com_trampolins() {
    sinais(&[]);
}

#[test]
fn sem_trampolins() {
    sinais(&[("ELFO_NO_TRAMP", "1")]);
}
