//! The first two logical processors belong to Windows: the guest sees them (`nproc`, as in
//! Docker) but is never run on them.

mod common;
use common::{describe, fixture, run_loader};

#[test]
fn a_guest_is_never_run_on_the_first_two_processors() {
    let program = fixture("musl/cpus");
    if !program.is_file() {
        return;
    }
    let out = run_loader(&program, &[], &[]);
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let (count, used) = text
        .trim()
        .split_once(" used=")
        .expect("the program answers");
    let count: usize = count.trim_start_matches("nproc=").parse().expect("number");
    let used: Vec<usize> = used
        .split_whitespace()
        .map(|c| c.parse().expect("number"))
        .collect();
    assert!(!used.is_empty(), "{}", describe(&out));
    if count < 4 {
        return;
    }
    assert!(
        used.iter().all(|&c| c >= 2),
        "ran on a processor of Windows: {text}"
    );
}
