//! execve of an image that is already in memory takes it over: the new program must find it as
//! the file has it.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn an_exec_of_the_same_program_starts_from_the_file_again() {
    let out = run_loader(&fixture("musl/reexec"), &[], &[]);
    let text = String::from_utf8_lossy(&out.stdout);
    // Each of the 8 generations runs a forked copy of itself, which says so, and then the last.
    assert!(
        out.status.success() && text.lines().count() == 9 && text.lines().all(|l| l == "done"),
        "{}",
        describe(&out)
    );
}
