//! Código gerado pelo programa (mprotect e RWX), com `syscall` dentro.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn codigo_gerado() {
    for env in [&[][..], &[("ELFO_NO_TRAMP", "1")]] {
        let out = run_loader(&fixture("musl/jit"), &[], env);
        let texto = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && !texto.contains("FALHOU") && texto.contains("threads ok"),
            "{}",
            describe(&out)
        );
    }
}
