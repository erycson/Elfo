//! Compose projects: several services, `depends_on`, names between services, `up`/`ps`/`logs`/`down`.

mod common;
use common::{InTime, describe, fixture};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn folder(name: &str) -> PathBuf {
    let p = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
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

fn image(home: &Path, ctx: &Path) -> bool {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return false;
    }
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(ctx.join("msg"), "hello-from-db\n").expect("write");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY msg /msg\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("write");
    let o = elfo(home, &["build", "-t", "bb", ctx.to_str().expect("utf8")]);
    assert!(o.status.success(), "{}", describe(&o));
    true
}

fn compose(home: &Path, file: &str, args: &[&str]) -> Output {
    let mut a = vec!["compose", "-f", file, "-p", "proj"];
    a.extend_from_slice(args);
    elfo(home, &a)
}

#[test]
fn services_reach_each_other_by_name() {
    let (home, ctx) = (folder("home-proj1"), folder("ctx-proj1"));
    if !image(&home, &ctx) {
        return;
    }
    let file = ctx.join("compose.yml");
    std::fs::write(
        &file,
        "services:
  db:
    image: bb
    command: [\"nc\", \"-ll\", \"-p\", \"5432\", \"-e\", \"/bin/busybox\", \"cat\", \"/msg\"]
    healthcheck:
      test: [\"CMD\", \"/bin/busybox\", \"nc\", \"-z\", \"127.0.0.1\", \"5432\"]
      interval: 1s
      timeout: 5s
  web:
    image: bb
    command: [\"nc\", \"db\", \"5432\"]
    depends_on:
      db:
        condition: service_healthy
",
    )
    .expect("write");
    let f = file.to_str().expect("utf8");
    let o = compose(&home, f, &["up", "-d"]);
    assert!(o.status.success(), "{}", describe(&o));
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut logs = String::new();
    while Instant::now() < deadline {
        logs = String::from_utf8_lossy(&compose(&home, f, &["logs"]).stdout).into_owned();
        if logs.contains("hello-from-db") {
            break;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    let ps = String::from_utf8_lossy(&compose(&home, f, &["ps"]).stdout).into_owned();
    let down = compose(&home, f, &["down"]);
    assert!(
        logs.contains("web") && logs.contains("hello-from-db"),
        "logs: {logs}\nps: {ps}"
    );
    assert!(ps.contains("proj-db-1") && ps.contains("Up"), "{ps}");
    assert!(down.status.success(), "{}", describe(&down));
    let after = String::from_utf8_lossy(&compose(&home, f, &["ps"]).stdout).into_owned();
    assert!(!after.contains("Up"), "{after}");
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&ctx);
}

#[test]
fn depends_on_validation() {
    for (bad, why) in [
        (
            "services:\n  a:\n    image: x\n    depends_on: [b]\n",
            "undefined or disabled",
        ),
        (
            "services:\n  a:\n    image: x\n    depends_on: [b]\n  b:\n    image: x\n    depends_on: [a]\n",
            "cycle",
        ),
    ] {
        let p = crate_parse(bad);
        assert!(p.contains(why), "{p}");
    }
}

fn crate_parse(text: &str) -> String {
    let ctx = folder("ctx-proj2");
    let f = ctx.join("c.yml");
    std::fs::write(&f, text).expect("write");
    let o = compose(&ctx, f.to_str().expect("utf8"), &["config"]);
    let _ = std::fs::remove_dir_all(&ctx);
    String::from_utf8_lossy(&o.stderr).into_owned()
}
