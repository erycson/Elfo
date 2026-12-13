//! SCM_RIGHTS: descriptors of several kinds passing over AF_UNIX sockets between processes.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn passes_descriptors_over_socket() {
    for (name, extra) in [("normal", None), ("no-tramp", Some(("ELFO_NO_TRAMP", "1")))] {
        let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("elfo-scm-{name}-{}", std::process::id()));
        std::fs::create_dir_all(root.join("tmp")).expect("test root");
        let mut env = vec![("ELFO_ROOT", root.to_str().expect("path in UTF-8"))];
        env.extend(extra);
        let out = run_loader(&fixture("musl/scm"), &[], &env);
        let _ = std::fs::remove_dir_all(&root);
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success()
                && !text.contains("FAILED")
                && text.contains("close_without_read ok"),
            "{name}: {}",
            describe(&out)
        );
    }
}
