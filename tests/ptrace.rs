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

#[test]
fn the_tracer_has_the_registers_and_the_memory() {
    says(
        "musl/ptrace_state",
        "\
first stop 10 get 0
rbx 1111 rbp 2222 r12 3333 r13 4444 r14 5555 r15 6666 r8 7777 r9 8888 r10 9999
rdx aaaa rsi a own 1 rax 0 orig 62 cs 33 ss 2b ds 0 gs 0
rip 0 rcx 1 flags 1 stack 1 fs 1
user 2222 odd -5 far -5 other 0 segment -5 0 base -5
set 0 len 216 same 1 part 0 len 16 odd -22 none -22
fp 0 xmm3 0123456789abcdef xmm15 FEDCBA9876543210 cwd 27f mxcsr 1f80 set 0 len 512 same 1
extended 0 len 1 parts 1 same 1 write 0 short -14 fp 0 bad -22
write 0 one 0
  probe 5 vectors from the tracer!by the old way.. rbx b00 r14 e00 rcx -7
second stop 10 code b83e0000000f054889c1b805000000eb05b84d0000005a0f
vm 24 b83e0000000f054889c1b805000000eb05b84d0000005a0f
file 24 b83e0000000f054889c1b805000000eb05b84d0000005a0f
at 1 write 1 read 4 now 1 end -22 nothing -1 5 shows 2ab8
  probe 42 vectors 0123456789abcdefFEDCBA9876543210 rbx 1111 r14 5555 rcx 0
third stop 10 over 9090909090909090 back 0 1
  probe 77 vectors 0123456789abcdefFEDCBA9876543210 rbx 1111 r14 5555 rcx 1000
fourth stop 10
  probe 42 vectors 0123456789abcdefFEDCBA9876543210 rbx 1111 r14 5555 rcx 1000
fifth stop 10 constant a consta poke 0 hidden 1234 poke 0 now 77 nothing -5 -5 own a constant 1
  probe 42 vectors 0123456789abcdefFEDCBA9876543210 rbx 1111 r14 5555 rcx 0
blocked stop 12 stop 10 rax -512 orig 0 two 1
  read 1 0
again stop 12 stop 10 rax -512 orig 0 two 1
  read -1 4
last stop 12
  constant changed!nt
end exit 3
",
    );
}

#[test]
fn system_calls_stop_at_both_ends() {
    says(
        "musl/ptrace_calls",
        "\
options 0
1000(1, 2, 3, 4, 5, 6) = -38 orig 1000
1 = 2 orig 1
3 = -9 orig 3
14 = 0 orig 14
13 = 0 orig 13
14 = 0 orig 14
200 = 0 orig 200
14 = 0 orig 14
signal 10 message 0 info 24 0
15 = 0 orig -1
14 = 0 orig 14
14 = 0 orig 14
57 = child orig 57
14 = 0 orig 14
14 = 0 orig 14
61 = child orig 61
231exit 9
options 0
1000(1, 2, 3, 4, 5, 6) = -38 orig 1000
1 = 2 orig 1
3 = -9 orig 3
14 = 0 orig 14
13 = 0 orig 13
14 = 0 orig 14
200 = 0 orig 200
14 = 0 orig 14
signal 10 message 0 info 24 0
15 = 0 orig -1
14 = 0 orig 14
14 = 0 orig 14
57 = child orig 57
14 = 0 orig 14
14 = 0 orig 14
61 = child orig 61
231exit 9
exit 0
stops 10001
emulated 5 1234(5, 0) rax -38
emulated 5 231(7, 0) rax -38
emulated 5 4321(10, 14) rax -38
exit 0
133: 59 -38
133: 59 0
5: 59 0 same place
133: 158 -38
133: 0 0 same place
exit 21
  number own 1
  wrote 1 read 1
  skipped 55 open 1
  result 4242
signal 12
  after the signal
exit 0
",
    );
}

