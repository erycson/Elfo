//! Published ports, several containers on the same port, and network modes.

mod common;
use common::{describe, fixture};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn folder(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("elfo-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("create the folder");
    p
}

/// Image with busybox as its entrypoint, in the `home` store.
fn image(home: &Path, ctx: &Path) -> bool {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return false;
    }
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("write");
    let o = elfo(
        home,
        &[],
        &["build", "-t", "bb", ctx.to_str().expect("utf8")],
    );
    assert!(o.status.success(), "{}", describe(&o));
    true
}

fn elfo(home: &Path, env: &[(&str, &str)], args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_loader"))
        .args(args)
        .env("ELFO_HOME", home)
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .output()
        .expect("run the loader")
}

fn compose(ctx: &Path, extra: &str) -> String {
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    static N: AtomicU32 = AtomicU32::new(0);
    let f = ctx.join(format!("compose{}.yml", N.fetch_add(1, Relaxed)));
    std::fs::write(&f, format!("services:\n  a:\n    image: bb\n{extra}")).expect("write");
    f.to_str().expect("utf8").to_string()
}

const SERVER: &str = "B=/bin/busybox; ($B echo $MSG | $B nc -l -p 80 -w 8 >/dev/null &); $B sleep 1; $B nc -w 3 127.0.0.1 80";

