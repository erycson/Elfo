//! Container networks: addresses from the subnets, IPv6, the embedded DNS and /proc/net.

mod common;
use common::{InTime, describe, fixture};
use std::io::Write;
use std::net::{TcpListener, UdpSocket};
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
        .output_in_time()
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

/// The image `na`: busybox and the `netaddr` and `sctp` fixtures. False without busybox.
fn image(home: &Path, name: &str) -> bool {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return false;
    }
    let ctx = folder(&format!("ctx-{name}"));
    std::fs::copy(busybox, ctx.join("busybox")).expect("copy");
    std::fs::copy(fixture("musl/netaddr"), ctx.join("netaddr")).expect("copy");
    std::fs::copy(fixture("musl/sctp"), ctx.join("sctp")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY netaddr /bin/netaddr\nCOPY sctp /bin/sctp\n\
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
    assert_eq!(client(&["netaddr", "dnstcp", "srv"]), "tcp dns 10.9.0.2\n");
    // As Docker writes it: the container's own addresses, and no other container.
    let hosts = client(&["cat", "/etc/hosts"]);
    assert!(
        hosts.contains("ff02::2\tip6-allrouters\n") && hosts.contains("10.9.0.3\t"),
        "{hosts}"
    );
    assert!(!hosts.contains("srv"), "{hosts}");
    // A link is another name for the peer, in the DNS.
    let linked = ok(
        &home,
        &[
            "run",
            "--rm",
            "--network",
            "v6",
            "--link",
            "srv:other",
            "na",
            "nslookup",
            "other",
        ],
    );
    assert!(linked.contains("10.9.0.2"), "{linked}");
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

/// SCTP keeps message boundaries, streams and payload protocols, on one-to-one and one-to-many
/// sockets, and has ports of its own.
/// What `sctp forked` says: a one-to-many socket shared with forked processes.
const FORKED: &str = "worker got 'first' stream=0 ppid=0 eor=1\n\
     first got 'from the worker' stream=0 ppid=0 eor=1\n\
     first got 'from the parent' stream=0 ppid=0 eor=1\n\
     server got 'second' stream=0 ppid=0 eor=1\n\
     second got 'from the child' stream=0 ppid=0 eor=1\n\
     done\n";

#[test]
fn sctp_sockets() {
    let run = |mode: &[&str]| {
        let o = Command::new(env!("CARGO_BIN_EXE_elfo"))
            .arg(fixture("musl/sctp"))
            .args(mode)
            .stdin(Stdio::null())
            .output_in_time()
            .expect("run the loader");
        assert!(o.status.success(), "{}", describe(&o));
        String::from_utf8_lossy(&o.stdout).to_string()
    };
    assert_eq!(
        run(&[]),
        "server got 'first' stream=0 ppid=0 eor=1\n\
         server got 'second' stream=3 ppid=46 eor=0\n\
         server got ' messa' stream=3 ppid=46 eor=0\n\
         server got 'ge' stream=3 ppid=46 eor=1\n\
         client got 'reply' stream=1 ppid=7 eor=1\n\
         done\n"
    );
    let one = |name: &str| {
        format!(
            "server notification type=0x8001 state=0\n\
             server got '{name}' stream=2 ppid=9 eor=1\n\
             client got 'welcome' stream=0 ppid=0 eor=1\n\
             server notification type=0x8001 state=3\n"
        )
    };
    assert_eq!(run(&["many"]), one("alpha") + &one("beta") + "done\n");
    assert_eq!(run(&["forked"]), FORKED);
    // `sctp_getpaddrs`, `sctp_getladdrs`, SCTP_STATUS and the peer address information, on a
    // one-to-one socket (both ends) and on a one-to-many one.
    let described = |peer: &str, local: &str| {
        format!(
            "peer 1: 127.0.0.1:{peer} length=24\n\
             local 1: 127.0.0.1:{local} length=24\n\
             status 176 state=4 streams=10 primary=127.0.0.1 mtu=set\n\
             peer information 152 state=2 rto=3000\n"
        )
    };
    assert_eq!(
        run(&["addresses"]),
        "endpoint 1: 127.0.0.1:server length=24\n".to_string()
            + &described("server", "client")
            + &described("client", "server")
            + "server got 'hello' stream=0 ppid=0 eor=1\n"
            + &described("server", "client")
            + "done\n"
    );
    // `sctp_bindx` and `sctp_connectx` with several addresses; the last cannot be removed.
    assert_eq!(
        run(&["bindx"]),
        "add two: done\n\
         bound 2: 127.0.0.1:server 127.0.0.2:server length=40\n\
         peer 2: 127.0.0.1:server 127.0.0.2:server length=40\n\
         primary: done\n\
         primary is 127.0.0.2\n\
         over two\n\
         remove one: done\n\
         bound 1: 127.0.0.1:server length=24\n\
         remove the last: Resource busy\n\
         remove it again: Resource busy\n\
         done\n"
    );
}

/// An association between endpoints with two addresses each moves to the other network when one
/// is disconnected, and takes the first back when it returns.
#[test]
fn sctp_multihoming() {
    let home = folder("home-paths");
    if !image(&home, "paths") {
        return;
    }
    for (name, subnet) in [("one", "10.41.0.0/24"), ("two", "10.42.0.0/24")] {
        ok(&home, &["network", "create", "--subnet", subnet, name]);
    }
    let _cleanup = Cleanup(&home, &["cli", "srv"]);
    let both = |name: &str, last: &str, command: &[&str]| {
        let ip = format!("10.41.0.{last}");
        let mut create = vec![
            "create",
            "--name",
            name,
            "--network",
            "one",
            "--ip",
            &ip,
            "na",
        ];
        create.extend_from_slice(command);
        ok(&home, &create);
        let ip = format!("10.42.0.{last}");
        ok(&home, &["network", "connect", "--ip", &ip, "two", name]);
        ok(&home, &["start", name]);
    };
    both("srv", "10", &["sctp", "serve-both"]);
    wait_log(&home, "srv", "listening");
    both(
        "cli",
        "20",
        &[
            "sctp",
            "call-both",
            "10.41.0.10",
            "10.41.0.10",
            "10.42.0.10",
        ],
    );
    wait_log(&home, "cli", "ready");
    ok(&home, &["network", "disconnect", "one", "cli"]);
    wait_log(&home, "cli", "lost\n");
    ok(
        &home,
        &["network", "connect", "--ip", "10.41.0.20", "one", "cli"],
    );
    assert_eq!(
        ok(&home, &["wait", "cli"]).trim(),
        "0",
        "{}",
        ok(&home, &["logs", "cli"])
    );
    let log = ok(&home, &["logs", "cli"]);
    let said: Vec<&str> = log.lines().collect();
    // Both addresses of the server, and both of its own.
    for line in &said[..2] {
        assert!(
            line.contains("10.41.0.") && line.contains("10.42.0."),
            "{log}"
        );
    }
    for expected in [
        "client: 10.41.0.10 is unreachable",
        "client got 'two too'",
        "client got 'three too'",
        "paths 2 2",
    ] {
        assert!(log.contains(expected), "no {expected:?} in {log}");
    }
}

#[test]
fn sctp_between_containers() {
    let home = folder("home-sctp");
    if !image(&home, "sctp") {
        return;
    }
    ok(&home, &["network", "create", "n"]);
    let _cleanup = Cleanup(&home, &["srv"]);
    ok(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "srv",
            "--network",
            "n",
            "na",
            "sctp",
            "serve",
        ],
    );
    wait_log(&home, "srv", "listening");
    let client = ok(
        &home,
        &["run", "--rm", "--network", "n", "na", "sctp", "call", "srv"],
    );
    assert_eq!(client, "client got 'reply' stream=1 ppid=7 eor=1\ndone\n");
    wait_log(&home, "srv", "server got 'second message' stream=3 ppid=46");
    // A published port reaches containers of other networks, through the machine.
    let _published = Cleanup(&home, &["public"]);
    ok(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "public",
            "-p",
            "5000:5000/sctp",
            "na",
            "sctp",
            "serve",
        ],
    );
    wait_log(&home, "public", "listening");
    let client = ok(&home, &["run", "--rm", "na", "sctp", "call", "172.17.0.1"]);
    assert_eq!(client, "client got 'reply' stream=1 ppid=7 eor=1\ndone\n");
    // Forked processes of a sandboxed container share their sockets too.
    assert_eq!(ok(&home, &["run", "--rm", "na", "sctp", "forked"]), FORKED);
}

