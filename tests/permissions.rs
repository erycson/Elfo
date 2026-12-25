//! Virtual permissions: mode, owner and group live in the loader table (no NTFS EA),
//! persist in the root's `:elfo.perms` stream and apply to the whole process tree.

mod common;
use common::{InTime, describe, fixture, run_loader};
use std::path::{Path, PathBuf};

fn root_new(name: &str) -> PathBuf {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-perm-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create the test root");
    root
}

fn run(root: &Path, mode: &str) -> String {
    let r = root.to_str().expect("UTF-8");
    let out = run_loader(&fixture("musl/perm"), &[mode], &[("ELFO_ROOT", r)]);
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn modes_persist_across_runs_without_ea() {
    let root = root_new("persists");
    run(&root, "create");
    // Another loader process: everything comes from the root log.
    let output = run(&root, "read");
    for expected in [
        "/renamed=600 0 0\n",
        "/common=444 0 0\n", // the hard link shares the identity: chmod of /hard applies to both
        "/hard=444 0 0\n",
        "/exec=4711 0 0\n",
        "/dir700=700 0 0\n",
        "/dir755=755 0 0\n",
        "/fifo=640 0 0\n",
        "/owner=644 1000 100\n",
    ] {
        assert!(output.contains(expected), "missing {expected:?}\n{output}");
    }
    // The log lives in the root stream and no file got a WSL EA.
    let mut stream = root.clone().into_os_string();
    stream.push(":elfo.perms");
    let log = std::fs::read(&stream).expect("stream :elfo.perms");
    assert!(
        !log.is_empty() && log.len().is_multiple_of(32),
        "{} bytes",
        log.len()
    );
    let eas = std::process::Command::new("fsutil")
        .args(["file", "queryEA"])
        .arg(root.join("renamed"))
        .output_in_time();
    if let Ok(o) = eas {
        let t = String::from_utf8_lossy(&o.stdout);
        assert!(!t.contains("$LXMOD"), "EA written: {t}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn child_sees_and_sets_tree_permissions() {
    let root = root_new("fork");
    assert_eq!(run(&root, "fork"), "/f=600 5 6\n");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_missing_file_is_not_a_permission_error() {
    let root = root_new("missing");
    assert_eq!(run(&root, "missing"), "read=2\ncreate=13\nmkdir=17\n");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn what_another_process_just_created_is_already_its_users() {
    let root = root_new("race");
    assert_eq!(run(&root, "race"), "refused=0\n");
    let _ = std::fs::remove_dir_all(&root);
}

/// Makes every creator wait with the name on disk and nothing recorded yet, far longer than a
/// busy machine would hold it.
const SLOW: (&str, &str) = ("ELFO_SLOW_CREATION", "200");

#[test]
fn a_slow_creation_is_waited_for() {
    let root = root_new("slow");
    let r = root.to_str().expect("UTF-8");
    let out = run_loader(
        &fixture("musl/perm"),
        &["race", "5"],
        &[("ELFO_ROOT", r), SLOW],
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "refused=0\n",
        "{}",
        describe(&out)
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_slow_creation_of_another_container_is_waited_for() {
    let root = root_new("across");
    run(&root, "prepare");
    let r = root.to_str().expect("UTF-8");
    let taker = std::process::Command::new(env!("CARGO_BIN_EXE_elfo"))
        .arg(fixture("musl/perm"))
        .arg("take")
        .env("ELFO_ROOT", r)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn_in_time()
        .expect("run the loader");
    let out = run_loader(&fixture("musl/perm"), &["make"], &[("ELFO_ROOT", r), SLOW]);
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    let out = taker.wait_with_output().expect("the taker");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "open=0\n",
        "{}",
        describe(&out)
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn every_new_name_is_its_creators() {
    let root = root_new("names");
    assert_eq!(
        run(&root, "names"),
        "/names/file=600 999 1000\n/names/pipe=600 999 1000\n\
         /names/sock=755 999 1000\n/names/link=777 999 1000\n"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn connecting_to_a_socket_takes_write_permission() {
    let root = root_new("socket");
    // EACCES, then accepted.
    assert_eq!(run(&root, "socket"), "connect=13\nconnect=0\n");
    let _ = std::fs::remove_dir_all(&root);
}
