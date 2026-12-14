//! Waits on pipes, eventfd and FIFOs, which the host has nothing to signal with.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn whoever_waits_is_woken() {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-bell-{}", std::process::id()));
    std::fs::create_dir_all(root.join("tmp")).expect("test root");
    let env = [("ELFO_ROOT", root.to_str().expect("path in UTF-8"))];
    let out = run_loader(&fixture("musl/bell"), &[], &env);
    let _ = std::fs::remove_dir_all(&root);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && !text.contains("FAILED") && text.contains("round_trips ok"),
        "{}",
        describe(&out)
    );
}
