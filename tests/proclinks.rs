//! /proc: DT_LNK on entries that are links and /proc/self/exe with the full path.

mod common;
use common::{describe, fixture, run_loader};

/// /proc/<pid> of a process this one may not inspect answers EACCES.
#[test]
fn another_users_process_is_closed() {
    let out = run_loader(&fixture("musl/procaccess"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "procaccess ok\n",
        "{}",
        describe(&out)
    );
}

#[test]
fn proc_links() {
    let tmp = ("ELFO_TMPFS", "/tmp");
    for env in [&[tmp][..], &[tmp, ("ELFO_NO_TRAMP", "1")][..]] {
        let out = run_loader(&fixture("musl/proclinks"), &[], env);
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && !text.contains("FAILED") && text.ends_with("end 0\n"),
            "{}",
            describe(&out)
        );
    }
}
