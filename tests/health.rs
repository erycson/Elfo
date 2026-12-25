//! HEALTHCHECK (Compose and Dockerfile) and restart policy.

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

/// Builds image `bb` with busybox, plus the extra lines in the Dockerfile.
fn image(home: &Path, ctx: &Path, extra: &str) -> bool {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return false;
    }
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        format!("FROM scratch\nCOPY busybox /bin/busybox\n{extra}ENTRYPOINT [\"/bin/busybox\"]\n"),
    )
    .expect("write");
    let o = elfo(home, &["build", "-t", "bb", ctx.to_str().expect("utf8")]);
    assert!(o.status.success(), "{}", describe(&o));
    true
}

fn elfo(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(args)
        .env("ELFO_HOME", home)
        .stdin(Stdio::null())
        .output_in_time()
        .expect("run the loader")
}

fn compose(ctx: &Path, name: &str, body: &str) -> String {
    let f = ctx.join(format!("{name}.yml"));
    std::fs::write(&f, format!("services:\n  a:\n    image: bb\n{body}")).expect("write");
    f.to_str().expect("utf8").to_string()
}

fn run(home: &Path, c: &str) -> (Output, Duration) {
    let t = Instant::now();
    let o = elfo(home, &["run", "-f", c]);
    (o, t.elapsed())
}

