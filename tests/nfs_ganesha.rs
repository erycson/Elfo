//! NFS volumes against a real server: nfs-ganesha on Linux, in a container that
//! `fixtures/nfs-server` describes. Skipped without Docker.

mod common;
#[path = "common/ganesha.rs"]
mod ganesha;

use ganesha::{Ganesha, image, ok};
use std::time::{Duration, Instant};

/// Every kind of change but removal, which the tests against the simulated server cover.
const FILES: &str = r#"
set -e
mkdir /n/$1; cd /n/$1
echo from-server > hello; cat hello
echo written > w; cat w
mkdir d; echo inside > d/f; mv d/f d/g; ls d
echo old > over; echo new > over.tmp; mv over.tmp over; cat over
ln -s d/g s; cat s; readlink s
ln d/g h; stat -c %h h
chmod 600 w; stat -c %a w
truncate -s 3 w; cat w; echo
dd if=/dev/urandom of=/tmp.r bs=65536 count=40 2>/dev/null; cp /tmp.r big; stat -c %s big
cmp /tmp.r big && echo same
mkfifo p && stat -c %F p
mkdir many; i=0
while [ $i -lt 600 ]; do : > many/file-with-a-rather-long-name-$i; i=$((i+1)); done
ls many | wc -l
stat -c '%u:%g %n' . w hello
chown 1000:1000 w; stat -c '%u:%g' w
touch -d '2001-02-03 04:05:06' w; stat -c %Y w
nfsmm lock hello
flock -x hello echo flocked
"#;

const SHOWN: [&str; 21] = [
    "from-server",
    "written",
    "g",
    "new",
    "inside",
    "d/g",
    "2",
    "600",
    "wri",
    "2621440",
    "same",
    "fifo",
    "600",
    "0:0 .",
    "0:0 w",
    "0:0 hello",
    "1000:1000",
    "981173106",
    "locked",
    "flocked",
    "",
];

#[test]
fn files_of_every_version() {
    let Some(server) = Ganesha::start("files", &[]) else {
        return;
    };
    let Some(home) = image("ganesha-files") else {
        return;
    };
    for (name, options, shown) in [
        ("v3", "vers=3", " nfs rw,relatime,vers=3,proto=tcp,sec=sys,"),
        (
            "udp",
            "proto=udp",
            " nfs rw,relatime,vers=3,proto=udp,sec=sys,",
        ),
        (
            "v40",
            "vers=4.0",
            " nfs4 rw,relatime,vers=4.0,proto=tcp,sec=sys,",
        ),
        (
            "v41",
            "vers=4.1",
            " nfs4 rw,relatime,vers=4.1,proto=tcp,sec=sys,",
        ),
        (
            "v42",
            "vers=4",
            " nfs4 rw,relatime,vers=4.2,proto=tcp,sec=sys,",
        ),
    ] {
        server.volume(&home, name, "127.0.0.1", options);
        let mount = format!("{name}:/n");
        let script = format!("{FILES}echo\ngrep ' /n ' /proc/mounts\nnfsmm map m\n");
        server.sh(&format!(
            "mkdir /export/{name}; cd /export/{name}; (printf server; head -c 8186 /dev/zero; \
             printf a; head -c 4095 /dev/zero) > m"
        ));
        // The folder of the version is there already, with the file to map.
        let script = script.replace("mkdir /n/$1; ", "");
        let out = ok(
            &home,
            &[
                "run", "--rm", "-v", &mount, "bb:1", "sh", "-c", &script, "sh", name,
            ],
        );
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(&lines[..SHOWN.len()], &SHOWN, "{name}: {out}");
        assert!(lines[SHOWN.len()].contains(shown), "{name}: {out}");
        assert_eq!(
            &lines[SHOWN.len() + 1..],
            ["server a", "synced MAPPED"],
            "{name}: {out}"
        );
        // What the server itself has.
        let there = server.sh(&format!(
            "cd /export/{name}; head -c 6 m; echo; tail -c +8193 m | head -c 5; echo; \
             stat -c '%u:%g %a %s' w; readlink s; ls many | wc -l; cat over"
        ));
        assert_eq!(
            there, "MAPPED\nLATER\n1000:1000 600 3\nd/g\n600\nnew\n",
            "{name}"
        );
    }
}

/// Locks are kept through a restart of the server, and still held after it.
#[test]
fn locks_across_a_server_restart() {
    let Some(server) = Ganesha::start("restart", &["-e", "GRACE=15"]) else {
        return;
    };
    let Some(home) = image("ganesha-restart") else {
        return;
    };
    let versions = [
        ("v3", "vers=3"),
        ("v40", "vers=4.0"),
        ("v41", "vers=4.1"),
        ("v42", "vers=4.2"),
    ];
    // Opening is refused until the grace period of the first start is over; the clients wait.
    for (name, options) in versions {
        server.volume(&home, name, "127.0.0.1", options);
        let mount = format!("{name}:/n");
        let script = format!("echo > /n/{name}; exec flock -x /n/{name} sleep 600");
        ok(
            &home,
            &[
                "run", "-d", "--name", name, "-v", &mount, "bb:1", "sh", "-c", &script,
            ],
        );
    }
    let refused = |when: &str| {
        for (name, _) in versions {
            let (mount, file) = (format!("{name}:/n"), format!("/n/{name}"));
            let out = ok(
                &home,
                &["run", "--rm", "-v", &mount, "bb:1", "nfsmm", "lock", &file],
            );
            assert_eq!(out, "locked elsewhere 11\n", "{name} {when}");
        }
    };
    // Held once the file is there and the grace period is over.
    let start = Instant::now();
    while !server.sh("ls /export").contains("v42") {
        assert!(start.elapsed() < Duration::from_secs(60), "never written");
        std::thread::sleep(Duration::from_millis(500));
    }
    std::thread::sleep(Duration::from_secs(3));
    refused("before");
    server.restart();
    // Past the grace period, in which the locks were taken back or lost.
    std::thread::sleep(Duration::from_secs(35));
    refused("after");
    for (name, _) in versions {
        ok(&home, &["rm", "-f", name]);
    }
}

/// A volume left idle for longer than the server's lease (20 seconds) still works.
#[test]
fn idle_for_longer_than_the_lease() {
    let Some(server) = Ganesha::start("idle", &[]) else {
        return;
    };
    let Some(home) = image("ganesha-idle") else {
        return;
    };
    for (name, options) in [("v40", "vers=4.0"), ("v41", "vers=4.1")] {
        server.volume(&home, name, "127.0.0.1", options);
        let mount = format!("{name}:/n");
        let script = format!(
            "cd /n; echo > a{name}; sleep 45; echo > b{name} && echo made; \
             flock -x a{name} echo flocked"
        );
        let out = ok(
            &home,
            &["run", "--rm", "-v", &mount, "bb:1", "sh", "-c", &script],
        );
        assert_eq!(out, "made\nflocked\n", "{name}");
    }
}
