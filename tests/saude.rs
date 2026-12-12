//! HEALTHCHECK (Compose e Dockerfile) e política de reinício.

mod common;
use common::{describe, fixture};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn pasta(nome: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("elfo-{nome}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("criar a pasta");
    p
}

/// Constrói a imagem `bb` com o busybox, mais as linhas extras no Dockerfile.
fn imagem(casa: &Path, ctx: &Path, extra: &str) -> bool {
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
    let o = elfo(casa, &["build", "-t", "bb", ctx.to_str().expect("utf8")]);
    assert!(o.status.success(), "{}", describe(&o));
    true
}

fn elfo(casa: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_loader"))
        .args(args)
        .env("ELFO_HOME", casa)
        .stdin(Stdio::null())
        .output()
        .expect("executar o loader")
}

fn compose(ctx: &Path, nome: &str, corpo: &str) -> String {
    let f = ctx.join(format!("{nome}.yml"));
    std::fs::write(&f, format!("services:\n  a:\n    image: bb\n{corpo}")).expect("escrever");
    f.to_str().expect("utf8").to_string()
}

fn roda(casa: &Path, c: &str) -> (Output, Duration) {
    let t = Instant::now();
    let o = elfo(casa, &["run", "-f", c]);
    (o, t.elapsed())
}

fn limpa(ps: &[&Path]) {
    for p in ps {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn healthcheck_do_compose_derruba_o_conteiner() {
    let (casa, ctx) = (pasta("casa-saude1"), pasta("ctx-saude1"));
    if !imagem(&casa, &ctx, "") {
        return;
    }
    let c = compose(
        &ctx,
        "ruim",
        "    command: [\"sleep\", \"60\"]\n    restart: \"on-failure:0\"\n    healthcheck:\n      test: [\"CMD\", \"/bin/busybox\", \"false\"]\n      interval: 1s\n      timeout: 5s\n      retries: 2\n",
    );
    let (o, t) = roda(&casa, &c);
    assert_eq!(o.status.code(), Some(137), "{}", describe(&o));
    assert!(
        t < Duration::from_secs(20),
        "demorou {t:?}: {}",
        describe(&o)
    );
    limpa(&[&casa, &ctx]);
}

#[test]
fn healthcheck_saudavel_deixa_o_conteiner_viver() {
    let (casa, ctx) = (pasta("casa-saude2"), pasta("ctx-saude2"));
    if !imagem(&casa, &ctx, "") {
        return;
    }
    let c = compose(
        &ctx,
        "bom",
        "    command: [\"sh\", \"-c\", \"/bin/busybox sleep 4; echo terminou\"]\n    healthcheck:\n      test: [\"CMD\", \"/bin/busybox\", \"true\"]\n      interval: 1s\n      retries: 1\n",
    );
    let (o, _) = roda(&casa, &c);
    assert!(o.status.success(), "{}", describe(&o));
    assert!(String::from_utf8_lossy(&o.stdout).contains("terminou"));
    limpa(&[&casa, &ctx]);
}

#[test]
fn healthcheck_ve_o_mesmo_conteiner() {
    // O teste enxerga o arquivo que o programa cria na RAM do contêiner.
    let (casa, ctx) = (pasta("casa-saude3"), pasta("ctx-saude3"));
    if !imagem(&casa, &ctx, "") {
        return;
    }
    let c = compose(
        &ctx,
        "mesmo",
        "    command: [\"sh\", \"-c\", \"echo ok > /tmp/pronto; /bin/busybox sleep 4; echo fim\"]\n    tmpfs: /tmp\n    healthcheck:\n      test: [\"CMD\", \"/bin/busybox\", \"cat\", \"/tmp/pronto\"]\n      interval: 1s\n      retries: 1\n",
    );
    let (o, _) = roda(&casa, &c);
    assert!(o.status.success(), "{}", describe(&o));
    limpa(&[&casa, &ctx]);
}

#[test]
fn healthcheck_do_dockerfile_vale_e_o_compose_desliga() {
    let (casa, ctx) = (pasta("casa-saude4"), pasta("ctx-saude4"));
    if !imagem(
        &casa,
        &ctx,
        "HEALTHCHECK --interval=1s --retries=1 CMD [\"/bin/busybox\", \"false\"]\n",
    ) {
        return;
    }
    let ruim = compose(
        &ctx,
        "d1",
        "    command: [\"sleep\", \"60\"]\n    restart: \"on-failure:0\"\n",
    );
    let (o, t) = roda(&casa, &ruim);
    assert_eq!(o.status.code(), Some(137), "{}", describe(&o));
    assert!(t < Duration::from_secs(20), "demorou {t:?}");
    let off = compose(
        &ctx,
        "d2",
        "    command: [\"sleep\", \"4\"]\n    healthcheck:\n      disable: true\n",
    );
    let (o, _) = roda(&casa, &off);
    assert!(o.status.success(), "{}", describe(&o));
    limpa(&[&casa, &ctx]);
}

#[test]
fn unhealthy_reinicia_pela_politica_restart() {
    let (casa, ctx) = (pasta("casa-saude5"), pasta("ctx-saude5"));
    if !imagem(&casa, &ctx, "") {
        return;
    }
    let dados = ctx.join("dados");
    std::fs::create_dir_all(&dados).expect("pasta");
    let c = compose(
        &ctx,
        "reinicia",
        &format!(
            "    command: [\"sh\", \"-c\", \"echo x >> /d/log; /bin/busybox sleep 60\"]\n    restart: \"on-failure:1\"\n    volumes:\n      - \"{}:/d\"\n    healthcheck:\n      test: [\"CMD\", \"/bin/busybox\", \"false\"]\n      interval: 1s\n      retries: 1\n",
            dados.to_str().expect("utf8").replace(char::from(92), "/")
        ),
    );
    let (o, t) = roda(&casa, &c);
    assert_eq!(o.status.code(), Some(137), "{}", describe(&o));
    assert!(t < Duration::from_secs(40), "demorou {t:?}");
    let log = std::fs::read_to_string(dados.join("log")).expect("log");
    assert_eq!(log.lines().count(), 2, "{log:?}\n{}", describe(&o));
    limpa(&[&casa, &ctx]);
}

fn spawn(casa: &Path, args: &[&str]) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_loader"))
        .args(args)
        .env("ELFO_HOME", casa)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn")
}

/// The id of the only container `ps` lists, with the whole listing.
fn wait_ps(casa: &Path, want: &str) -> Option<(String, String)> {
    for _ in 0..60 {
        let o = elfo(casa, &["ps"]);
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
    let (casa, ctx) = (pasta("casa-saude6"), pasta("ctx-saude6"));
    if !imagem(&casa, &ctx, "") {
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
    let mut filho = spawn(&casa, &["run", "-f", &c]);
    let (id, text) = wait_ps(&casa, "(unhealthy)").expect("never became unhealthy");
    assert!(text.contains("bb"), "{text}");
    // Docker does not kill it: still running a moment later.
    std::thread::sleep(Duration::from_secs(2));
    assert!(filho.try_wait().expect("wait").is_none());
    let i = elfo(&casa, &["inspect", &id]);
    assert!(String::from_utf8_lossy(&i.stdout).contains("health=unhealthy"));
    assert!(elfo(&casa, &["stop", &id]).status.success());
    assert!(filho.wait().is_ok());
    assert!(!String::from_utf8_lossy(&elfo(&casa, &["ps"]).stdout).contains("bb"));
    limpa(&[&casa, &ctx]);
}

#[test]
fn stop_is_not_undone_by_the_restart_policy() {
    let (casa, ctx) = (pasta("casa-saude7"), pasta("ctx-saude7"));
    if !imagem(&casa, &ctx, "") {
        return;
    }
    let c = compose(
        &ctx,
        "sempre",
        "    command: [\"sleep\", \"60\"]
    restart: always
",
    );
    let mut filho = spawn(&casa, &["run", "-f", &c]);
    let (id, _) = wait_ps(&casa, "Up").expect("never listed");
    assert!(elfo(&casa, &["stop", &id]).status.success());
    let t = Instant::now();
    while filho.try_wait().expect("wait").is_none() {
        assert!(
            t.elapsed() < Duration::from_secs(20),
            "supervisor did not leave"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    limpa(&[&casa, &ctx]);
}
