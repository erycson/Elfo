//! `ptrace`: the stops of a traced thread, what its tracer reads and changes in them, and what the
//! wait of each side says.

mod common;

use common::{describe, fixture, run_loader};

/// Runs a fixture and compares all it says.
fn says(name: &str, expected: &str) {
    let out = run_loader(&fixture(name), &[], &[]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(said, expected, "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn stops_are_told_to_the_tracer() {
    says(
        "musl/ptrace",
        "\
none -3 -3
me 0 again -1
first stop 10
info 0 signal 10 code -6 own 1
state t (tracing stop) tracer 1 again nothing
not a request -5 seize -1 bad signal -5
cont 0 stop 12
running 0
then stop 17 twice 0 -3 exit 41
exec stop 5 code 0 own 1 exit 7
attach 0 again -1 stop 19 moves 0 cont 0 moves 1
signal stop 10 as another 0 moves 1 got 1
stopping stop 19 group stop 19 info -22 moves 1
going on stop 18 stop 10 detach 0 moves 1 got 1 cont -3
attach 0 stop 19 killed 9 error 10
attach 0 again -1 stop 19 moves 0 cont 0 moves 1
signal stop 10 as another 0 moves 1 got 1
stopping stop 19 group stop 19 info -22 moves 1
going on stop 18 stop 10 detach 0 moves 1 got 1 cont -3
attach 0 stop 19 killed 9 parent exit 0 saw 209 error 10
seize 0 bad -5 moves 1 nothing stopped -3
interrupt 0 event 5 128 info 0 5 8005 cont 0 moves 1
stopping stop 20 listen -5 group event 20 128 listen 0 nothing still 1 event 5 128 stop 18 moves 1
kill event 5 128 0 killed 9
thread 0 nothing event 5 128 others move 1 second 0 stop 19 cont 0 0
ends exit 0 exit 0 exit 6
tracer killed 9 stopped 1 goes on 1 killed 15
tracer killed 9 stopped 1 killed 9
",
    );
}
