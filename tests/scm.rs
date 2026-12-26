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

/// Several processes at each end: no read has the size of one message and the bytes of another.
#[test]
fn messages_stay_whole_with_many_readers() {
    // Readers, writers, messages and readers that are killed.
    for args in [["4", "3", "6000", "0"], ["4", "3", "20000", "40"]] {
        let out = run_loader(&fixture("musl/seqcrowd"), &args, &[("ELFO_SANDBOX", "0")]);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!("sent {} lost 0 wrong 0 failed 0\n", args[2]),
            "{}",
            describe(&out)
        );
    }
}

#[test]
fn an_end_closed_with_something_unread_resets_the_other() {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-sockreset-{}", std::process::id()));
    std::fs::create_dir_all(root.join("tmp")).expect("test root");
    let env = [("ELFO_ROOT", root.to_str().expect("path in UTF-8"))];
    let out = run_loader(&fixture("musl/sockreset"), &[], &env);
    let _ = std::fs::remove_dir_all(&root);
    // In brackets what `poll` says: in, out, Error, Hangup, Rdhup.
    let expected = "\
nothing unread: [ioHR] end end end [ioHR] send=EPIPE
all read: [ioHR] end end end [ioHR] send=EPIPE
unread: [ioEHR] ECONNRESET end end [ioHR] send=EPIPE
part read, data first: [ioEHR] data ECONNRESET end [ioHR] send=EPIPE
SO_ERROR ECONNRESET
then: [ioHR] end end end [ioHR] send=EPIPE
half: [ioR] end end closed: [ioEHR] ECONNRESET end end [ioHR] send=EPIPE
both ended: [ioHR] end end end [ioHR] send=EPIPE
seqpacket: [ioEHR] ECONNRESET end end [ioHR] send=EPIPE
fork: EAGAIN
child ended: [ioEHR] ECONNRESET end end [ioHR] send=EPIPE
child killed: [ioEHR] ECONNRESET end end [ioHR] send=EPIPE
shared: ECONNRESET end
accepted: [ioEHR] ECONNRESET end end [ioHR] send=EPIPE
never accepted: [ioEHR] ECONNRESET end end [ioHR] send=EPIPE
";
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "{}",
        describe(&out)
    );
}
