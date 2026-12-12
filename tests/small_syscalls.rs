//! eventfd, timerfd, memfd, pidfd, splice, statx, close_range and neighbors.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn descriptors_and_small_syscalls() {
    for env in [&[][..], &[("ELFO_NO_TRAMP", "1")]] {
        let out = run_loader(&fixture("musl/small_syscalls"), &[], env);
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && !text.contains("FAILED") && text.contains("close_range ok"),
            "{}",
            describe(&out)
        );
    }
}
