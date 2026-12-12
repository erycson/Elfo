//! Loja local de imagens, `load`, volume nomeado e `build` de Dockerfile.

mod common;
use common::{describe, fixture};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn elfo(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_loader"))
        .args(args)
        .env("ELFO_HOME", home)
        .output()
        .expect("executar o loader")
}

fn folder(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("elfo-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("criar a pasta");
    p
}

fn text(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn dockerfile_scratch_load_and_run_by_name() {
    let home = folder("casa");
    let ctx = folder("ctx");
    std::fs::copy(fixture("musl/hello"), ctx.join("hello")).expect("copiar");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY hello /bin/hello\nENTRYPOINT [\"/bin/hello\"]\n",
    )
    .expect("escrever");
    let tar = ctx.join("saida.tar");
    let o = elfo(
        &home,
        &[
            "build",
            "-t",
            "ola:1",
            "-o",
            tar.to_str().expect("utf8"),
            ctx.to_str().expect("utf8"),
        ],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let o = elfo(&home, &["run", "ola:1"]);
    assert_eq!(text(&o), "Hello from musl static!\n", "{}", describe(&o));
    // Outra loja: o tar vira imagem com `load -t`.
    let other = folder("outra");
    let o = elfo(
        &other,
        &["load", tar.to_str().expect("utf8"), "-t", "copia"],
    );
    assert!(o.status.success(), "{}", describe(&o));
    assert_eq!(text(&elfo(&other, &["images"])), "copia:latest\n");
    let o = elfo(&other, &["run", "copia"]);
    assert_eq!(text(&o), "Hello from musl static!\n", "{}", describe(&o));
    for p in [home, ctx, other] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn dockerfile_with_run_and_stages() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let home = folder("casa-run");
    let ctx = folder("ctx-run");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copiar");
    std::fs::write(
        ctx.join("msg.txt"),
        "do contexto
",
    )
    .expect("escrever");
    std::fs::write(ctx.join("lixo.log"), "x").expect("escrever");
    std::fs::write(ctx.join(".dockerignore"), "*.log\n").expect("escrever");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch AS base\nCOPY busybox /bin/busybox\nRUN [\"/bin/busybox\", \"mkdir\", \"-p\", \"/bin\"]\n\
         ARG QUEM=mundo\nENV QUEM=$QUEM\nCOPY msg.txt /msg.txt\n\
         RUN [\"/bin/busybox\", \"sh\", \"-c\", \"/bin/busybox cp /msg.txt /copia.txt && /bin/busybox echo $QUEM >> /copia.txt\"]\n\
         FROM scratch\nCOPY --from=base /bin/busybox /bin/busybox\nCOPY --from=base /copia.txt /copia.txt\n\
         ENTRYPOINT [\"/bin/busybox\"]\nCMD [\"cat\", \"/copia.txt\"]\n",
    )
    .expect("escrever");
    let o = elfo(
        &home,
        &[
            "build",
            "-t",
            "rodada",
            "--build-arg",
            "QUEM=Elfo",
            ctx.to_str().expect("utf8"),
        ],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let o = elfo(&home, &["run", "rodada"]);
    assert_eq!(text(&o), "do contexto\nElfo\n", "{}", describe(&o));
    // O .dockerignore vale: copiar o arquivo ignorado falha.
    std::fs::write(ctx.join("Dockerfile"), "FROM scratch\nCOPY lixo.log /x\n").expect("escrever");
    let o = elfo(
        &home,
        &["build", "-t", "falha", ctx.to_str().expect("utf8")],
    );
    assert!(!o.status.success());
    for p in [home, ctx] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn named_volume_persists_across_runs() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let home = folder("casa-vol");
    let ctx = folder("ctx-vol");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copiar");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("escrever");
    let o = elfo(&home, &["build", "-t", "bb", ctx.to_str().expect("utf8")]);
    assert!(o.status.success(), "{}", describe(&o));
    let compose = ctx.join("compose.yml");
    std::fs::write(
        &compose,
        "services:\n  a:\n    image: bb\n    volumes:\n      - dados:/dados\nvolumes:\n  dados:\n",
    )
    .expect("escrever");
    let c = compose.to_str().expect("utf8");
    let o = elfo(
        &home,
        &["run", "-f", c, "sh", "-c", "echo guardado > /dados/x.txt"],
    );
    assert!(o.status.success(), "{}", describe(&o));
    let o = elfo(&home, &["run", "-f", c, "cat", "/dados/x.txt"]);
    assert_eq!(text(&o), "guardado\n", "{}", describe(&o));
    assert!(home.join("volumes/dados/x.txt").is_file());
    for p in [home, ctx] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn dockerfile_user_hits_permission_barrier() {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return;
    }
    let home = folder("casa-user");
    let ctx = folder("ctx-user");
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copiar");
    std::fs::write(
        ctx.join("passwd"),
        "root:x:0:0::/root:/bin/sh\napp:x:1000:1000::/home/app:/bin/sh\n",
    )
    .expect("escrever");
    std::fs::write(ctx.join("group"), "root:x:0:\napp:x:1000:\n").expect("escrever");
    std::fs::write(ctx.join("segredo"), "so do root\n").expect("escrever");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nCOPY passwd /etc/passwd\nCOPY group /etc/group\n\
         COPY segredo /segredo\nRUN [\"/bin/busybox\", \"chmod\", \"600\", \"/segredo\"]\n\
         RUN [\"/bin/busybox\", \"mkdir\", \"-m\", \"755\", \"/dados\"]\n\
         RUN [\"/bin/busybox\", \"mkdir\", \"-m\", \"1777\", \"/tmp\"]\n\
         USER app\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("escrever");
    let c = ctx.to_str().expect("utf8");
    let o = elfo(&home, &["build", "-t", "usr", c]);
    assert!(o.status.success(), "{}", describe(&o));
    let o = elfo(&home, &["run", "usr", "id", "-u"]);
    assert_eq!(text(&o), "1000\n", "{}", describe(&o));
    let o = elfo(&home, &["run", "usr", "id", "-g"]);
    assert_eq!(text(&o), "1000\n", "{}", describe(&o));
    let o = elfo(&home, &["run", "usr", "cat", "/segredo"]);
    assert!(!o.status.success(), "{}", describe(&o));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("ermission denied"),
        "{}",
        describe(&o)
    );
    let o = elfo(&home, &["run", "usr", "touch", "/dados/x"]);
    assert!(!o.status.success(), "{}", describe(&o));
    let o = elfo(
        &home,
        &[
            "run",
            "usr",
            "sh",
            "-c",
            "/bin/busybox touch /tmp/x && /bin/busybox ls -n /tmp/x",
        ],
    );
    assert!(text(&o).contains("1000"), "{}", describe(&o));
    for p in [home, ctx] {
        let _ = std::fs::remove_dir_all(p);
    }
}
