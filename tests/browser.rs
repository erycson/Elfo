//! What Chromium asks of the kernel on its way to a page, without Chromium.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn what_a_browser_asks() {
    for extra in [&[][..], &[("ELFO_NO_TRAMP", "1")][..]] {
        let out = run_loader(&fixture("musl/browser"), &[], extra);
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && !text.contains("FAILED") && text.ends_with("end 0\n"),
            "{}",
            describe(&out)
        );
    }
}
