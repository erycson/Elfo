//! NFS volumes against a real server: nfs-ganesha on Linux, in a container that
//! `fixtures/nfs-server` describes. Skipped without Docker.

mod common;
use common::InTime;
#[path = "common/ganesha.rs"]
mod ganesha;

use ganesha::{Ganesha, command, image, ok};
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

/// What `root`, with the machine's keytab, does on a volume of Kerberos.
const SEALED: &str = r#"
set -e
echo from-server > hello; cat hello
mkdir d; echo inside > d/f; mv d/f d/g; cat d/g
ln -s d/g s; readlink s
dd if=/dev/urandom of=/tmp.r bs=65536 count=40 2>/dev/null; cp /tmp.r big; cmp /tmp.r big && echo same
mkdir many; i=0
while [ $i -lt 200 ]; do : > many/file-with-a-rather-long-name-$i; i=$((i+1)); done
ls many | wc -l
stat -c '%u:%g' hello
nfsmm lock hello
flock -x hello echo flocked
"#;

const SEALED_OUT: &str = "from-server\ninside\nd/g\nsame\n200\n0:0\nlocked\nflocked\n";

/// A home with the client's files for the realm of the server.
fn kerberos(server: &Ganesha, home: &std::path::Path) {
    std::fs::write(
        home.join("krb5.conf"),
        "[libdefaults]\n default_realm = ELFO.TEST\n dns_lookup_kdc = false\n\
         [realms]\n ELFO.TEST = {\n  kdc = 127.0.0.1:32088\n }\n",
    )
    .expect("write");
    server.fetch("/keys/krb5.keytab", &home.join("krb5.keytab"));
    server.fetch("/keys/krb5cc_1000", &home.join("krb5cc_1000"));
}

/// The machine proves who it is with its certificate (PKINIT): the key of its keytab is stale.
#[test]
fn kerberos_with_a_certificate() {
    for (kind, smallest) in [("rsa", "2048"), ("ec", "4096")] {
        let env = (format!("PKINIT={kind}"), format!("DH_MIN={smallest}"));
        let args = ["-e", "SEC=krb5", "-e", &env.0, "-e", &env.1];
        let Some(server) = Ganesha::start("krb5", &args) else {
            return;
        };
        let Some(home) = image("ganesha-pkinit") else {
            return;
        };
        kerberos(&server, &home);
        server.fetch("/keys/ca.pem", &home.join("ca.pem"));
        server.fetch("/keys/client.pem", &home.join("client.pem"));
        server.fetch("/keys/client.p12", &home.join("client.p12"));
        // The elliptic one is read from a PKCS#12 file, the other from PEM.
        let identity = if kind == "ec" {
            "PKCS12:client.p12"
        } else {
            "FILE:client.pem"
        };
        let plain = std::fs::read_to_string(home.join("krb5.conf")).expect("read");
        server.sh("mkdir /export/pk; chmod 777 /export/pk");
        sealed_volume(&home, "pk", "vers=4.2,sec=krb5");
        let args = [
            "run",
            "--rm",
            "-v",
            "pk:/n",
            "bb:1",
            "sh",
            "-c",
            "echo sealed > /n/pk/f && cat /n/pk/f",
        ];
        // Without the certificate the stale key is refused.
        let o = command(&home, &args)
            .output_in_time()
            .expect("run the loader");
        assert!(!o.status.success(), "{kind}: mounted with a stale key");
        std::fs::write(
            home.join("krb5.conf"),
            format!(
                "{plain}[libdefaults]\n pkinit_identities = {identity}\n \
                 pkinit_anchors = FILE:ca.pem\n"
            ),
        )
        .expect("write");
        assert_eq!(ok(&home, &args), "sealed\n", "{kind}");
    }
}

/// A volume whose server is `nfs.elfo.test`, reached on the loopback.
fn sealed_volume(home: &std::path::Path, name: &str, options: &str) {
    let o = format!("o=addr=127.0.0.1,port=32049,mountport=32048,{options}");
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
            "device=nfs.elfo.test:/export",
            name,
        ],
    );
}

