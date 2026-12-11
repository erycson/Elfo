//! /proc: DT_LNK nas entradas que são links e /proc/self/exe com caminho completo.

mod common;
use common::{describe, fixture, run_loader};

#[test]
fn links_do_proc() {
    for env in [&[][..], &[("ELFO_NO_TRAMP", "1")][..]] {
        let out = run_loader(&fixture("musl/proclinks"), &[], env);
        let texto = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && !texto.contains("FALHOU") && texto.ends_with("fim 0\n"),
            "{}",
            describe(&out)
        );
    }
}
