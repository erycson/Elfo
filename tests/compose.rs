//! Compose: files merged, profiles, replicas, labels, recreate, orphans, `run`, `exec`, `ls`, `down`.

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

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

struct Env {
    home: PathBuf,
    ctx: PathBuf,
}

impl Env {
    fn new(name: &str) -> Option<Env> {
        let busybox = fixture("alpine/busybox");
        if !busybox.is_file() {
            return None;
        }
        let (home, ctx) = (
            folder(&format!("home-{name}")),
            folder(&format!("ctx-{name}")),
        );
        let mut tries = 0;
        while let Err(e) = std::fs::copy(&busybox, ctx.join("busybox")) {
            tries += 1;
            assert!(tries < 50, "copy: {e}");
            std::thread::sleep(Duration::from_millis(100));
        }
        std::fs::write(
            ctx.join("Dockerfile"),
            "FROM scratch\nCOPY busybox /bin/busybox\nENTRYPOINT [\"/bin/busybox\"]\n",
        )
        .expect("write");
        let o = elfo(&home, &["build", "-t", "bb", ctx.to_str().expect("utf8")]);
        assert!(o.status.success(), "{}", describe(&o));
        Some(Env { home, ctx })
    }

    fn write(&self, name: &str, body: &str) -> String {
        let f = self.ctx.join(name);
        std::fs::write(&f, body).expect("write");
        f.to_str().expect("utf8").to_string()
    }

    /// `elfo compose -p proj <args>`
    fn c(&self, args: &[&str]) -> Output {
        let mut a = vec!["compose", "-p", "proj"];
        a.extend_from_slice(args);
        elfo(&self.home, &a)
    }

    fn ok(&self, args: &[&str]) -> String {
        let o = self.c(args);
        assert!(o.status.success(), "{args:?}: {}", describe(&o));
        text(&o.stdout)
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.home);
        let _ = std::fs::remove_dir_all(&self.ctx);
    }
}

const SLEEP: &str = "[\"sleep\", \"300\"]";

#[test]
fn files_merge_profiles_and_config() {
    let Some(e) = Env::new("cmp1") else { return };
    let base = e.write(
        "a.yml",
        &format!(
            "services:\n  web:\n    image: bb\n    command: {SLEEP}\n    environment:\n      A: \"1\"\n  tool:\n    image: bb\n    profiles: [debug]\n    command: {SLEEP}\n"
        ),
    );
    let over = e.write(
        "b.yml",
        "services:\n  web:\n    environment:\n      B: \"2\"\n",
    );
    let services = e.ok(&["-f", &base, "-f", &over, "config", "--services"]);
    assert_eq!(services.trim(), "web", "profile service is off: {services}");
    let with = e.ok(&["-f", &base, "--profile", "debug", "config", "--services"]);
    assert!(with.contains("tool") && with.contains("web"), "{with}");
    let json = e.ok(&["-f", &base, "-f", &over, "config", "--format", "json"]);
    assert!(json.contains("\"A\"") && json.contains("\"B\""), "{json}");
    let hash = e.ok(&["-f", &base, "config", "--hash", "web"]);
    assert!(hash.starts_with("web "), "{hash}");
    let o = e.c(&["-f", &base, "config", "--bogus"]);
    assert!(!o.status.success());
}

