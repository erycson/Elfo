//! /dev/ptmx: master and slave across fork, line editing, echo, signals and end of file.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn pseudo_terminal() {
    for (name, extra) in [("normal", None), ("no-tramp", Some(("ELFO_NO_TRAMP", "1")))] {
        let env: Vec<_> = extra.into_iter().collect();
        let out = run_loader(&fixture("musl/pty"), &[], &env);
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success()
                && text.contains("isatty=1 name=/dev/pts/0 size=33x101 fg=1 tty=1")
                && text.contains("number=0/0")
                && text.contains("ok=1 exit=0 eio=1")
                && text.contains("packet=0/1 read=3 0hi slave=1"),
            "{name}: {}",
            describe(&out)
        );
    }
}