fn clear(ps: &[&Path]) {
    for p in ps {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn compose_healthcheck_brings_the_container_down() {
    let (home, ctx) = (folder("home-health1"), folder("ctx-health1"));
    if !image(&home, &ctx, "") {
        return;
    }
    let c = compose(
        &ctx,
        "bad",
        "    command: [\"sleep\", \"60\"]\n    restart: \"on-failure:0\"\n    healthcheck:\n      test: [\"CMD\", \"/bin/busybox\", \"false\"]\n      interval: 1s\n      timeout: 5s\n      retries: 2\n",
    );
    let (o, t) = run(&home, &c);
    assert_eq!(o.status.code(), Some(137), "{}", describe(&o));
    assert!(
        t < Duration::from_secs(20),
        "took too long {t:?}: {}",
        describe(&o)
    );
    clear(&[&home, &ctx]);
}

#[test]
fn healthy_healthcheck_lets_the_container_live() {
    let (home, ctx) = (folder("home-health2"), folder("ctx-health2"));
    if !image(&home, &ctx, "") {
        return;
    }
    let c = compose(
        &ctx,
        "good",
        "    command: [\"sh\", \"-c\", \"/bin/busybox sleep 4; echo finished\"]\n    healthcheck:\n      test: [\"CMD\", \"/bin/busybox\", \"true\"]\n      interval: 1s\n      retries: 1\n",
    );
    let (o, _) = run(&home, &c);
    assert!(o.status.success(), "{}", describe(&o));
    assert!(String::from_utf8_lossy(&o.stdout).contains("finished"));
    clear(&[&home, &ctx]);
}

#[test]
fn healthcheck_sees_the_same_container() {
    // The test sees the file the program creates in the container's RAM.
    let (home, ctx) = (folder("home-health3"), folder("ctx-health3"));
    if !image(&home, &ctx, "") {
        return;
    }
    let c = compose(
        &ctx,
        "same",
        "    command: [\"sh\", \"-c\", \"echo ok > /tmp/ready; /bin/busybox sleep 4; echo end\"]\n    tmpfs: /tmp\n    healthcheck:\n      test: [\"CMD\", \"/bin/busybox\", \"cat\", \"/tmp/ready\"]\n      interval: 1s\n      retries: 1\n",
    );
    let (o, _) = run(&home, &c);
    assert!(o.status.success(), "{}", describe(&o));
    clear(&[&home, &ctx]);
}

#[test]
fn dockerfile_healthcheck_applies_and_compose_disables_it() {
    let (home, ctx) = (folder("home-health4"), folder("ctx-health4"));
    if !image(
        &home,
        &ctx,
        "HEALTHCHECK --interval=1s --retries=1 CMD [\"/bin/busybox\", \"false\"]\n",
    ) {
        return;
    }
    let bad = compose(
        &ctx,
        "d1",
        "    command: [\"sleep\", \"60\"]\n    restart: \"on-failure:0\"\n",
    );
    let (o, t) = run(&home, &bad);
    assert_eq!(o.status.code(), Some(137), "{}", describe(&o));
    assert!(t < Duration::from_secs(20), "took too long {t:?}");
    let off = compose(
        &ctx,
        "d2",
        "    command: [\"sleep\", \"4\"]\n    healthcheck:\n      disable: true\n",
    );
    let (o, _) = run(&home, &off);
    assert!(o.status.success(), "{}", describe(&o));
    clear(&[&home, &ctx]);
}

#[test]
fn unhealthy_restarts_by_restart_policy() {
    let (home, ctx) = (folder("home-health5"), folder("ctx-health5"));
    if !image(&home, &ctx, "") {
        return;
    }
    let data = ctx.join("data");
    std::fs::create_dir_all(&data).expect("folder");
    let c = compose(
        &ctx,
        "restarts",
        &format!(
            "    command: [\"sh\", \"-c\", \"echo x >> /d/log; /bin/busybox sleep 60\"]\n    restart: \"on-failure:1\"\n    volumes:\n      - \"{}:/d\"\n    healthcheck:\n      test: [\"CMD\", \"/bin/busybox\", \"false\"]\n      interval: 1s\n      retries: 1\n",
            data.to_str().expect("utf8").replace(char::from(92), "/")
        ),
    );
    let (o, t) = run(&home, &c);
    assert_eq!(o.status.code(), Some(137), "{}", describe(&o));
    assert!(t < Duration::from_secs(40), "took too long {t:?}");
    let log = std::fs::read_to_string(data.join("log")).expect("log");
    assert_eq!(log.lines().count(), 2, "{log:?}\n{}", describe(&o));
    clear(&[&home, &ctx]);
}

fn spawn(home: &Path, args: &[&str]) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(args)
        .env("ELFO_HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn_in_time()
        .expect("spawn")
}

/// The id of the only container `ps` lists, with the whole listing.
fn wait_ps(home: &Path, want: &str) -> Option<(String, String)> {
    for _ in 0..60 {
        let o = elfo(home, &["ps"]);
        let text = String::from_utf8_lossy(&o.stdout).to_string();
        if text.contains(want)
            && let Some(id) = text
                .lines()
                .nth(1)
                .and_then(|l| l.split_whitespace().next())
        {
            return Some((id.to_string(), text));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    None
}

#[test]
fn unhealthy_without_restart_is_only_marked_and_stop_works() {
    let (home, ctx) = (folder("home-health6"), folder("ctx-health6"));
    if !image(&home, &ctx, "") {
        return;
    }
    let c = compose(
        &ctx,
        "marks",
        "    command: [\"sleep\", \"60\"]
    healthcheck:
      test: [\"CMD\", \"/bin/busybox\", \"false\"]
      interval: 1s
      retries: 2
",
    );
    let mut child = spawn(&home, &["run", "-f", &c]);
    let (id, text) = wait_ps(&home, "(unhealthy)").expect("never became unhealthy");
    assert!(text.contains("bb"), "{text}");
    // Docker does not kill it: still running a moment later.
    std::thread::sleep(Duration::from_secs(2));
    assert!(child.try_wait().expect("wait").is_none());
    let i = elfo(&home, &["inspect", &id]);
    assert!(String::from_utf8_lossy(&i.stdout).contains("\"unhealthy\""));
    assert!(elfo(&home, &["stop", &id]).status.success());
    assert!(child.wait().is_ok());
    assert!(!String::from_utf8_lossy(&elfo(&home, &["ps"]).stdout).contains("bb"));
    clear(&[&home, &ctx]);
}

#[test]
fn stop_is_not_undone_by_the_restart_policy() {
    let (home, ctx) = (folder("home-health7"), folder("ctx-health7"));
    if !image(&home, &ctx, "") {
        return;
    }
    let c = compose(
        &ctx,
        "always",
        "    command: [\"sleep\", \"60\"]
    restart: always
",
    );
    let mut child = spawn(&home, &["run", "-f", &c]);
    let (id, _) = wait_ps(&home, "Up").expect("never listed");
    assert!(elfo(&home, &["stop", &id]).status.success());
    let t = Instant::now();
    while child.try_wait().expect("wait").is_none() {
        assert!(
            t.elapsed() < Duration::from_secs(20),
            "supervisor did not leave"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    clear(&[&home, &ctx]);
}

/// `State.Health` of the container, once `done` says it is what was waited for.
fn health_until(home: &Path, name: &str, done: impl Fn(&serde_json::Value) -> bool) -> String {
    let t = Instant::now();
    loop {
        let o = elfo(
            home,
            &["inspect", "--format", "{{json .State.Health}}", name],
        );
        let text = String::from_utf8_lossy(&o.stdout).to_string();
        if serde_json::from_str(&text).is_ok_and(|v| done(&v)) {
            return text;
        }
        assert!(t.elapsed() < Duration::from_secs(60), "{}", describe(&o));
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[test]
fn inspect_keeps_the_last_probes_with_output_and_exit_code() {
    let (home, ctx) = (folder("home-health8"), folder("ctx-health8"));
    if !image(
        &home,
        &ctx,
        "HEALTHCHECK --interval=300ms --retries=1 CMD [\"/bin/busybox\", \"sh\", \"-c\", \"echo out; echo err >&2; exit 3\"]\n",
    ) {
        return;
    }
    let o = elfo(
        &home,
        &["run", "-d", "--name", "probed", "bb", "sleep", "60"],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let text = health_until(&home, "probed", |v| v["FailingStreak"].as_u64() >= Some(7));
    let health: serde_json::Value = serde_json::from_str(&text).expect("JSON");
    let log = health["Log"].as_array().expect("Log");
    assert_eq!(health["Status"], "unhealthy", "{text}");
    assert_eq!(log.len(), 5, "{text}");
    for probe in log {
        assert_eq!(probe["ExitCode"], 3, "{text}");
        assert_eq!(probe["Output"], "out\nerr\n", "{text}");
        let (start, end) = (probe["Start"].as_str(), probe["End"].as_str());
        assert!(start.is_some() && start <= end, "{text}");
    }
    elfo(&home, &["rm", "-f", "probed"]);
    clear(&[&home, &ctx]);
}

#[test]
fn a_probe_over_its_timeout_is_logged_as_such() {
    let (home, ctx) = (folder("home-health9"), folder("ctx-health9"));
    if !image(
        &home,
        &ctx,
        "HEALTHCHECK --interval=300ms --timeout=1s --retries=1 CMD [\"/bin/busybox\", \"sleep\", \"30\"]\n",
    ) {
        return;
    }
    let o = elfo(&home, &["run", "-d", "--name", "slow", "bb", "sleep", "60"]);
    assert!(o.status.success(), "{}", describe(&o));
    let text = health_until(&home, "slow", |v| v["Status"] == "unhealthy");
    let health: serde_json::Value = serde_json::from_str(&text).expect("JSON");
    let probe = &health["Log"][0];
    assert_eq!(probe["ExitCode"], -1, "{text}");
    assert_eq!(
        probe["Output"], "Health check exceeded timeout (1s)",
        "{text}"
    );
    elfo(&home, &["rm", "-f", "slow"]);
    clear(&[&home, &ctx]);
}

/// Go reserves hundreds of MiB it does not use: under `--memory` none of it is charged.
#[test]
fn reservations_do_not_count_against_the_memory_limit() {
    let (home, ctx) = (folder("home-health10"), folder("ctx-health10"));
    std::fs::copy(fixture("musl/loopany"), ctx.join("loopany")).expect("copy");
    if !image(&home, &ctx, "COPY loopany /loopany\n") {
        return;
    }
    let o = elfo(
        &home,
        &[
            "run",
            "--rm",
            "-m",
            "128m",
            "--entrypoint",
            "/loopany",
            "bb",
            "reserve",
        ],
    );
    assert_eq!(
        String::from_utf8_lossy(&o.stdout),
        "reserved 3\n",
        "{}",
        describe(&o)
    );
    clear(&[&home, &ctx]);
}

/// `Healthcheck` in inspect holds what is set, as Docker does: nanoseconds, no defaults, the
/// container's own settings over the image's.
#[test]
fn inspect_gives_the_healthcheck_as_docker_does() {
    let (home, ctx) = (folder("home-hcinspect"), folder("ctx-hcinspect"));
    if !image(
        &home,
        &ctx,
        "HEALTHCHECK --interval=3s --start-period=4s --start-interval=1s CMD true\n",
    ) {
        return;
    }
    let healthcheck = |name: &str| -> serde_json::Value {
        let o = elfo(
            &home,
            &["inspect", "-f", "{{json .Config.Healthcheck}}", name],
        );
        assert!(o.status.success(), "{}", describe(&o));
        serde_json::from_slice(&o.stdout).expect("JSON")
    };
    let of_image = serde_json::json!({"Test": ["CMD-SHELL", "true"], "Interval": 3_000_000_000u64,
        "StartPeriod": 4_000_000_000u64, "StartInterval": 1_000_000_000u64});
    assert_eq!(healthcheck("bb"), of_image);
    for (name, flags) in [
        ("plain", &[][..]),
        (
            "tuned",
            &["--health-start-interval=2s", "--health-retries=5"],
        ),
        ("none", &["--no-healthcheck"]),
    ] {
        let args = [&["create", "--name", name], flags, &["bb", "true"]].concat();
        let o = elfo(&home, &args);
        assert!(o.status.success(), "{}", describe(&o));
    }
    assert_eq!(healthcheck("plain"), of_image);
    let mut tuned = of_image.clone();
    tuned["StartInterval"] = 2_000_000_000u64.into();
    tuned["Retries"] = 5.into();
    assert_eq!(healthcheck("tuned"), tuned);
    let mut none = of_image;
    none["Test"] = serde_json::json!(["NONE"]);
    assert_eq!(healthcheck("none"), none);
    for name in ["plain", "tuned", "none"] {
        elfo(&home, &["rm", "-f", name]);
    }
    clear(&[&home, &ctx]);
}
