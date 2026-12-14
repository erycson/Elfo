//! The SIMD registers live through system calls and fork.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn syscalls_keep_the_simd_registers() {
    let out = run_loader(&fixture("musl/simd"), &[], &[]);
    let text = String::from_utf8_lossy(&out.stdout);
    let kept = |l: &str| l.ends_with("0 registers differ, mxcsr 7f80");
    assert!(
        out.status.success()
            && text.lines().any(|l| l == "done")
            && text.lines().filter(|l| *l != "done").all(kept),
        "{}",
        describe(&out)
    );
}
