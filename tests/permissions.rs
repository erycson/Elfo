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

/// A folder where files were made and deleted for months, as a version before the tidying left it.
#[test]
fn a_long_log_shrinks_at_the_next_start() {
    const OLD: u64 = 700_000;
    const RECORD: usize = 32;
    let root = root_new("long");
    run(&root, "create");
    let expected = run(&root, "read");
    let stream = format!("{}:elfo.perms", root.display());
    let alive = std::fs::read(&stream).expect("the log");
    let start = std::time::Instant::now();
    assert_eq!(run(&root, "read"), expected);
    let short = start.elapsed();

    // Those of the files that live, spread among those of the deleted ones: many uses of the same
    // 50,000 numbers, and some used once, which are in no other record.
    let mut log = Vec::new();
    let mut alive_ones = alive.chunks(RECORD);
    for i in 0..OLD {
        let (times, number) = if i % 70 == 0 {
            (60_000, 0x4000_0000 + i)
        } else {
            (1 + i / 50_000, 0x2000_0000 + i * 7919 % 50_000)
        };
        let mut r = [0; RECORD];
        r[..8].copy_from_slice(&(times << 48 | number).to_le_bytes());
        r[16..20].copy_from_slice(&0o100_600_u32.to_le_bytes());
        r[28..].copy_from_slice(&0xE1F0_0001_u32.to_le_bytes());
        log.extend(r);
        if i % 1000 == 0 {
            log.extend(alive_ones.next().unwrap_or_default());
        }
    }
    assert_eq!(alive_ones.next(), None);
    std::fs::write(&stream, &log).expect("the long log");

    // Each start looks for the deleted ones for a moment only.
    for _ in 0..20 {
        assert_eq!(run(&root, "read"), expected);
        if std::fs::read(&stream).expect("the log").len() <= alive.len() + RECORD {
            break;
        }
    }
    let left = std::fs::read(&stream).expect("the log").len() / RECORD;
    assert!(left <= alive.len() / RECORD + 1, "{left} records left");
    let start = std::time::Instant::now();
    assert_eq!(run(&root, "read"), expected);
    let after = start.elapsed();
    // Generous: other tests run meanwhile.
    assert!(
        after < short * 3 + std::time::Duration::from_secs(1),
        "{after:?}, {short:?} before"
    );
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

/// What a user is told of a folder closed to them, by path, from inside it and through a link.
const SEARCHED: &str = "\
closed
\x20stat: secret/file=EACCES secret/none=EACCES open/in=EACCES open/../secret/file=EACCES secret/../open/file=EACCES secret/link=EACCES secret/.=EACCES secret=ok secret/=ok open/file=ok
\x20lstat: secret/link=EACCES open/in=ok
\x20secret/file: open=EACCES path=EACCES create=EACCES access=EACCES statx=EACCES truncate=EACCES chmod=EACCES chown=EACCES utime=EACCES unlink=EACCES rename=EACCES link=EACCES symlink=EACCES mkdir=EACCES rmdir=EACCES mknod=EACCES exec=EACCES connect=EACCES readlink=EACCES
\x20from where it is: x=ok open x=ok .=ok ..=ok ../file=EACCES
\x20from a descriptor: secret,file=EACCES secret,itself=ok sub,x=ok sub,open x=ok
\x20chdir: sub=ok secret=EACCES secret/sub=EACCES secret by name=EACCES
others may
\x20stat: secret/file=ok secret/none=ENOENT open/in=ok open/../secret/file=ok secret/../open/file=ok secret/link=ok secret/.=ok secret=ok secret/=ok open/file=ok
\x20lstat: secret/link=ok open/in=ok
\x20secret/file: open=ok path=ok create=EACCES access=ok statx=ok truncate=EACCES chmod=EPERM chown=EPERM utime=EPERM unlink=EACCES rename=EACCES link=EPERM symlink=EACCES mkdir=EACCES rmdir=EACCES mknod=EACCES exec=EACCES connect=EACCES readlink=ok
\x20from where it is: x=ok open x=ok .=ok ..=ok ../file=ok
\x20from a descriptor: secret,file=ok secret,itself=ok sub,x=ok sub,open x=ok
\x20chdir: sub=ok secret=ok secret/sub=ENOENT secret by name=ok
closed again
\x20stat: secret/file=EACCES secret/none=EACCES open/in=EACCES open/../secret/file=EACCES secret/../open/file=EACCES secret/link=EACCES secret/.=EACCES secret=ok secret/=ok open/file=ok
\x20lstat: secret/link=EACCES open/in=ok
\x20secret/file: open=EACCES path=EACCES create=EACCES access=EACCES statx=EACCES truncate=EACCES chmod=EACCES chown=EACCES utime=EACCES unlink=EACCES rename=EACCES link=EACCES symlink=EACCES mkdir=EACCES rmdir=EACCES mknod=EACCES exec=EACCES connect=EACCES readlink=EACCES
\x20from where it is: x=ok open x=ok .=ok ..=ok ../file=EACCES
\x20from a descriptor: secret,file=EACCES secret,itself=ok sub,x=ok sub,open x=ok
\x20chdir: sub=ok secret=EACCES secret/sub=EACCES secret by name=EACCES
group:  stat=ok
";

#[test]
fn a_folder_that_a_user_may_not_search_hides_what_is_in_it() {
    let root = root_new("search");
    for (dir, folders) in [("/disk", ""), ("/ram", "/ram")] {
        std::fs::create_dir_all(root.join(&dir[1..])).expect("create the folder");
        let base = format!("{dir}/base");
        let env = [
            ("ELFO_ROOT", root.to_str().expect("UTF-8")),
            ("ELFO_TMPFS", folders),
        ];
        let out = run_loader(&fixture("musl/searched"), &[&base], &env);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            SEARCHED,
            "{dir}: {}",
            describe(&out)
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_container_hides_closed_folders_from_its_user() {
    let root = root_new("search-container");
    for dir in ["ctx", "bind"] {
        std::fs::create_dir_all(root.join(dir)).expect("create the folder");
    }
    let ctx = root.join("ctx");
    std::fs::copy(fixture("musl/searched"), ctx.join("searched")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY searched /\nENTRYPOINT [\"/searched\"]\n",
    )
    .expect("write");
    let elfo = |args: &[&str]| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(args)
            .env("ELFO_HOME", root.join("home"))
            .stdin(std::process::Stdio::null())
            .output_in_time()
            .expect("run the loader");
        assert!(out.status.success(), "{args:?}: {}", describe(&out));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    elfo(&["build", "-t", "searched:1", ctx.to_str().expect("UTF-8")]);
    let bind = format!("{}:/bind", root.join("bind").display());
    let run = ["run", "--rm", "-v", "searched:/data", "-v", &bind];
    for base in ["/base", "/data/base", "/bind/base"] {
        let said = elfo(&[&run[..], &["searched:1", base]].concat());
        assert_eq!(said, SEARCHED, "{base}");
    }
    a_closed_folder_put_there_by_windows_is_seen(&root);
    // Docker takes the process there before it gives it its user.
    let there = ["-w", "/data/base/secret", "-u", "2000", "searched:1"];
    let said = elfo(&[&run[..], &there].concat());
    assert_eq!(said, "/data/base/secret: sub=EACCES\n");
    let _ = std::fs::remove_dir_all(&root);
}

/// What `generic_permission`, `may_delete` and `setattr_prepare` of Linux answer to root.
fn root_bits(caps: &str, group: u32) -> String {
    let (all, reads, owns) = match caps {
        "all" => (true, true, true),
        "no DAC_OVERRIDE" => (false, false, true),
        "DAC_READ_SEARCH" => (false, true, true),
        _ => (false, false, false),
    };
    let a = |yes| if yes { "ok" } else { "EACCES" };
    let p = |yes| if yes { "ok" } else { "EPERM" };
    let (w, r, o) = (a(all), a(reads), p(owns));
    format!(
        "{caps}
 read: theirs={r} shown=ok mine=ok closed={r} shut={r} shut/in={r}
 write: theirs={w} shown={w} mine=ok closed={w} truncate shown={w}
 access: theirs={r} closed w={w} shut x={r} shut w={w}
 names: stat shut/in={r} create shut/new={w} mkdir theirs={w} mkdir mine=ok of 0 make=ok of group {group} unlink sticky={o} exec={w}
 change: mode={o} owner={o} own mode=ok
"
    )
}

/// `--cap-drop DAC_OVERRIDE`, `--cap-drop ALL` and a program that lets go of its capabilities.
#[test]
fn root_without_the_capabilities_obeys_the_permissions() {
    let root = root_new("rootbits");
    for dir in ["ctx", "bind"] {
        std::fs::create_dir_all(root.join(dir)).expect("create the folder");
    }
    let ctx = root.join("ctx");
    std::fs::copy(fixture("musl/rootbits"), ctx.join("rootbits")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY rootbits /\nENTRYPOINT [\"/rootbits\"]\n",
    )
    .expect("write");
    let elfo = |args: &[&str]| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args(args)
            .env("ELFO_HOME", root.join("home"))
            .stdin(std::process::Stdio::null())
            .output_in_time()
            .expect("run the loader");
        assert!(out.status.success(), "{args:?}: {}", describe(&out));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    elfo(&["build", "-t", "rootbits:1", ctx.to_str().expect("UTF-8")]);
    let bind = format!("{}:/bind", root.join("bind").display());
    let run = ["run", "--rm", "-v", "rootbits:/data", "-v", &bind];
    let every = ["all", "no DAC_OVERRIDE", "DAC_READ_SEARCH", "none"];
    let every: String = every.map(|caps| root_bits(caps, 0)).concat();
    let add = ["--cap-add", "DAC_READ_SEARCH", "rootbits:1"];
    for base in ["/base", "/data/base", "/bind/base"] {
        let said = elfo(&[&run[..], &add, &[base]].concat());
        assert_eq!(said, every, "{base}");
    }
    let drop = ["--cap-drop", "ALL", "-u", "0:1001", "rootbits:1"];
    for base in ["/data/base", "/bind/base"] {
        let said = elfo(&[&run[..], &drop, &[base, "there"]].concat());
        assert_eq!(
            said,
            root_bits("none", 1001).replacen("none", "there", 1),
            "{base}"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A user goes through a folder of a bind mount until a program of Windows puts a closed one in
/// its place, however often the open one let them through before.
fn a_closed_folder_put_there_by_windows_is_seen(root: &std::path::Path) {
    let bind = root.join("bind").join("replaced");
    std::fs::create_dir_all(&bind).expect("create the folder");
    let mut run = std::process::Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(["run", "--rm", "-v", &format!("{}:/bind", bind.display())])
        .args(["searched:1", "replaced", "/bind"])
        .env("ELFO_HOME", root.join("home"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn_in_time()
        .expect("run the loader");
    let mut told = String::new();
    let mut err = std::io::BufReader::new(run.stderr.take().expect("piped"));
    while !told.ends_with("open\n") {
        let n = std::io::BufRead::read_line(&mut err, &mut told).expect("read");
        assert_ne!(n, 0, "{told}");
    }
    std::fs::rename(bind.join("open"), bind.join("away")).expect("move the open one");
    std::fs::rename(bind.join("shut"), bind.join("open")).expect("move the closed one");
    let out = run.wait_with_output().expect("wait");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "open\nclosed\n");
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
