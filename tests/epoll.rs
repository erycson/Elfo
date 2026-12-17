//! An epoll set shared by processes, after `fork` and over `SCM_RIGHTS`, and one inside another.

mod common;
use common::{describe, fixture, run_loader};

#[test]
fn epoll_shared_between_processes() {
    let out = run_loader(&fixture("musl/epoll_shared"), &[], &[]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && !text.contains("FAILED") && text.ends_with("end\n"),
        "{}",
        describe(&out)
    );
}
