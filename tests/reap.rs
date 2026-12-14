//! A parent is told of its child's end before Windows is done with the process: nothing the child
//! held may still be there.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn wait_reports_a_child_that_holds_nothing() {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-reap-{}", std::process::id()));
    std::fs::create_dir_all(root.join("tmp")).expect("test root");
    let env = [("ELFO_ROOT", root.to_str().expect("path in UTF-8"))];
    let out = run_loader(&fixture("musl/reap"), &[], &env);
    let _ = std::fs::remove_dir_all(&root);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && text.contains("reaped ok"),
        "{}",
        describe(&out)
    );
}
