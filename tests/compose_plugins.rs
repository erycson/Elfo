//! Compose `provider` services and `models`, with stand-ins for the host plugins.

mod common;
use common::{InTime, describe, fixture};
use std::path::Path;
use std::process::{Command, Stdio};

fn elfo(home: &Path, config: &Path, args: &[&str]) -> String {
    let o = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .args(args)
        .env("ELFO_HOME", home)
        .env("DOCKER_CONFIG", config)
        .stdin(Stdio::null())
        .output_in_time()
        .expect("run the loader");
    assert!(o.status.success(), "{args:?}: {}", describe(&o));
    String::from_utf8_lossy(&o.stdout).to_string()
}

#[test]
fn provider_services_and_models() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-plugins-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (home, ctx) = (root.join("home"), root.join("ctx"));
    let config = root.join("config");
    let plugins = config.join("cli-plugins");
    for dir in [&ctx, &plugins] {
        std::fs::create_dir_all(dir).expect("create the folder");
    }
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copy");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY busybox /bin/sh\n",
    )
    .expect("write");
    let write = |name: &str, lines: &[&str]| {
        std::fs::write(plugins.join(name), lines.join("\r\n")).expect("write the plugin");
    };
    write(
        "docker-fake.cmd",
        &[
            "@echo off",
            "if \"%~2\"==\"metadata\" exit /b 1",
            "echo %*>>\"%~dp0fake.log\"",
            "echo {\"type\":\"info\",\"message\":\"working\"}",
            "echo {\"type\":\"setenv\",\"message\":\"URL=tcp://db:5\"}",
        ],
    );
    write(
        "docker-model.cmd",
        &[
            "@echo off",
            "echo %*>>\"%~dp0model.log\"",
            "if \"%1\"==\"status\" echo {\"endpoint\":\"http://runner.test/v1/\"}",
            "if \"%1\"==\"inspect\" exit /b 1",
        ],
    );
    let file = root.join("compose.yaml");
    std::fs::write(
        &file,
        "services:
  db:
    provider:
      type: fake
      options:
        size: small
        tag: [a, b]
  app:
    image: bb:1
    command: [/bin/sh, -c, 'echo $$DB_URL $$LLM_URL $$LLM_MODEL $$AI']
    depends_on: [db]
    models:
      llm:
      other:
        model_var: AI
models:
  llm:
    model: ai/small
    context_size: 512
  other:
    model: ai/other
",
    )
    .expect("write");
    let run = |args: &[&str]| elfo(&home, &config, args);
    run(&["build", "-t", "bb:1", ctx.to_str().expect("utf8")]);
    let file = file.to_str().expect("utf8");
    let compose = |args: &[&str]| {
        let mut all = vec!["compose", "-p", "plug", "-f", file];
        all.extend_from_slice(args);
        run(&all)
    };
    assert_eq!(compose(&["config", "--models"]), "ai/small\nai/other\n");
    let shown = compose(&["config"]);
    assert!(
        shown.contains("provider") && shown.contains("context_size: 512"),
        "{shown}"
    );
    let out = compose(&["up"]);
    assert!(
        out.contains("tcp://db:5 http://runner.test/v1/ ai/small ai/other"),
        "{out}"
    );
    compose(&["down"]);
    let log = |name: &str| std::fs::read_to_string(plugins.join(name)).expect("the log");
    let fake = log("fake.log");
    for wanted in ["compose", "plug", "up", "down", "small", "db"] {
        assert!(fake.contains(wanted), "{wanted}: {fake}");
    }
    let model = log("model.log");
    for wanted in ["pull ai/small", "configure", "512", "status --json"] {
        assert!(model.contains(wanted), "{wanted}: {model}");
    }
    let _ = std::fs::remove_dir_all(&root);
}