/// A program of the machine, outside the containers, is reached through the gateway, through
/// `host-gateway` and, with the host's network, on the loopback; as on Linux, what listens only
/// on the loopback is not reached from a bridge.
#[test]
fn containers_reach_the_machine() {
    let home = folder("home-host");
    if !image(&home, "host") {
        return;
    }
    let serve = |ip: &str, port: u16| {
        let tcp = TcpListener::bind((ip, port)).expect("listen");
        let port = tcp.local_addr().expect("address").port();
        std::thread::spawn(move || {
            for mut c in tcp.incoming().flatten() {
                let _ = c.write_all(b"hello\n");
            }
        });
        port
    };
    // Windows keeps ranges of ports from one protocol only: take a port that UDP has as well.
    let (every, udps) = (0..50)
        .find_map(|_| {
            let port = serve("0.0.0.0", 0);
            let bound = ["0.0.0.0", "::"].map(|ip| UdpSocket::bind((ip, port)).ok());
            Some((port, bound.into_iter().collect::<Option<Vec<_>>>()?))
        })
        .expect("a port free for TCP and UDP");
    for udp in udps {
        std::thread::spawn(move || {
            let mut buf = [0; 100];
            while let Ok((n, from)) = udp.recv_from(&mut buf) {
                let _ = udp.send_to(&buf[..n], from);
            }
        });
    }
    let local = serve("127.0.0.1", 0);
    serve("::", every);
    let second = UdpSocket::bind("0.0.0.0:0").expect("bind");
    let other = second.local_addr().expect("address").port().to_string();
    std::thread::spawn(move || {
        let mut buf = [0; 100];
        while let Ok((n, from)) = second.recv_from(&mut buf) {
            let _ = second.send_to(&buf[..n], from);
        }
    });
    let run = |options: &[&str], name: &str, port: u16| {
        let port = port.to_string();
        let mut all = vec!["run", "--rm"];
        all.extend_from_slice(options);
        all.extend_from_slice(&["na", "netaddr", "host", name, &port]);
        ok(&home, &all)
    };
    let answered = |ip: &str| format!("tcp {ip}: hello\nudp {ip}: ping\nudp again: again\n");
    assert_eq!(run(&[], "172.17.0.1", every), answered("172.17.0.1"));
    let add = ["--add-host", "host.docker.internal:host-gateway"];
    assert_eq!(
        run(&add, "host.docker.internal", every),
        answered("172.17.0.1")
    );
    assert_eq!(run(&[], "172.17.0.1", local), "tcp: Connection refused\n");
    let host = run(&["--network", "host"], "127.0.0.1", every);
    assert_eq!(host, answered("127.0.0.1"));
    // One datagram socket talks to two programs of the machine.
    let port = every.to_string();
    let two = ok(
        &home,
        &[
            "run",
            "--rm",
            "na",
            "netaddr",
            "host",
            "172.17.0.1",
            &port,
            &other,
        ],
    );
    assert_eq!(
        two,
        answered("172.17.0.1")
            + "udp 0 from there: next\nudp 1 from there: next\nudp 2 from there: next\n"
    );
    // `docker build` and Compose take `host-gateway` too.
    let ctx = folder("ctx-host-build");
    std::fs::write(
        ctx.join("Dockerfile"),
        format!("FROM na\nRUN netaddr host host.docker.internal {every} > /result\n"),
    )
    .expect("write");
    let context = ctx.to_str().expect("utf8");
    ok(
        &home,
        &[
            "build",
            "--add-host",
            "host.docker.internal:host-gateway",
            "-t",
            "built",
            context,
        ],
    );
    assert_eq!(
        ok(&home, &["run", "--rm", "built", "cat", "/result"]),
        answered("172.17.0.1")
    );
    let file = ctx.join("compose.yml");
    std::fs::write(
        &file,
        format!(
            "services:\n  app:\n    image: na\n    extra_hosts:\n      - \
             host.docker.internal:host-gateway\n    command: netaddr host \
             host.docker.internal {every}\n"
        ),
    )
    .expect("write");
    let file = file.to_str().expect("utf8");
    let project = ["compose", "-p", "hostgw", "-f", file];
    let run = |args: &[&str]| ok(&home, &[&project[..], args].concat());
    let out = run(&["run", "--rm", "-T", "app"]);
    run(&["down"]);
    assert!(out.ends_with(&answered("172.17.0.1")), "{out}");
    // The IPv6 gateway of a network leads to the machine as well.
    ok(
        &home,
        &[
            "network",
            "create",
            "--ipv6",
            "--subnet",
            "fd00:77::/64",
            "six",
        ],
    );
    assert_eq!(
        ok(
            &home,
            &[
                "run",
                "--rm",
                "--network",
                "six",
                "na",
                "netaddr",
                "host",
                "fd00:77::1",
                &every.to_string(),
            ],
        ),
        answered("fd00:77::1")
    );
}

