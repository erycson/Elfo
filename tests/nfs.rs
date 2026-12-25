//! NFS volumes, against a server of the test's own (`common/nfs_server.rs`).

mod common;
#[path = "common/nfs_server.rs"]
mod nfs_server;

use common::{InTime, describe, fixture};
use nfs_server::{Lock, Server};
use std::net::{Ipv4Addr, Ipv6Addr, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// A loopback address of its own, where port 111 is free for the portmapper.
const ADDRESS: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 77);

fn command(home: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_elfo"));
    c.args(args).env("ELFO_HOME", home).stdin(Stdio::null());
    c
}

fn ok(home: &Path, args: &[&str]) -> String {
    let o: Output = command(home, args)
        .output_in_time()
        .expect("run the loader");
    assert!(o.status.success(), "{args:?}: {}", describe(&o));
    String::from_utf8_lossy(&o.stdout).to_string()
}

/// A home with the image `bb:1`, which has busybox and `nfsmm`.
fn image(name: &str) -> Option<PathBuf> {
    let (busybox, nfsmm) = (fixture("alpine/busybox"), fixture("musl/nfsmm"));
    if !busybox.is_file() || !nfsmm.is_file() {
        return None;
    }
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-nfs-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    std::fs::create_dir_all(&ctx).expect("create the folder");
    std::fs::copy(busybox, ctx.join("busybox")).expect("copy");
    std::fs::copy(nfsmm, ctx.join("nfsmm")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\nCOPY nfsmm /bin/nfsmm\nRUN [\"/bin/busybox\", \"--install\", \"-s\", \"/bin\"]\n",
    )
    .expect("write");
    ok(&home, &["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);
    Some(home)
}

fn volume(home: &Path, name: &str, server: &Server, options: &str) {
    let o = format!(
        "o=addr={ADDRESS},port={port},mountport={port},{options}",
        port = server.port
    );
    ok(
        home,
        &[
            "volume",
            "create",
            "--opt",
            "type=nfs",
            "--opt",
            &o,
            "--opt",
            "device=:/export",
            name,
        ],
    );
}

const FILES: &str = r#"
set -e
cd /n
cat hello
echo written > w
cat w
mkdir d
echo inside > d/f
mv d/f d/g
ls d
ln -s d/g s
cat s
readlink s
ln d/g h
stat -c %h h
chmod 600 w
stat -c %a w
truncate -s 3 w
cat w
echo
exec 3<d/g
rm d/g
cat <&3
exec 3<&-
rm h s
rmdir d
dd if=/dev/zero of=big bs=65536 count=8 2>/dev/null
stat -c %s big
ls
"#;

/// A port that UDP cannot have, as one Windows reserved for it, is passed over.
#[test]
fn a_server_takes_a_port_free_for_tcp_and_udp() {
    let taken = UdpSocket::bind((ADDRESS, 0)).expect("a UDP port");
    let port = taken.local_addr().expect("address").port();
    let (tcp, udp) = nfs_server::bind_both(ADDRESS.into(), port).expect("another port");
    let got = tcp.local_addr().expect("address").port();
    assert_ne!(got, port);
    assert_eq!(udp.local_addr().expect("address").port(), got);
}

#[test]
fn files_of_every_version() {
    let Some(home) = image("files") else { return };
    let server = Server::start(ADDRESS, false).expect("a server");
    for (vers, shown) in [
        ("vers=3", "vers=3"),
        ("vers=4.0", "vers=4.0"),
        ("vers=4.1", "vers=4.1"),
        ("vers=4", "vers=4.2"),
    ] {
        server.state().put("hello", b"from-server\n");
        let name = format!("v{}", shown.trim_start_matches("vers=").replace('.', ""));
        volume(&home, &name, &server, vers);
        let mount = format!("{name}:/n");
        let script = format!("{FILES}rm w big\ngrep ' /n ' /proc/mounts\ndf -P /n | tail -n 1\n");
        let out = ok(
            &home,
            &["run", "--rm", "-v", &mount, "bb:1", "sh", "-c", &script],
        );
        let lines: Vec<&str> = out.lines().collect();
        let expected = [
            "from-server",
            "written",
            "g",
            "inside",
            "d/g",
            "2",
            "600",
            "wri",
            "inside",
            "524288",
            "big",
            "hello",
            "w",
        ];
        assert_eq!(&lines[..expected.len()], &expected, "{vers}: {out}");
        let table = lines[expected.len()];
        let kind = if vers == "vers=3" { " nfs " } else { " nfs4 " };
        assert!(
            table.starts_with(":/export /n") && table.contains(kind) && table.contains(shown),
            "{vers}: {table}"
        );
        assert!(lines[expected.len() + 1].ends_with("/n"), "{vers}: {out}");
        // Nothing but what the script left behind.
        assert_eq!(server.state().names(), ["hello"], "{vers}");
    }
    let state = server.state();
    assert!(state.version3);
    assert_eq!(state.minors, [0, 1, 2]);
}

#[test]
fn mappings_and_what_others_change() {
    let Some(home) = image("map") else { return };
    let server = Server::start(ADDRESS, false).expect("a server");
    volume(&home, "data", &server, "vers=4.1");
    let mut content = vec![b'.'; 3 * 4096];
    content[..6].copy_from_slice(b"server");
    content[8192] = b'a';
    server.state().put("m", &content);
    let out = ok(
        &home,
        &[
            "run", "--rm", "-v", "data:/n", "bb:1", "nfsmm", "map", "/n/m",
        ],
    );
    assert_eq!(out, "server a\nsynced MAPPED\n");
    let (_, file) = server.state().file("m").expect("the file");
    assert_eq!(&file.data[..6], b"MAPPED");
    assert_eq!(&file.data[8192..8197], b"LATER");
    assert_eq!(file.data.len(), 3 * 4096);

    // Written through a mapping and never synced: the server has it while the program runs.
    ok(
        &home,
        &[
            "run", "-d", "--name", "w", "-v", "data:/n", "bb:1", "nfsmm", "linger", "/n/m",
        ],
    );
    let start = Instant::now();
    while !server
        .state()
        .file("m")
        .is_some_and(|(_, f)| f.data.starts_with(b"UNSYNC"))
    {
        assert!(
            start.elapsed() < Duration::from_secs(25),
            "never written back"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    ok(&home, &["rm", "-f", "w"]);

    // A file that appears, and one that grows, while the container runs.
    let script = "cd /n; echo > ready; n=0; while [ ! -e later ]; do n=$((n+1)); \
                  [ $n -lt 300 ] || exit 1; sleep 0.1; done; cat later; cat m | wc -c";
    let child = command(
        &home,
        &["run", "--rm", "-v", "data:/n", "bb:1", "sh", "-c", script],
    )
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn_in_time()
    .expect("run the loader");
    let start = Instant::now();
    while server.state().file("ready").is_none() {
        assert!(start.elapsed() < Duration::from_secs(60), "no ready file");
        std::thread::sleep(Duration::from_millis(50));
    }
    server.state().put("m", &[b'x'; 20000]);
    server.state().put("later", b"from-another\n");
    let out = child.wait_with_output().expect("the container");
    assert!(out.status.success(), "{}", describe(&out));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .collect::<Vec<_>>(),
        ["from-another", "20000"]
    );

    // The volume is there for `exec` too.
    ok(
        &home,
        &[
            "run", "-d", "--name", "k", "-v", "data:/n", "bb:1", "sleep", "30",
        ],
    );
    assert_eq!(
        ok(&home, &["exec", "k", "cat", "/n/later"]),
        "from-another\n"
    );
    ok(&home, &["rm", "-f", "k"]);

    // Read only: by the volume's option and by the mount's.
    volume(&home, "fixed", &server, "ro");
    for mount in ["fixed:/n", "data:/n:ro"] {
        let out = ok(
            &home,
            &[
                "run",
                "--rm",
                "-v",
                mount,
                "bb:1",
                "sh",
                "-c",
                "touch /n/no 2>&1 || true",
            ],
        );
        assert!(out.contains("Read-only file system"), "{mount}: {out}");
    }
    assert!(server.state().file("no").is_none());
}

/// An empty volume receives what the image has where it is mounted; programs run from it.
#[test]
fn image_files_reach_an_empty_volume() {
    let Some(home) = image("copy") else { return };
    let server = Server::start(ADDRESS, false).expect("a server");
    volume(&home, "empty", &server, "vers=4.2");
    let out = ok(
        &home,
        &[
            "run",
            "--rm",
            "-v",
            "empty:/bin",
            "bb:1",
            "/bin/sh",
            "-c",
            "cp /bin/busybox /bin/echo2; /bin/nfsmm lock /bin/nfsmm; grep -c ' /bin nfs4 ' /proc/mounts",
        ],
    );
    assert_eq!(out, "locked\n1\n");
    let names = server.state().names();
    for name in ["busybox", "nfsmm", "sh", "echo2"] {
        assert!(names.iter().any(|n| n == name), "{name}: {names:?}");
    }
}

#[test]
fn locks_seen_by_the_server() {
    let Some(home) = image("locks") else { return };
    // Version 3 asks the portmapper where the lock manager is.
    let Ok(server) = Server::start(Ipv4Addr::new(127, 0, 0, 78), true) else {
        return;
    };
    for (name, vers) in [("three", "vers=3"), ("four", "vers=4.2")] {
        let o = format!(
            "o=addr=127.0.0.78,port={port},mountport={port},{vers}",
            port = server.port
        );
        ok(
            &home,
            &[
                "volume",
                "create",
                "--opt",
                "type=nfs",
                "--opt",
                &o,
                "--opt",
                "device=:/export",
                name,
            ],
        );
        server.state().put("l", b"locked\n");
        let (file, _) = server.state().file("l").expect("the file");
        server.state().locks.push(Lock {
            file,
            owner: b"another host".to_vec(),
            start: 0,
            end: u64::MAX,
            write: true,
        });
        let mount = format!("{name}:/n");
        let lock = || {
            ok(
                &home,
                &["run", "--rm", "-v", &mount, "bb:1", "nfsmm", "lock", "/n/l"],
            )
        };
        assert_eq!(lock(), "locked elsewhere 11\n", "{vers}");
        server.state().locks.clear();
        assert_eq!(lock(), "locked\n", "{vers}");
        // Given back when the process ended.
        assert!(server.state().locks.is_empty(), "{vers}");
    }
}

/// A volume on a server at `address`, its ports given.
fn volume_at(home: &Path, name: &str, address: &str, port: u16, options: &str) {
    let o = format!("o=addr={address},port={port},mountport={port},{options}");
    ok(
        home,
        &[
            "volume",
            "create",
            "--opt",
            "type=nfs",
            "--opt",
            &o,
            "--opt",
            "device=:/export",
            name,
        ],
    );
}

#[test]
fn datagrams_and_ipv6() {
    let Some(home) = image("transport") else {
        return;
    };
    let Ok(four) = Server::start(Ipv4Addr::new(127, 0, 0, 79), true) else {
        return;
    };
    let six = Server::start(Ipv6Addr::LOCALHOST, true);
    let mut cases = vec![(
        "udp",
        &four,
        "127.0.0.79",
        "proto=udp",
        "proto=udp,",
        "addr=127.0.0.79",
    )];
    // Port 111 of ::1 may belong to someone else.
    if let Ok(six) = &six {
        cases.push(("tcp6", six, "::1", "vers=4.2", "proto=tcp6,", "addr=::1"));
        cases.push(("three6", six, "::1", "vers=3", "proto=tcp6,", "addr=::1"));
        cases.push(("udp6", six, "::1", "proto=udp6", "proto=udp6,", "addr=::1"));
    }
    for (name, server, address, options, proto, addr) in cases {
        server.state().put("hello", b"over-the-wire\n");
        volume_at(&home, name, address, server.port, options);
        let mount = format!("{name}:/n");
        // More than a datagram holds, and a lock, whose port only the portmapper knows.
        let script = "cd /n; cat hello; dd if=/dev/urandom of=/tmp.bin bs=1000 count=200 \
                      2>/dev/null; cp /tmp.bin b; cmp /tmp.bin b && echo same; nfsmm lock hello; \
                      rm b; grep ' /n ' /proc/mounts";
        let out = ok(
            &home,
            &["run", "--rm", "-v", &mount, "bb:1", "sh", "-c", script],
        );
        assert!(
            out.starts_with("over-the-wire\nsame\nlocked\n"),
            "{name}: {out}"
        );
        assert!(out.contains(proto) && out.contains(addr), "{name}: {out}");
    }
    assert!(four.state().datagrams > 10);
}

#[test]
fn locks_taken_back_from_a_restarted_server() {
    let Some(home) = image("reclaim") else { return };
    let Ok(server) = Server::start(Ipv4Addr::new(127, 0, 0, 80), true) else {
        return;
    };
    for (name, vers) in [
        ("three", "vers=3"),
        ("four", "vers=4.0"),
        ("one", "vers=4.1"),
    ] {
        server.state().put("l", b"locked\n");
        volume_at(&home, name, "127.0.0.80", server.port, vers);
        let mount = format!("{name}:/n");
        ok(
            &home,
            &[
                "run",
                "-d",
                "--name",
                name,
                "-v",
                &mount,
                "bb:1",
                "sh",
                "-c",
                "exec flock -x /n/l sleep 600",
            ],
        );
        let held = |what: &str| {
            let start = Instant::now();
            while server.state().locks.is_empty() {
                assert!(start.elapsed() < Duration::from_secs(40), "{vers}: {what}");
                std::thread::sleep(Duration::from_millis(100));
            }
        };
        held("never locked");
        // The write verifier is read right after the lock is granted.
        std::thread::sleep(Duration::from_secs(1));
        let before = server.state().reclaimed;
        server.state().restart();
        held("never taken back");
        assert!(server.state().reclaimed > before, "{vers}");
        ok(&home, &["rm", "-f", name]);
        let start = Instant::now();
        while !server.state().locks.is_empty() {
            assert!(
                start.elapsed() < Duration::from_secs(40),
                "{vers}: never given back"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// A lock does not outlive the process that holds it, however the container ends: killed from
/// outside, or by the end of its first process while another one holds the lock.
#[test]
fn locks_given_back_by_a_killed_container() {
    let Some(home) = image("killed") else { return };
    let Ok(server) = Server::start(Ipv4Addr::new(127, 0, 0, 81), true) else {
        return;
    };
    server.state().put("l", b"locked\n");
    volume_at(&home, "kv", "127.0.0.81", server.port, "vers=4.1");
    let wait = |held: bool| {
        let start = Instant::now();
        while server.state().locks.is_empty() == held {
            assert!(start.elapsed() < Duration::from_secs(40), "held: {held}");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    ok(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "killed",
            "-v",
            "kv:/n",
            "bb:1",
            "sh",
            "-c",
            "exec flock -x /n/l sleep 600",
        ],
    );
    wait(true);
    ok(&home, &["kill", "killed"]);
    wait(false);
    ok(&home, &["rm", "killed"]);
    // The holder is a child that the end of the first process takes down.
    ok(
        &home,
        &[
            "run",
            "--rm",
            "-v",
            "kv:/n",
            "bb:1",
            "sh",
            "-c",
            "flock -x /n/l sleep 600 >/dev/null 2>&1 & sleep 3",
        ],
    );
    wait(false);
}

/// A file of a volume goes to a container that does not mount it (`SCM_RIGHTS`), which reads,
/// writes, locks and maps it.
#[test]
fn files_sent_to_another_container() {
    let share = fixture("musl/share");
    let Some(home) = image("send") else { return };
    if !share.is_file() {
        return;
    }
    let ctx = home.with_file_name("ctx");
    std::fs::copy(share, ctx.join("share")).expect("copy");
    std::fs::write(ctx.join("Dockerfile"), "FROM bb:1\nCOPY share /bin/share\n").expect("write");
    ok(
        &home,
        &["build", "-t", "send:1", ctx.to_str().expect("utf8")],
    );
    // Version 3 asks the portmapper where the lock manager is.
    let Ok(server) = Server::start(Ipv4Addr::new(127, 0, 0, 82), true) else {
        return;
    };
    for vers in ["vers=3", "vers=4.2"] {
        let (nfs, meet) = (format!("n{}", &vers[5..]), format!("meet{}", &vers[5..]));
        volume_at(&home, &nfs, "127.0.0.82", server.port, vers);
        ok(&home, &["volume", "create", &meet]);
        let meet = format!("{meet}:/meet");
        let taker = command(
            &home,
            &[
                "run", "--rm", "-v", &meet, "send:1", "share", "take", "/meet",
            ],
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_in_time()
        .expect("run the loader");
        let nfs = format!("{nfs}:/n");
        let file = format!("/n/sent{}", &vers[5..]);
        let gave = ok(
            &home,
            &[
                "run", "--rm", "-v", &meet, "-v", &nfs, "send:1", "share", "give", "/meet", &file,
            ],
        );
        let took = taker.wait_with_output().expect("wait");
        assert_eq!(
            String::from_utf8_lossy(&took.stdout),
            "mine, , size 6\nmapped mine, and theirs\n",
            "{vers}: {}",
            describe(&took)
        );
        assert_eq!(gave, "mine, and theirs, position 16\n", "{vers}");
    }
}
