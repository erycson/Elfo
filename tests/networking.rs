//! Container networks: addresses from the subnets, IPv6, the embedded DNS and /proc/net.

mod common;
use common::{describe, fixture};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn folder(name: &str) -> PathBuf {
    let p = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("create the folder");
    p
}

fn elfo(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(args)
        .env("ELFO_HOME", home)
        .stdin(Stdio::null())
        .output()
        .expect("run the loader")
}

fn ok(home: &Path, args: &[&str]) -> String {
    let o = elfo(home, args);
    assert!(o.status.success(), "{args:?}: {}", describe(&o));
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn fails(home: &Path, args: &[&str]) -> String {
    let o = elfo(home, args);
    assert!(
        !o.status.success(),
        "{args:?} should fail: {}",
        describe(&o)
    );
    String::from_utf8_lossy(&o.stderr).to_string()
}

/// The image `na`: busybox and the `netaddr` fixture. False without busybox.
fn image(home: &Path, name: &str) -> bool {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return false;
    }
    let ctx = folder(&format!("ctx-{name}"));
    std::fs::copy(busybox, ctx.join("busybox")).expect("copy");
    std::fs::copy(fixture("musl/netaddr"), ctx.join("netaddr")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY netaddr /bin/netaddr\n\
         RUN [\"/bin/busybox\",\"--install\",\"-s\",\"/bin\"]\n",
    )
    .expect("write");
    ok(home, &["build", "-t", "na", ctx.to_str().expect("utf8")]);
    true
}

/// Removes the containers when the test ends, however it ends.
struct Cleanup<'a>(&'a Path, &'a [&'a str]);

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        for name in self.1 {
            elfo(self.0, &["rm", "-f", name]);
        }
    }
}

fn wait_log(home: &Path, name: &str, text: &str) {
    let start = Instant::now();
    while !ok(home, &["logs", name]).contains(text) {
        assert!(start.elapsed() < Duration::from_secs(20), "no {text:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn addresses_from_the_subnets_route_and_resolve() {
    let home = folder("home-addr");
    if !image(&home, "addr") {
        return;
    }
    ok(
        &home,
        &[
            "network",
            "create",
            "--ipv6",
            "--subnet",
            "10.9.0.0/24",
            "--subnet",
            "fd00:9::/64",
            "v6",
        ],
    );
    let _cleanup = Cleanup(&home, &["srv"]);
    ok(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "srv",
            "--network",
            "v6",
            "--ip6",
            "fd00:9::10",
            "na",
            "netaddr",
            "server",
            "7000",
            "3",
        ],
    );
    wait_log(&home, "srv", "ready");
    let client = |args: &[&str]| {
        let mut all = vec!["run", "--rm", "--network", "v6", "na"];
        all.extend_from_slice(args);
        ok(&home, &all)
    };
    let four = client(&["netaddr", "client", "srv", "7000"]);
    assert_eq!(
        four,
        "to 10.9.0.2 from 10.9.0.3 saw ::ffff:10.9.0.3 ::ffff:10.9.0.2\n\
         datagram from 10.9.0.2 saw ::ffff:10.9.0.3\n"
    );
    let six = client(&["netaddr", "client", "srv", "7000", "6"]);
    assert_eq!(
        six,
        "to fd00:9::10 from fd00:9::2 saw fd00:9::2 fd00:9::10\n\
         datagram from fd00:9::10 saw fd00:9::2\n"
    );
    let show = client(&["netaddr", "show"]);
    for line in [
        "if eth0 10.9.0.3\n",
        "if eth0 fd00:9::2\n",
        "nameserver 127.0.0.11\n",
        // The default route through 10.9.0.1 and the subnet itself.
        "eth0\t00000000\t0100090A\t0003",
        "eth0\t0000090A\t00000000\t0001",
        "fd000009000000000000000000000002 02 40 00 80     eth0",
    ] {
        assert!(show.contains(line), "{line:?} not in {show}");
    }
    let dns = client(&["nslookup", "srv"]);
    assert!(
        dns.contains("10.9.0.2") && dns.contains("fd00:9::10"),
        "{dns}"
    );
    let inspect = ok(&home, &["network", "inspect", "v6"]);
    for text in [
        "\"Subnet\": \"fd00:9::/64\"",
        "\"IPv4Address\": \"10.9.0.2/24\"",
        "\"IPv6Address\": \"fd00:9::10/64\"",
    ] {
        assert!(inspect.contains(text), "{text} not in {inspect}");
    }
}

#[test]
fn network_create_refuses_as_docker_does() {
    let home = folder("home-drivers");
    let create = |args: &[&str]| {
        let mut all = vec!["network", "create"];
        all.extend_from_slice(args);
        fails(&home, &all)
    };
    assert!(create(&["-d", "host", "x"]).contains("only one instance of \"host\" network"));
    assert!(create(&["-d", "null", "x"]).contains("only one instance of \"null\" network"));
    assert!(create(&["-d", "overlay", "x"]).contains("not a swarm manager"));
    assert!(create(&["-d", "weave", "x"]).contains("plugin \"weave\" not found"));
    assert!(create(&["host"]).contains("operation is not permitted on predefined host network"));
    assert!(create(&["-d", "macvlan", "-o", "macvlan_mode=x", "x"]).contains("is not valid"));
    ok(
        &home,
        &["network", "create", "--subnet", "10.8.0.0/16", "a"],
    );
    assert!(create(&["--subnet", "10.8.1.0/24", "b"]).contains("Pool overlaps"));
    assert!(create(&["--gateway", "10.1.0.1", "b"]).contains("no matching subnet"));
}