#[test]
fn proc_net_and_sock_diag_list_the_sockets() {
    let home = folder("home-tables");
    if !image(&home, "tables") {
        return;
    }
    let text = ok(&home, &["run", "--rm", "na", "netaddr", "tables"]);
    for line in [
        // 0.0.0.0:7100 listening, and the two ends of the connection to it.
        "00000000:1BBC 00000000:0000 0A",
        "0100007F:1BBC 01",
        "00000000:1BBD 00000000:0000 07",
        "00010000 0001 01",
        "diag state 10 sport 7100 dport 0\n",
    ] {
        assert!(text.contains(line), "{line:?} not in {text}");
    }
    assert!(text.contains("/tables.sock"), "{text}");
    let after = text.split("closed\n").nth(1).expect("closed");
    assert!(!after.contains("/tables.sock"), "{text}");
    // The loopback counted the 1000 bytes and their headers, both ways.
    let lo = text
        .lines()
        .find(|l| l.trim().starts_with("lo:"))
        .expect("lo");
    let fields: Vec<u64> = lo
        .split_once(':')
        .expect("colon")
        .1
        .split_whitespace()
        .map(|x| x.parse().expect("number"))
        .collect();
    assert!(fields[0] >= 1000 && fields[8] >= 1000, "{lo}");
    let netstat = ok(
        &home,
        &[
            "run",
            "--rm",
            "na",
            "sh",
            "-c",
            "nc -l -p 7200 & sleep 1; netstat -tln; kill $!",
        ],
    );
    assert!(
        netstat.contains(":7200") && netstat.contains("LISTEN"),
        "{netstat}"
    );
    // Another process's socket is named, and the connection closed first stays in TIME_WAIT
    // after both processes are gone.
    let netstat = ok(
        &home,
        &[
            "run",
            "--rm",
            "na",
            "sh",
            "-c",
            "nc -lk -p 7300 -e true & sleep 1; echo x | nc 127.0.0.1 7300; sleep 1; \
             netstat -tanp; kill $!",
        ],
    );
    assert!(
        netstat.contains("/nc") && netstat.contains("TIME_WAIT"),
        "{netstat}"
    );
    // With the host's network, the sockets of Windows programs are listed too.
    let server = std::net::TcpListener::bind("127.0.0.1:0").expect("listen");
    let port = server.local_addr().expect("address").port();
    let netstat = ok(
        &home,
        &["run", "--rm", "--network", "host", "na", "netstat", "-tln"],
    );
    assert!(
        netstat.contains(&format!("127.0.0.1:{port} ")),
        "{port} not in {netstat}"
    );
}