/// Each flavor, with each family of enctypes, on a server that takes only that one.
#[test]
fn kerberos_volumes() {
    for (sec, enctype) in [
        ("krb5", "aes256-cts-hmac-sha1-96"),
        ("krb5i", "aes128-cts-hmac-sha256-128"),
        ("krb5p", "aes256-cts-hmac-sha384-192"),
        ("krb5p", "aes128-cts-hmac-sha1-96"),
        ("krb5p", "camellia256-cts-cmac"),
        ("krb5i", "camellia128-cts-cmac"),
    ] {
        let case = format!("{sec} {enctype}");
        let env = (format!("SEC={sec}"), format!("ENCTYPE={enctype}"));
        let Some(server) = Ganesha::start("krb5", &["-e", &env.0, "-e", &env.1]) else {
            return;
        };
        let Some(home) = image("ganesha-krb5") else {
            return;
        };
        kerberos(&server, &home);
        for (name, version) in [
            ("v3", "vers=3"),
            ("udp", "proto=udp"),
            ("v40", "vers=4.0"),
            ("v42", "vers=4.2"),
        ] {
            // ntirpc 4.3, the RPC library of this server, checks a signed or sealed datagram
            // over the whole packet (`xdrmem_fillbufs` ignores where the data is): no client
            // gets through with krb5i or krb5p over UDP, and the mount is refused.
            if name == "udp" && sec != "krb5" {
                server.sh("mkdir /export/udp");
                sealed_volume(&home, name, &format!("{version},sec={sec}"));
                let args = ["run", "--rm", "-v", "udp:/n", "bb:1", "true"];
                let o = command(&home, &args)
                    .output_in_time()
                    .expect("run the loader");
                let why = String::from_utf8_lossy(&o.stderr);
                assert!(!o.status.success(), "{case}: mounted");
                assert!(why.contains("failed to mount"), "{case}: {why}");
                continue;
            }
            server.sh(&format!("mkdir /export/{name}; chmod 777 /export/{name}"));
            sealed_volume(&home, name, &format!("{version},sec={sec}"));
            let mount = format!("{name}:/n");
            // The volume is the export: each version works in a folder of it.
            let shown = ok(
                &home,
                &[
                    "run",
                    "--rm",
                    "-v",
                    &mount,
                    "bb:1",
                    "grep",
                    " /n ",
                    "/proc/mounts",
                ],
            );
            assert!(shown.contains(&format!(",sec={sec},")), "{case}: {shown}");
            let script = format!("cd /n/{name}\n{SEALED}");
            let out = ok(
                &home,
                &["run", "--rm", "-v", &mount, "bb:1", "sh", "-c", &script],
            );
            assert_eq!(out, SEALED_OUT, "{case} {name}");
            // Another user, with the tickets of a credential cache.
            let script = format!("cd /n/{name}; cat hello 2>&1; echo mine > alice; cat alice");
            let out = ok(
                &home,
                &[
                    "run",
                    "--rm",
                    "--user",
                    "1000:1000",
                    "-v",
                    &mount,
                    "bb:1",
                    "sh",
                    "-c",
                    &script,
                ],
            );
            assert_eq!(out, "from-server\nmine\n", "{case} {name}");
            // One without any is refused.
            let script = format!("cat /n/{name}/hello 2>/dev/null || echo refused");
            let out = ok(
                &home,
                &[
                    "run",
                    "--rm",
                    "--user",
                    "1001:1001",
                    "-v",
                    &mount,
                    "bb:1",
                    "sh",
                    "-c",
                    &script,
                ],
            );
            assert_eq!(out, "refused\n", "{case} {name}");
            let there = server.sh(&format!(
                "cd /export/{name}; cat d/g; stat -c '%u:%g' hello alice; stat -c %s big"
            ));
            assert_eq!(there, "inside\n0:0\n1000:1000\n2621440\n", "{case} {name}");
        }
        // The server takes no other flavor.
        sealed_volume(&home, "plain", "vers=4.2,sec=sys");
        let script = "cat /n/v42/hello 2>/dev/null || echo refused";
        let args = ["run", "--rm", "-v", "plain:/n", "bb:1", "sh", "-c", script];
        let o = command(&home, &args)
            .output_in_time()
            .expect("run the loader");
        assert_ne!(
            String::from_utf8_lossy(&o.stdout),
            "from-server\n",
            "{case}"
        );
        // The server forgets the contexts when it restarts: they are opened again.
        let out = ok(
            &home,
            &[
                "run",
                "-d",
                "--name",
                "kept",
                "-v",
                "v42:/n",
                "bb:1",
                "sh",
                "-c",
                "sleep 8; cat /n/v42/hello > /n/v42/after; sleep 600",
            ],
        );
        assert!(!out.is_empty());
        server.restart();
        let start = Instant::now();
        while server.sh("cat /export/v42/after 2>/dev/null; true") != "from-server\n" {
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "{case}: not read again"
            );
            std::thread::sleep(Duration::from_millis(500));
        }
        ok(&home, &["rm", "-f", "kept"]);
    }
}

/// Tickets that end while the volume is mounted are asked for again.
#[test]
fn kerberos_tickets_that_end() {
    let Some(server) = Ganesha::start("ends", &["-e", "SEC=krb5i", "-e", "MAX_LIFE=90s"]) else {
        return;
    };
    let Some(home) = image("ganesha-ends") else {
        return;
    };
    kerberos(&server, &home);
    sealed_volume(&home, "ends", "vers=4.1,sec=krb5i");
    let out = ok(
        &home,
        &[
            "run",
            "--rm",
            "-v",
            "ends:/n",
            "bb:1",
            "sh",
            "-c",
            "echo > /n/a; sleep 100; echo > /n/b && echo made",
        ],
    );
    assert_eq!(out, "made\n");
}
