//! Código gerado pelo programa (mprotect e RWX), com `syscall` dentro.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn generated_code() {
    for env in [&[][..], &[("ELFO_NO_TRAMP", "1")]] {
        let out = run_loader(&fixture("musl/jit"), &[], env);
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && !text.contains("FALHOU") && text.contains("threads ok"),
            "{}",
            describe(&out)
        );
    }
}