#[test]
fn links_on_the_default_bridge_are_lines_of_hosts() {
    let home = folder("home-link");
    if !image(&home, "link") {
        return;
    }
    let _cleanup = Cleanup(&home, &["db"]);
    ok(&home, &["run", "-d", "--name", "db", "na", "sleep", "60"]);
    let hosts = ok(
        &home,
        &[
            "run",
            "--rm",
            "--link",
            "db:base",
            "na",
            "cat",
            "/etc/hosts",
        ],
    );
    let line = hosts
        .lines()
        .find(|l| l.contains("\tbase "))
        .unwrap_or_else(|| panic!("no link in {hosts}"));
    assert!(
        line.starts_with("172.17.0.") && line.ends_with(" db"),
        "{line}"
    );
}

#[test]
fn ping_reaches_containers_the_gateway_and_beyond() {
    let home = folder("home-ping");
    if !image(&home, "ping") {
        return;
    }
    ok(
        &home,
        &["network", "create", "--subnet", "10.8.0.0/24", "pn"],
    );
    let _cleanup = Cleanup(&home, &["pinged"]);
    ok(
        &home,
        &[
            "run",
            "-d",
            "--name",
            "pinged",
            "--network",
            "pn",
            "na",
            "sleep",
            "60",
        ],
    );
    let run = |script: &str| {
        ok(
            &home,
            &["run", "--rm", "--network", "pn", "na", "sh", "-c", script],
        )
    };
    // Raw sockets (busybox).
    let out = run("ping -c1 -W3 pinged; ping -c1 -W3 10.8.0.1; ping -c1 -W1 10.8.0.99; true");
    assert!(
        out.contains("64 bytes from 10.8.0.2: seq=0 ttl=64"),
        "{out}"
    );
    assert!(out.contains("64 bytes from 10.8.0.1: seq=0"), "{out}");
    assert!(!out.contains("from 10.8.0.99"), "{out}");
    // Datagram sockets, as the unprivileged ping of iputils.
    assert_eq!(
        run("netaddr ping pinged"),
        "16 bytes from 10.8.0.2 type 0 seq 7 ident own hops yes data elfo\n"
    );
    // An address of the machine is asked through Windows, outside the AppContainer.
    let machine = std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| s.connect("192.0.2.1:9").and_then(|()| s.local_addr()));
    if let Ok(machine) = machine {
        let address = machine.ip().to_string();
        let out = run(&format!("netaddr ping {address}"));
        assert!(
            out.starts_with(&format!("16 bytes from {address} type 0")),
            "{out}"
        );
    }
    let none = elfo(
        &home,
        &[
            "run",
            "--rm",
            "--network",
            "none",
            "na",
            "ping",
            "-c1",
            "8.8.8.8",
        ],
    );
    assert!(
        describe(&none).contains("Network unreachable"),
        "{}",
        describe(&none)
    );
}
