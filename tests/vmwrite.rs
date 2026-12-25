//! `process_vm_readv`/`writev` honour the page protections of the target, as on Linux, and code
//! they write into writable and executable memory has its system calls translated.

mod common;

use common::{describe, fixture, run_loader};

/// The accesses to the memory of the process itself and of a child of it.
fn accesses(who: &str) -> String {
    [
        "text write -14",
        "text read 4",
        "r-x write -14",
        "r-x read 6 same 1",
        "r-- write -14",
        "r-- read 4 oooo",
        "none write -14",
        "none read -14",
        "unmapped write -14",
        "unmapped read -14",
        "rw- write 4 read 4 abcd",
        "straddle write 40 read 100 xxe",
        "straddle none read 30",
        "vectors write 10 after w",
        "local unreadable -14",
        "local unwritable -14",
        "large read 4 zero 1",
        "rwx write 8 8 8",
    ]
    .iter()
    .map(|line| format!("{who} {line}\n"))
    .collect()
}

#[test]
fn process_vm_honours_the_protections() {
    let out = run_loader(&fixture("musl/vmwrite"), &[], &[]);
    let text = String::from_utf8_lossy(&out.stdout);
    // The child runs what was written to it while the parent goes on: its line may come anywhere.
    let child_run = "child rwx run 1 1 1\n";
    assert!(text.contains(child_run), "{}", describe(&out));
    let expected = format!(
        "ran before 7\n{}{}self rwx run 1 1 1\n\
         stopped r-x write -14\nstopped rw- write 4 read 4 stop\ndead -3\n\
         no such pid -3\nnothing 0\nflags -22\n\
         other user read -1\nother user write -1\n",
        accesses("child"),
        accesses("self"),
    );
    assert_eq!(text.replace(child_run, ""), expected, "{}", describe(&out));
    assert!(out.status.success(), "{}", describe(&out));
}
