//! What a program made of many cooperating processes asks of the kernel: files passed over sockets,
//! sender credentials, per-thread clocks and what a peer leaves behind when it ends. The fixture is
//! `fixtures/musl/multiprocess.c`.

mod common;

use common::{InTime, describe, fixture, run_loader};
use std::path::PathBuf;
use std::process::Command;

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

/// Runs the fixture `name` by itself and in a container, where it prints only `end 0`. In a
/// container too: Windows gives its processes fewer names to meet by.
fn direct_and_in_a_container(name: &str) {
    let direct = run_loader(&fixture(&format!("musl/{name}")), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&direct.stdout),
        "end 0\n",
        "{}",
        describe(&direct)
    );

    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("rootfs/bin")).unwrap();
    std::fs::copy(
        fixture(&format!("musl/{name}")),
        tmp.join("rootfs/bin").join(name),
    )
    .unwrap();
    std::fs::write(
        tmp.join("build.yml"),
        format!("services:\n  app:\n    entrypoint: /bin/{name}\n"),
    )
    .unwrap();
    std::fs::write(
        tmp.join("run.yml"),
        "services:\n  app:\n    image: app.tar\n",
    )
    .unwrap();
    let elfo = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(args)
            .current_dir(&tmp)
            .output_in_time()
            .unwrap()
    };
    let built = elfo(&["build", "rootfs", "build.yml", "-o", "app.tar"]);
    assert!(built.status.success(), "{}", describe(&built));
    let out = elfo(&["run", "-f", "run.yml"]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "end 0\n",
        "{}",
        describe(&out)
    );
    assert!(out.status.success(), "{}", describe(&out));
    let _ = std::fs::remove_dir_all(&tmp);
}

/// A helper forks the workers of a program with threads, which looks at each one in `/proc` and in
/// its memory. In a container too: Windows gives its processes fewer names to meet by.
#[test]
fn workers_of_a_helper_are_seen_at_once() {
    direct_and_in_a_container("zygote");
}

#[test]
fn processes_and_threads_have_the_names_they_take() {
    direct_and_in_a_container("procnames");
}

#[test]
fn a_task_has_its_own_ids_in_proc() {
    direct_and_in_a_container("proctask");
}

#[test]
fn status_has_the_table_of_descriptors_and_the_queue() {
    direct_and_in_a_container("proclines");
}