#[test]
fn up_replicas_labels_recreate_orphans_and_down() {
    let Some(e) = Env::new("cmp2") else { return };
    let f1 = e.write(
        "c.yml",
        &format!(
            "services:\n  web:\n    image: bb\n    command: {SLEEP}\n    labels:\n      team: x\n    deploy:\n      replicas: 2\n  old:\n    image: bb\n    command: {SLEEP}\n"
        ),
    );
    e.ok(&["-f", &f1, "up", "-d"]);
    let ps = e.ok(&["-f", &f1, "ps"]);
    assert!(
        ps.contains("proj-web-1") && ps.contains("proj-web-2") && ps.contains("proj-old-1"),
        "{ps}"
    );
    let ls = e.ok(&["ls"]);
    assert!(ls.contains("proj") && ls.contains("running(3)"), "{ls}");
    // Labels of Compose on the container.
    let insp = text(&elfo(&e.home, &["inspect", "proj-web-1"]).stdout);
    assert!(
        insp.contains("com.docker.compose.service") && insp.contains("\"team\""),
        "{insp}"
    );
    // The same file again changes nothing.
    let again = e.c(&["-f", &f1, "up", "-d"]);
    assert!(
        text(&again.stderr).contains("Running"),
        "{}",
        describe(&again)
    );
    // A change in the service recreates it; a service gone from the file is an orphan.
    let f2 = e.write(
        "c.yml",
        &format!(
            "services:\n  web:\n    image: bb\n    command: {SLEEP}\n    labels:\n      team: y\n    deploy:\n      replicas: 1\n"
        ),
    );
    let up = e.c(&["-f", &f2, "up", "-d"]);
    let err = text(&up.stderr);
    assert!(up.status.success(), "{}", describe(&up));
    assert!(
        err.contains("orphan") && err.contains("proj-old-1"),
        "{err}"
    );
    assert!(err.contains("Recreated"), "{err}");
    let ps = e.ok(&["-f", &f2, "ps"]);
    assert!(!ps.contains("proj-web-2"), "replica removed: {ps}");
    // --scale
    e.ok(&[
        "-f",
        &f2,
        "up",
        "-d",
        "--scale",
        "web=3",
        "--remove-orphans",
    ]);
    let ps = e.ok(&["-f", &f2, "ps", "-q"]);
    assert_eq!(ps.lines().count(), 3, "{ps}");
    // exec
    let out = e.ok(&["-f", &f2, "exec", "web", "busybox", "echo", "hi"]);
    assert_eq!(out.trim(), "hi");
    // Standard input is on by default, as in Compose.
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(["compose", "-p", "proj", "-f", &f2, "exec", "--interactive"])
        .args(["web", "busybox", "cat"])
        .env("ELFO_HOME", &e.home)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn_in_time()
        .expect("compose exec");
    std::io::Write::write_all(&mut child.stdin.take().expect("stdin"), b"piped\n")
        .expect("write to stdin");
    let out = child.wait_with_output().expect("compose exec");
    assert_eq!(text(&out.stdout), "piped\n", "{}", describe(&out));
    // --dry-run changes nothing
    e.ok(&["-f", &f2, "--dry-run", "down"]);
    assert_eq!(e.ok(&["-f", &f2, "ps", "-q"]).lines().count(), 3);
    e.ok(&["-f", &f2, "down"]);
    assert!(e.ok(&["-f", &f2, "ps", "-a", "-q"]).trim().is_empty());
}

