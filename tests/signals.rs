//! Sinais: siginfo/ucontext, falhas, temporizadores, interrupção e sinais entre processos.

mod common;

use common::{describe, fixture, run_loader};

const OUTPUT: &str = "falhas ok\nsiginfo ok\nrelogios ok\navx ok\ndescritor ok\nesperas ok\nthreads ok\nprocessos ok\nsinais: tudo certo\n";

fn signals(env: &[(&str, &str)]) {
    let out = run_loader(&fixture("musl/signals"), &[], env);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        OUTPUT,
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn with_trampolines() {
    signals(&[]);
}

#[test]
fn without_trampolines() {
    signals(&[("ELFO_NO_TRAMP", "1")]);
}