#[test]
fn two_containers_listen_on_the_same_port() {
    let home = folder("home-ports");
    let ctx = folder("ctx-ports");
    if !image(&home, &ctx) {
        return;
    }
    let f = |msg: &str| {
        let c = compose(&ctx, &format!("    environment:\n      MSG: {msg}\n"));
        let home = home.clone();
        std::thread::spawn(move || elfo(&home, &[], &["run", "-f", &c, "sh", "-c", SERVER]))
    };
    let (a, b) = (f("one"), f("two"));
    let (a, b) = (a.join().expect("a"), b.join().expect("b"));
    assert_eq!(
        String::from_utf8_lossy(&a.stdout),
        "one\n",
        "{}",
        describe(&a)
    );
    assert_eq!(
        String::from_utf8_lossy(&b.stdout),
        "two\n",
        "{}",
        describe(&b)
    );
    for p in [home, ctx] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn published_port_reaches_from_host() {
    let home = folder("home-pub");
    let ctx = folder("ctx-pub");
    if !image(&home, &ctx) {
        return;
    }
    let c = compose(&ctx, "    ports:\n      - \"18480:80\"\n");
    let mut child = Command::new(env!("CARGO_BIN_EXE_loader"))
        .args([
            "run",
            "-f",
            &c,
            "sh",
            "-c",
            "/bin/busybox echo published | /bin/busybox nc -l -p 80 -w 10",
        ])
        .env("ELFO_HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .expect("run");
    let end = Instant::now() + Duration::from_secs(8);
    let mut text = String::new();
    while Instant::now() < end {
        if let Ok(mut s) = TcpStream::connect(("127.0.0.1", 18480)) {
            let _ = s.write_all(b"x");
            let _ = s.read_to_string(&mut text);
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(text, "published\n");
    for p in [home, ctx] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn none_network_does_not_leave_the_container() {
    let home = folder("home-none");
    let ctx = folder("ctx-none");
    if !image(&home, &ctx) {
        return;
    }
    // A local host server: the container without a network cannot reach it.
    let l = std::net::TcpListener::bind("127.0.0.1:0").expect("listen");
    let port = l.local_addr().expect("address").port();
    let cmd = format!("/bin/busybox nc -w 2 127.0.0.1 {port}");
    let c = compose(&ctx, "    network_mode: none\n");
    let o = elfo(&home, &[], &["run", "-f", &c, "sh", "-c", &cmd]);
    assert!(!o.status.success(), "{}", describe(&o));
    for p in [home, ctx] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn none_network_still_talks_to_itself() {
    let home = folder("home-none2");
    let ctx = folder("ctx-none2");
    if !image(&home, &ctx) {
        return;
    }
    let c = compose(
        &ctx,
        "    network_mode: none\n    environment:\n      MSG: echo\n",
    );
    let o = elfo(&home, &[], &["run", "-f", &c, "sh", "-c", SERVER]);
    assert_eq!(
        String::from_utf8_lossy(&o.stdout),
        "echo\n",
        "{}",
        describe(&o)
    );
    for p in [home, ctx] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn closed_network_rejects_external_destination_immediately() {
    let home = folder("home-closed");
    let ctx = folder("ctx-closed");
    if !image(&home, &ctx) {
        return;
    }
    let internal = "networks:\n  inside:\n    internal: true\nservices:\n  a:\n    image: bb\n    networks: [inside]\n";
    let f = ctx.join("internal.yml");
    std::fs::write(&f, internal).expect("write");
    let f = f.to_str().expect("utf8").to_string();
    let none = compose(&ctx, "    network_mode: none\n");
    for c in [f, none] {
        let t = Instant::now();
        let o = elfo(
            &home,
            &[],
            &[
                "run",
                "-f",
                &c,
                "sh",
                "-c",
                "/bin/busybox nc -w 5 192.0.2.1 80",
            ],
        );
        assert!(!o.status.success(), "{}", describe(&o));
        assert!(
            t.elapsed() < Duration::from_secs(4),
            "took too long: {}",
            describe(&o)
        );
    }
    for p in [home, ctx] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn udp_port_is_published_and_separate_from_tcp() {
    use std::net::UdpSocket;
    let home = folder("home-udp");
    let ctx = folder("ctx-udp");
    if !image(&home, &ctx) {
        return;
    }
    let c = compose(
        &ctx,
        "    ports:\n      - \"127.0.0.1:18553:5353/udp\"\n      - \"127.0.0.1:18554:5353\"\n",
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_loader"))
        .args([
            "run",
            "-f",
            &c,
            "/bin/busybox",
            "nc",
            "-u",
            "-l",
            "-p",
            "5353",
            "-w",
            "10",
        ])
        .env("ELFO_HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .expect("run");
    let sock = UdpSocket::bind("127.0.0.1:0").expect("bind");
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        let _ = sock.send_to(b"datagram\n", ("127.0.0.1", 18553));
        std::thread::sleep(Duration::from_millis(300));
        if child.try_wait().ok().flatten().is_some() {
            break;
        }
        // The TCP port with the same guest number is another socket: nothing listens there.
        if TcpStream::connect(("127.0.0.1", 18554)).is_ok() {
            break;
        }
        if Instant::now() + Duration::from_secs(5) > end {
            break;
        }
    }
    let _ = child.kill();
    let o = child.wait_with_output().expect("wait");
    assert!(
        String::from_utf8_lossy(&o.stdout).contains("datagram"),
        "{}",
        describe(&o)
    );
    for p in [home, ctx] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn host_ip_limits_the_published_address() {
    let home = folder("home-hip");
    let ctx = folder("ctx-hip");
    if !image(&home, &ctx) {
        return;
    }
    let c = compose(&ctx, "    ports:\n      - \"127.0.0.2:18556:80\"\n");
    let mut child = Command::new(env!("CARGO_BIN_EXE_loader"))
        .args([
            "run",
            "-f",
            &c,
            "sh",
            "-c",
            "/bin/busybox echo bound | /bin/busybox nc -l -p 80 -w 10",
        ])
        .env("ELFO_HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .expect("run");
    let end = Instant::now() + Duration::from_secs(8);
    let mut text = String::new();
    let mut other = true;
    while Instant::now() < end {
        if let Ok(mut s) = TcpStream::connect(("127.0.0.2", 18556)) {
            // Another address of the same machine must not reach the container.
            other = TcpStream::connect(("127.0.0.1", 18556)).is_ok();
            let _ = s.write_all(b"x");
            let _ = s.read_to_string(&mut text);
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(text, "bound\n");
    assert!(!other, "127.0.0.1 reached a port published on 127.0.0.2");
    for p in [home, ctx] {
        let _ = std::fs::remove_dir_all(p);
    }
}

/// The host ports `loader port` lists for container `name`.
fn host_ports(home: &Path, name: &str) -> Vec<u16> {
    let o = elfo(home, &[], &["port", name]);
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter_map(|l| l.rsplit(':').next()?.trim().parse().ok())
        .collect()
}

/// Waits for the server behind `port` and returns what it says.
fn fetch(port: u16) -> String {
    use std::io::Read;
    for _ in 0..200 {
        if let Ok(mut c) = std::net::TcpStream::connect(("127.0.0.1", port)) {
            c.set_read_timeout(Some(std::time::Duration::from_secs(20)))
                .expect("timeout");
            let mut text = String::new();
            if c.read_to_string(&mut text).is_ok() && !text.is_empty() {
                return text;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    String::new()
}

/// `-P` publishes every exposed port, and `-p 80` publishes one, on a free host port.
#[test]
fn ports_without_a_host_port_get_a_free_one() {
    let home = folder("publish-all-home");
    let ctx = folder("publish-all-ctx");
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nENTRYPOINT [\"/bin/busybox\"]\nEXPOSE 80\n",
    )
    .expect("Dockerfile");
    let o = elfo(
        &home,
        &[],
        &["build", "-t", "bbx", ctx.to_str().expect("path")],
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let serve = "echo hello | /bin/busybox nc -l -p 80 -w 30";
    for (name, flags) in [("all", &["-P"][..]), ("one", &["-p", "80"][..])] {
        let mut args = vec!["run", "-d", "--name", name];
        args.extend_from_slice(flags);
        args.extend_from_slice(&["bbx", "sh", "-c", serve]);
        let o = elfo(&home, &[], &args);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let mut ports = Vec::new();
        for _ in 0..200 {
            ports = host_ports(&home, name);
            if !ports.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert_eq!(ports.len(), 1, "{name}: {ports:?}");
        assert!(ports[0] != 80 && ports[0] != 0, "{name}: {ports:?}");
        assert_eq!(fetch(ports[0]), "hello\n", "{name}");
        elfo(&home, &[], &["rm", "-f", name]);
    }
}

/// The container reaches its own published port, and the host still does afterwards.
#[test]
fn published_port_is_also_reachable_from_inside() {
    let home = folder("home-inside");
    let ctx = folder("ctx-inside");
    if !image(&home, &ctx) {
        return;
    }
    // `$$` is one `$` for the guest, also in the file that `up` writes per container.
    let c = ctx.join("inside.yml");
    std::fs::write(
        &c,
        "name: inside\nservices:\n  a:\n    image: bb\n    ports: [\"80\"]\n    command: \
         [\"sh\", \"-c\", \"(echo inside | /bin/busybox nc -l -p 80 -w 9 >/dev/null &); \
         /bin/busybox sleep 1; /bin/busybox nc -w 3 127.0.0.1 80; echo rc=$$?; \
         echo after | /bin/busybox nc -l -p 80 -w 30\"]\n",
    )
    .expect("compose");
    let c = c.to_str().expect("utf8");
    let o = elfo(&home, &[], &["compose", "-f", c, "up", "-d"]);
    assert!(o.status.success(), "{}", describe(&o));
    let mut logs = String::new();
    for _ in 0..100 {
        let o = elfo(&home, &[], &["logs", "inside-a-1"]);
        logs = String::from_utf8_lossy(&o.stdout).into_owned();
        if logs.contains("rc=") {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(logs, "inside\nrc=0\n");
    let port = host_ports(&home, "inside-a-1");
    assert_eq!(fetch(port[0]), "after\n");
    elfo(&home, &[], &["compose", "-f", c, "down"]);
    for p in [home, ctx] {
        let _ = std::fs::remove_dir_all(p);
    }
}