#[test]
fn steps_and_breakpoints_stop_the_thread() {
    says(
        "musl/ptrace_steps",
        "\
there 1 1 6 8:5/1 11 12 17 19:5/1 21 25 26 27 flag 28 flag 29 flag out status ffff4ff0
then 5
killed 9
turns 1990
handler 5 code 5 at 1 steps 5
exit 0
start 50 times exit 4
call 50 times exit 4
after 50 times exit 4
bad -22 -5 0 -22 control 0 status ffff0ff0
set 0
signal 5 code 4 status 1 at the write
signal 5 code 4 status 2 at the call
signal 5 code 4 status 1 at the write
signal 5 code 4 status 2 at the call
signal 5 code 4 status 1 at the write
signal 5 code 4 status 2 at the call
exit 0
exit 5
own 5
",
    );
}

#[test]
fn children_and_events_are_told_to_the_tracer() {
    says(
        "musl/ptrace_events",
        "\
bad -22 options 0
continued
 0: fork #1 of 57 signal 17 vfork #2 of 58 vfork done #2 of 58 signal 17 clone #3 of 56 fork #4 of 57 signal 17 exec itself exit 700 ended 7
 1: signal 19 exit 300 ended 3
 2: signal 19 exit 400 ended 4
 3: signal 19 exit 0 ended 0
 4: signal 19 signal 15 exit f killed 15
by calls
 0: fork #1 of 57 signal 17 vfork #2 of 58 vfork done #2 of 58 signal 17 clone #3 of 56 fork #4 of 57 signal 17 exec itself ended 7
 1: signal 19 ended 3 calls 2
 2: signal 19 ended 4
 3: signal 19 ended 0 calls 6
 4: signal 19 signal 15 killed 15
alone
 0: signal 17 signal 17 signal 17 signal 5 ended 7
seize 0
seized
 0: fork #1 of 57 signal 17 vfork #2 of 58 vfork done #2 of 58 signal 17 clone #3 of 56 fork #4 of 57 signal 17 exec itself exit 700 ended 7
 1: stop 5 exit 300 ended 3
 2: stop 5 exit 400 ended 4
 3: stop 5 exit 0 ended 0
 4: stop 5 signal 15 exit f killed 15
program
 0: exec itself ended 7
program of a thread
 0: clone #1 of 56 exec another ended 7
 1: signal 19
asked for
 0: fork #1 of 56 signal 17 signal 17 ended 6
 1: signal 19 ended 5
",
    );
}

#[test]
fn a_cut_wait_goes_on_until_its_end() {
    says(
        "musl/ptrace_waits",
        "\
nanosleep stop 5 of 35 with -516 stop 10 of 219 with -516 end 0 errno 0 time 0
nanosleep stop 5 of 35 with -516 stop 10 of 219 with -516 end 0 errno 4 time -1
poll stop 5 of 7 with -516 stop 10 of 219 with -516 end 0 errno 0 time 0
poll stop 5 of 7 with -516 stop 10 of 219 with -516 end 0 errno 4 time -1
futex stop 5 of 202 with -516 stop 10 of 219 with -516 end 0 errno 110 time 0
futex stop 5 of 202 with -516 stop 10 of 219 with -516 end 0 errno 4 time -1
select stop 5 of 23 with -514 stop 10 of 23 with -514 end 0 errno 0 time 0
select stop 5 of 23 with -514 stop 10 of 23 with -514 end 0 errno 4 time -1
ppoll stop 5 of 271 with -514 stop 10 of 271 with -514 end 0 errno 0 time 0
ppoll stop 5 of 271 with -514 stop 10 of 271 with -514 end 0 errno 4 time -1
pselect stop 5 of 270 with -514 stop 10 of 270 with -514 end 0 errno 0 time 0
pselect stop 5 of 270 with -514 stop 10 of 270 with -514 end 0 errno 4 time -1
epoll stop 5 of 232 with -4 end 0 end 0 errno 4 time -1
epoll stop 5 of 232 with -4 end 0 end 0 errno 4 time -1
pause stop 19 stop 10 ends 4
",
    );
}