#[test]
fn networks_depends_on_run_and_wait() {
    let Some(e) = Env::new("cmp3") else { return };
    let f = e.write(
        "c.yml",
        &format!(
            "services:\n  db:\n    image: bb\n    command: {SLEEP}\n    networks: [back]\n  job:\n    image: bb\n    command: [\"echo\", \"done\"]\n    depends_on:\n      db:\n        condition: service_started\nnetworks:\n  back: {{}}\n  unused: {{}}\n"
        ),
    );
    e.ok(&["-f", &f, "up", "-d", "db"]);
    let nets = text(&elfo(&e.home, &["network", "ls"]).stdout);
    assert!(nets.contains("proj_back"), "{nets}");
    assert!(!nets.contains("proj_unused"), "{nets}");
    // `run` a one-off container: its output, its exit code, and it is not part of `ps`.
    let o = e.c(&["-f", &f, "run", "--rm", "job", "echo", "from-run"]);
    assert!(o.status.success(), "{}", describe(&o));
    assert!(text(&o.stdout).contains("from-run"), "{}", describe(&o));
    let o = e.c(&[
        "-f",
        &f,
        "run",
        "--rm",
        "--no-deps",
        "job",
        "sh",
        "-c",
        "exit 3",
    ]);
    assert_eq!(o.status.code(), Some(3), "{}", describe(&o));
    // Its input is that of the command, and `--rm` leaves nothing behind.
    let piped = |args: &[&str]| {
        let script = "read a; echo got=$a; echo err >&2; exit 4";
        let mut child = Command::new(env!("CARGO_BIN_EXE_elfo"))
            .args([
                "compose",
                "-f",
                &f,
                "run",
                "--rm",
                "--no-deps",
                "--name",
                "one",
            ])
            .args(args)
            .args(["job", "sh", "-c", script])
            .env("ELFO_HOME", &e.home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn_in_time()
            .expect("compose run");
        std::io::Write::write_all(&mut child.stdin.take().expect("stdin"), b"piped\n")
            .expect("write to stdin");
        let o = child.wait_with_output().expect("compose run");
        assert!(text(&o.stderr).ends_with("err\n"), "{}", describe(&o));
        assert!(!e.home.join("containers").join("one").exists());
        (o.status.code(), text(&o.stdout))
    };
    assert_eq!(piped(&[]), (Some(4), "got=piped\n".to_string()));
    let without = piped(&["--interactive=false"]);
    assert_eq!(without, (Some(4), "got=\n".to_string()));
    // wait for a service that finishes.
    e.ok(&["-f", &f, "up", "-d", "--no-deps", "job"]);
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if e.ok(&["-f", &f, "ps", "-a", "--status", "exited"])
            .contains("proj-job-1")
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let logs = e.ok(&["-f", &f, "logs", "job"]);
    assert!(logs.contains("done"), "{logs}");
    e.ok(&["-f", &f, "down"]);
    let nets = text(&elfo(&e.home, &["network", "ls"]).stdout);
    assert!(
        !nets.contains("proj_back"),
        "network removed by down: {nets}"
    );
}

#[test]
fn errors_like_docker() {
    let Some(e) = Env::new("cmp4") else { return };
    let f = e.write(
        "c.yml",
        &format!("services:\n  web:\n    image: bb\n    command: {SLEEP}\n"),
    );
    let o = e.c(&["-f", &f, "up", "-d", "nope"]);
    assert!(!o.status.success() && text(&o.stderr).contains("no such service"));
    let o = e.c(&["-f", &f, "bogus"]);
    assert!(!o.status.success() && text(&o.stderr).contains("unknown docker command"));
    let o = e.c(&["-f", &f, "up", "--force-recreate", "--no-recreate", "-d"]);
    assert!(!o.status.success() && text(&o.stderr).contains("incompatible"));
    let o = e.c(&["-f", &f, "exec", "web", "true"]);
    assert!(!o.status.success() && text(&o.stderr).contains("not running"));
    let o = e.c(&[
        "-f",
        &e.write(
            "bad.yml",
            "services:\n  web:\n    image: bb\n    bogus_key: 1\n",
        ),
        "config",
    ]);
    assert!(!o.status.success(), "unknown key must fail");
}

#[test]
fn secrets_have_their_owner_and_mode_and_down_needs_no_variable() {
    let Some(e) = Env::new("cmp-owner") else {
        return;
    };
    let f = e.write(
        "owner.yml",
        "services:\n  web:\n    image: bb\n    command: [\"ls\", \"-ln\", \"/etc/c\"]\n    \
         secrets: [{source: t, mode: 0400}]\n    configs: [{source: c, target: /etc/c, uid: \"7\", gid: \"8\", mode: 0640}]\n\
         secrets:\n  t: {environment: ELFO_TEST_UNSET}\nconfigs:\n  c: {content: hello}\n",
    );
    let o = e.c(&["-f", &f, "up"]);
    assert!(!o.status.success() && text(&o.stderr).contains("ELFO_TEST_UNSET is not set"));
    e.ok(&["-f", &f, "down"]);
    let body = std::fs::read_to_string(&f)
        .expect("read")
        .replace("environment: ELFO_TEST_UNSET", "content: x");
    let f = e.write("owner.yml", &body);
    let out = e.ok(&["-f", &f, "up"]);
    assert!(out.contains("-rw-r-----") && out.contains(" 7 "), "{out}");
    e.ok(&["-f", &f, "down"]);
}
