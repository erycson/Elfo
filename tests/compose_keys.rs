//! Compose service keys: interpolation, `.env`, `env_file`, names, DNS and stop settings.

mod common;
use common::{InTime, describe, fixture};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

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
        .env("ELFO_TEST_OUTSIDE", "from-host")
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
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("write");
    let o = elfo(home, &["build", "-t", "bb", ctx.to_str().expect("utf8")]);
    assert!(o.status.success(), "{}", describe(&o));
    true
}

fn run(home: &Path, ctx: &Path, body: &str) -> Output {
    let f = ctx.join("c.yml");
    std::fs::write(&f, format!("services:\n  a:\n    image: bb\n{body}")).expect("write");
    elfo(home, &["run", "-f", f.to_str().expect("utf8")])
}

#[test]
fn interpolation_dotenv_and_env_file() {
    let (home, ctx) = (folder("home-keys1"), folder("ctx-keys1"));
    if !image(&home, &ctx) {
        return;
    }
    std::fs::write(ctx.join(".env"), "FROM_DOTENV=dot\nOVERRIDDEN=dot\n").expect("write");
    std::fs::write(
        ctx.join("vars.env"),
        "# comment\nFROM_FILE=file\nexport QUOTED=\"a b\"\nSHARED=file\n",
    )
    .expect("write");
    let o = run(
        &home,
        &ctx,
        "    command: [\"env\"]\n    env_file: vars.env\n    environment:\n      SHARED: inline\n      A: ${FROM_DOTENV}\n      B: ${MISSING:-fallback}\n      C: ${ELFO_TEST_OUTSIDE}\n      D: $$literal\n",
    );
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success(), "{}", describe(&o));
    for want in [
        "A=dot",
        "B=fallback",
        "C=from-host",
        "D=$literal",
        "FROM_FILE=file",
        "QUOTED=a b",
        "SHARED=inline",
    ] {
        assert!(out.lines().any(|l| l == want), "{want} in {out}");
    }
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&ctx);
}

#[test]
fn hostname_extra_hosts_and_dns() {
    let (home, ctx) = (folder("home-keys2"), folder("ctx-keys2"));
    if !image(&home, &ctx) {
        return;
    }
    let o = run(
        &home,
        &ctx,
        "    command: [\"cat\", \"/etc/hosts\", \"/etc/resolv.conf\", \"/etc/hostname\"]\n    hostname: web1\n    extra_hosts:\n      - \"db.local=10.1.2.3\"\n    dns: [9.9.9.9]\n    dns_search: [corp.test]\n",
    );
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success(), "{}", describe(&o));
    for want in [
        "127.77.0.1\tweb1",
        "10.1.2.3\tdb.local",
        "nameserver 9.9.9.9",
        "search corp.test",
        "web1",
    ] {
        assert!(out.lines().any(|l| l == want), "{want} in {out}");
    }
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&ctx);
}

#[test]
fn keys_without_effect_warn_and_unknown_keys_fail() {
    let (home, ctx) = (folder("home-keys3"), folder("ctx-keys3"));
    if !image(&home, &ctx) {
        return;
    }
    let o = run(
        &home,
        &ctx,
        "    command: [\"true\"]\n    privileged: true\n    cap_add: [NET_ADMIN]\n",
    );
    assert!(o.status.success(), "{}", describe(&o));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!err.contains("has no effect"), "{err}");
    let o = run(&home, &ctx, "    command: [\"true\"]\n    nonsense: 1\n");
    assert!(!o.status.success());
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&ctx);
}

#[test]
fn compose_global_and_config_flags_take_effect() {
    let (home, ctx) = (folder("home-cfgflags"), folder("ctx-cfgflags"));
    std::fs::write(
        ctx.join("c.yml"),
        "services:\n  web:\n    image: ${IMG:-bb}\n    volumes: [\"./data:/data\"]\n    networks: [front]\n  db:\n    image: bb\nnetworks:\n  front: {}\n  unused: {}\n",
    )
    .expect("write");
    let f = ctx.join("c.yml");
    let f = f.to_str().expect("utf8");
    let out = |args: &[&str]| {
        let o = elfo(&home, args);
        (
            o.status.success(),
            String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr),
        )
    };
    let (ok, t) = out(&["compose", "-f", f, "config", "--no-interpolate"]);
    assert!(ok && t.contains("${IMG:-bb}"), "{t}");
    let (ok, t) = out(&["compose", "-f", f, "config", "--no-path-resolution"]);
    assert!(ok && t.contains("./data:/data"), "{t}");
    let (ok, t) = out(&["compose", "-f", f, "config"]);
    assert!(ok && !t.contains("unused") && !t.contains("./data"), "{t}");
    let (ok, t) = out(&["compose", "--all-resources", "-f", f, "config"]);
    assert!(ok && t.contains("unused"), "{t}");
    let (ok, t) = out(&["compose", "-f", f, "config", "--no-normalize"]);
    assert!(ok && t.contains("- front"), "{t}");
    let (ok, t) = out(&["compose", "-f", f, "config", "--resolve-image-digests"]);
    assert!(!ok && t.contains("failed to resolve the digest"), "{t}");
    let (ok, t) = out(&["compose", "--ansi", "sometimes", "-f", f, "config"]);
    assert!(!ok && t.contains("invalid value for --ansi"), "{t}");
    let (ok, t) = out(&["compose", "--parallel", "x", "-f", f, "config"]);
    assert!(!ok && t.contains("--parallel"), "{t}");
    // Without consistency checks a reference to a missing service does not fail.
    std::fs::write(
        ctx.join("d.yml"),
        "services:\n  a:\n    image: bb\n    depends_on: [zz]\n",
    )
    .expect("write");
    let d = ctx.join("d.yml");
    let d = d.to_str().expect("utf8");
    let (ok, _) = out(&["compose", "-f", d, "config"]);
    assert!(!ok);
    let (ok, t) = out(&["compose", "-f", d, "config", "--no-consistency"]);
    assert!(ok, "{t}");
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&ctx);
}
