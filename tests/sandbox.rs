//! Modo sandbox (degrau 5): Job Object com `ELFO_SANDBOX=1`; AppContainer por padrão em `run`. Usa o busybox dinâmico; se ele não existir, o teste pula.

mod common;
use common::{describe, fixture, run_loader};
use std::path::PathBuf;

fn busybox() -> Option<PathBuf> {
    let p = fixture("alpine-dyn/busybox");
    if p.exists() {
        Some(p)
    } else {
        eprintln!("pulando: rode fixtures/alpine-dyn/fetch.ps1 para baixar o busybox");
        None
    }
}

#[test]
fn job_object_roda_o_convidado_e_devolve_saida() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["echo", "ola-job"], &[("ELFO_SANDBOX", "1")]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "ola-job\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn job_object_propaga_codigo_de_saida() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["sh", "-c", "exit 7"], &[("ELFO_SANDBOX", "1")]);
    assert_eq!(out.status.code(), Some(7), "{}", describe(&out));
}

#[test]
fn run_de_imagem_usa_appcontainer_por_padrao() {
    let bb = fixture("alpine/busybox");
    if !bb.exists() {
        eprintln!("pulando: rode fixtures/alpine/fetch.ps1");
        return;
    }
    let tmp = std::env::temp_dir().join(format!("elfo-ac-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("rootfs/bin")).unwrap();
    std::fs::copy(&bb, tmp.join("rootfs/bin/busybox")).unwrap();
    std::fs::write(
        tmp.join("build.yml"),
        "services:
  app:
    entrypoint: /bin/busybox
",
    )
    .unwrap();
    let loader = env!("CARGO_BIN_EXE_loader");
    let b = std::process::Command::new(loader)
        .arg("build")
        .arg(tmp.join("rootfs"))
        .arg(tmp.join("build.yml"))
        .arg("-o")
        .arg(tmp.join("app.tar"))
        .output()
        .unwrap();
    assert!(b.status.success(), "{}", describe(&b));
    std::fs::write(
        tmp.join("run.yml"),
        "services:
  app:
    image: app.tar
",
    )
    .unwrap();
    // O filho roda a cópia do loader na pasta do perfil, o sinal de que está no AppContainer.
    let r = std::process::Command::new(loader)
        .args(["run", "-f"])
        .arg(tmp.join("run.yml"))
        .args(["sh", "-c", "echo ola-ac; exit 3"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&r.stdout),
        "ola-ac
",
        "{}",
        describe(&r)
    );
    assert_eq!(r.status.code(), Some(3), "{}", describe(&r));
    // `ELFO_SANDBOX=0` desliga o isolamento e o resultado é o mesmo.
    let r = std::process::Command::new(loader)
        .env("ELFO_SANDBOX", "0")
        .args(["run", "-f"])
        .arg(tmp.join("run.yml"))
        .args(["sh", "-c", "echo ola-ac; exit 3"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&r.stdout),
        "ola-ac
",
        "{}",
        describe(&r)
    );
    assert_eq!(r.status.code(), Some(3), "{}", describe(&r));
    let _ = std::fs::remove_dir_all(&tmp);
}

/// Servidor e cliente TCP dentro do AppContainer (loopback do próprio contêiner).
#[test]
fn rede_dentro_do_appcontainer() {
    let bb = fixture("alpine/busybox");
    if !bb.exists() {
        eprintln!("pulando: rode fixtures/alpine/fetch.ps1");
        return;
    }
    let tmp = std::env::temp_dir().join(format!("elfo-ac-rede-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("rootfs/bin")).unwrap();
    std::fs::copy(&bb, tmp.join("rootfs/bin/busybox")).unwrap();
    std::fs::write(
        tmp.join("build.yml"),
        "services:
  app:
    entrypoint: /bin/busybox
",
    )
    .unwrap();
    std::fs::write(
        tmp.join("run.yml"),
        "services:
  app:
    image: app.tar
",
    )
    .unwrap();
    let loader = env!("CARGO_BIN_EXE_loader");
    let b = std::process::Command::new(loader)
        .arg("build")
        .arg(tmp.join("rootfs"))
        .arg(tmp.join("build.yml"))
        .arg("-o")
        .arg(tmp.join("app.tar"))
        .output()
        .unwrap();
    assert!(b.status.success(), "{}", describe(&b));
    let r = std::process::Command::new(loader)
        .args(["run", "-f"])
        .arg(tmp.join("run.yml"))
        .args([
            "sh",
            "-c",
            "B=/bin/busybox; ($B echo servidor-ok | $B nc -l -p 18433 -w 5 >/dev/null &); $B sleep 1; $B nc -w 3 127.0.0.1 18433",
        ])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&r.stdout),
        "servidor-ok
",
        "{}",
        describe(&r)
    );
    let _ = std::fs::remove_dir_all(&tmp);
}
