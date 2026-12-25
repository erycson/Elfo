//! What a program made of many cooperating processes asks of the kernel: files passed over sockets,
//! sender credentials, per-thread clocks and what a peer leaves behind when it ends. The fixture is
//! `fixtures/musl/multiprocess.c`.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn what_a_multiprocess_program_asks() {
    for extra in [&[][..], &[("ELFO_NO_TRAMP", "1")][..]] {
        let out = run_loader(&fixture("musl/multiprocess"), &[], extra);
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && !text.contains("FAILED") && text.ends_with("end 0\n"),
            "{}",
            describe(&out)
        );
    }
}
