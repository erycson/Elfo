//! /proc: DT_LNK nas entradas que são links e /proc/self/exe com caminho completo.

mod common;
use common::{describe, fixture, run_loader};

#[test]
fn proc_links() {
    for env in [&[][..], &[("ELFO_NO_TRAMP", "1")][..]] {
        let out = run_loader(&fixture("musl/proclinks"), &[], env);
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && !text.contains("FALHOU") && text.ends_with("fim 0\n"),
            "{}",
            describe(&out)
        );
    }
}
