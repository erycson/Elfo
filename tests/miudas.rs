//! eventfd, timerfd, memfd, pidfd, splice, statx, close_range e vizinhos.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn descritores_e_syscalls_miudas() {
    for env in [&[][..], &[("ELFO_NO_TRAMP", "1")]] {
        let out = run_loader(&fixture("musl/miudas"), &[], env);
        let texto = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && !texto.contains("FALHOU") && texto.contains("close_range ok"),
            "{}",
            describe(&out)
        );
    }
}
