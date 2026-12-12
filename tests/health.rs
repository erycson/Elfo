//! HEALTHCHECK (Compose e Dockerfile) e política de reinício.

mod common;
use common::{describe, fixture};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn folder(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("elfo-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("criar a pasta");
    p
}

/// Constrói a imagem `bb` com o busybox, mais as linhas extras no Dockerfile.
fn image(home: &Path, ctx: &Path, extra: &str) -> bool {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return false;
    }
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copiar");
    std::fs::write(
        ctx.join("Dockerfile"),
        format!("FROM scratch\nCOPY busybox /bin/busybox\n{extra}ENTRYPOINT [\"/bin/busybox\"]\n"),
    )
    .expect("escrever");
    let o = elfo(home, &["build", "-t", "bb", ctx.to_str().expect("utf8")]);
    assert!(o.status.success(), "{}", describe(&o));
    true
}

fn elfo(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_loader"))
        .args(args)
        .env("ELFO_HOME", home)
        .stdin(Stdio::null())
        .output()
        .expect("executar o loader")
}

fn compose(ctx: &Path, name: &str, body: &str) -> String {
    let f = ctx.join(format!("{name}.yml"));
    std::fs::write(&f, format!("services:\n  a:\n    image: bb\n{body}")).expect("escrever");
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
    let (home, ctx) = (folder("casa-saude1"), folder("ctx-saude1"));
    if !image(&home, &ctx, "") {
        return;
    }
    let c = compose(
        &ctx,
        "ruim",
        "    command: [\"sleep\", \"60\"]\n    restart: \"on-failure:0\"\n    healthcheck:\n      test: [\"CMD\", \"/bin/busybox\", \"false\"]\n      interval: 1s\n      timeout: 5s\n      retries: 2\n",
    );
    let (o, t) = run(&home, &c);
    assert_eq!(o.status.code(), Some(137), "{}", describe(&o));
    assert!(
        t < Duration::from_secs(20),
        "demorou {t:?}: {}",
        describe(&o)
    );
    clear(&[&home, &ctx]);
}

#[test]
fn healthy_healthcheck_lets_the_container_live() {
    let (home, ctx) = (folder("casa-saude2"), folder("ctx-saude2"));
    if !image(&home, &ctx, "") {
        return;
    }
    let c = compose(
        &ctx,
        "bom",
        "    command: [\"sh\", \"-c\", \"/bin/busybox sleep 4; echo terminou\"]\n    healthcheck:\n      test: [\"CMD\", \"/bin/busybox\", \"true\"]\n      interval: 1s\n      retries: 1\n",
    );
    let (o, _) = run(&home, &c);
    assert!(o.status.success(), "{}", describe(&o));
    assert!(String::from_utf8_lossy(&o.stdout).contains("terminou"));
    clear(&[&home, &ctx]);
}

#[test]
fn healthcheck_sees_the_same_container() {
    // O teste enxerga o arquivo que o programa cria na RAM do contêiner.
    let (home, ctx) = (folder("casa-saude3"), folder("ctx-saude3"));
    if !image(&home, &ctx, "") {
        return;
    }
    let c = compose(
        &ctx,
        "mesmo",
        "    command: [\"sh\", \"-c\", \"echo ok > /tmp/pronto; /bin/busybox sleep 4; echo fim\"]\n    tmpfs: /tmp\n    healthcheck:\n      test: [\"CMD\", \"/bin/busybox\", \"cat\", \"/tmp/pronto\"]\n      interval: 1s\n      retries: 1\n",
    );
    let (o, _) = run(&home, &c);
    assert!(o.status.success(), "{}", describe(&o));
    clear(&[&home, &ctx]);
}

#[test]
fn dockerfile_healthcheck_applies_and_compose_disables_it() {
    let (home, ctx) = (folder("casa-saude4"), folder("ctx-saude4"));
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
    assert!(t < Duration::from_secs(20), "demorou {t:?}");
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
    let (home, ctx) = (folder("casa-saude5"), folder("ctx-saude5"));
    if !image(&home, &ctx, "") {
        return;
    }
    let data = ctx.join("dados");
    std::fs::create_dir_all(&data).expect("pasta");
    let c = compose(
        &ctx,
        "reinicia",
        &format!(
            "    command: [\"sh\", \"-c\", \"echo x >> /d/log; /bin/busybox sleep 60\"]\n    restart: \"on-failure:1\"\n    volumes:\n      - \"{}:/d\"\n    healthcheck:\n      test: [\"CMD\", \"/bin/busybox\", \"false\"]\n      interval: 1s\n      retries: 1\n",
            data.to_str().expect("utf8").replace(char::from(92), "/")
        ),
    );
    let (o, t) = run(&home, &c);
    assert_eq!(o.status.code(), Some(137), "{}", describe(&o));
    assert!(t < Duration::from_secs(40), "demorou {t:?}");
    let log = std::fs::read_to_string(data.join("log")).expect("log");
    assert_eq!(log.lines().count(), 2, "{log:?}\n{}", describe(&o));
    clear(&[&home, &ctx]);
}

fn spawn(home: &Path, args: &[&str]) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_loader"))
        .args(args)
        .env("ELFO_HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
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
    let (home, ctx) = (folder("casa-saude6"), folder("ctx-saude6"));
    if !image(&home, &ctx, "") {
        return;
    }
    let c = compose(
        &ctx,
        "marca",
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
    assert!(String::from_utf8_lossy(&i.stdout).contains("health=unhealthy"));
    assert!(elfo(&home, &["stop", &id]).status.success());
    assert!(child.wait().is_ok());
    assert!(!String::from_utf8_lossy(&elfo(&home, &["ps"]).stdout).contains("bb"));
    clear(&[&home, &ctx]);
}

#[test]
fn stop_is_not_undone_by_the_restart_policy() {
    let (home, ctx) = (folder("casa-saude7"), folder("ctx-saude7"));
    if !image(&home, &ctx, "") {
        return;
    }
    let c = compose(
        &ctx,
        "sempre",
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
