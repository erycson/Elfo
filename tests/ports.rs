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
        .env("ELFO_SANDBOX", "0")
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
