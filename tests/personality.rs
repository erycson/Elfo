//! `personality(2)`.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn the_personality_is_kept_and_followed() {
    let out = run_loader(&fixture("musl/personality"), &[], &[]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && !text.contains("FAILED") && text.contains("done"),
        "{}",
        describe(&out)
    );
}

/// `ADDR_NO_RANDOMIZE`, as a debugger sets it before it starts a program.
#[test]
fn without_random_addresses_every_run_is_the_same() {
    let run = || {
        let out = run_loader(&fixture("musl/personality"), &["run"], &[]);
        assert!(out.status.success(), "{}", describe(&out));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let first = run();
    // `READ_IMPLIES_EXEC` does not survive `execve`.
    assert!(first.starts_with("where 40000 0x"), "{first}");
    for _ in 0..4 {
        assert_eq!(run(), first);
    }
}
