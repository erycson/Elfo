//! Degrau 7: imagem OCI (build e run) com o Compose de execução (volumes e limites).

#[allow(dead_code)]
mod common;
use common::{describe, fixture};
use std::fs;
use std::process::Command;

const LOADER: &str = env!("CARGO_BIN_EXE_loader");

fn folder(name: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("elfo-imagem-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

#[test]
fn build_and_run_with_volumes_env_and_workdir() {
    let tmp = folder("run");
    let rootfs = tmp.join("rootfs");
    fs::create_dir_all(rootfs.join("bin")).unwrap();
    fs::create_dir_all(rootfs.join("etc")).unwrap();
    fs::create_dir_all(rootfs.join("srv")).unwrap();
    fs::copy(fixture("musl/image"), rootfs.join("bin/app")).unwrap();
    fs::write(rootfs.join("etc/config"), "modo=teste\n").unwrap();
    let data = tmp.join("dados");
    let ro = tmp.join("ro");
    fs::create_dir_all(&ro).unwrap();
    fs::write(ro.join("entrada.txt"), "somente leitura").unwrap();
    // O Compose do build só descreve o programa; o de execução traz volumes e limites.
    let manifest = tmp.join("build.yml");
    fs::write(
        &manifest,
        "services:\n  app:\n    entrypoint: /bin/app\n    command: padrao\n    working_dir: /srv\n    \
         environment:\n      APP: minha\n",
    )
    .unwrap();
    let execution = tmp.join("run.yml");
    fs::write(
        &execution,
        format!(
            "services:\n  app:\n    image: app.tar\n    mem_limit: 1g\n    pids_limit: 16\n    \
             volumes:\n      - '{}:/dados'\n      - '{}:/ro:ro'\n",
            data.display(),
            ro.display()
        ),
    )
    .unwrap();
    let img = tmp.join("app.tar");

    let b = Command::new(LOADER)
        .args(["build"])
        .arg(&rootfs)
        .arg(&manifest)
        .arg("-o")
        .arg(&img)
        .output()
        .unwrap();
    assert!(b.status.success(), "{}", describe(&b));

    // A imagem é um tar OCI: tem o layout e o índice.
    let names = String::from_utf8_lossy(&fs::read(&img).unwrap()).into_owned();
    assert!(
        names.contains("oci-layout")
            && names.contains("index.json")
            && names.contains("blobs/sha256/")
    );

    let r = Command::new(LOADER)
        .arg("run")
        .arg(&img)
        .arg("-f")
        .arg(&execution)
        .arg("a b")
        .env("USERPROFILE", "C:/x")
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&r.stdout).into_owned();
    assert_eq!(r.status.code(), Some(7), "{}", describe(&r));
    for expected in [
        "argc=2 [/bin/app] [a b]\n",
        "cwd=/srv\n",
        "APP=minha\n",
        "HOSTPATH=limpo\n",
        "config=modo=teste\n",
        "rootfs_escreve=ok\n",
        "volume_escreve=ok\n",
        "ro_le=somente leitura\n",
        "ro_escreve=Read-only file system\n",
        "ro_mkdir=Read-only file system\n",
        "ro_unlink=Read-only file system\n",
    ] {
        assert!(
            out.contains(expected),
            "falta {expected:?}\n{}",
            describe(&r)
        );
    }
    // O volume gravou no host; a camada do rootfs não.
    assert_eq!(
        fs::read_to_string(data.join("saida.txt")).unwrap(),
        "do convidado"
    );
    assert!(!rootfs.join("etc/escrito").exists());
    assert!(!ro.join("novo.txt").exists() && ro.join("entrada.txt").exists());

    // Sem argumentos extras vale o Cmd da imagem; a imagem vem do `image:` do Compose.
    let r = Command::new(LOADER)
        .arg("run")
        .arg("-f")
        .arg(&execution)
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&r.stdout).contains("argc=2 [/bin/app] [padrao]"),
        "{}",
        describe(&r)
    );
    // O `command` do Compose troca o Cmd da imagem.
    let other = tmp.join("outro.yml");
    fs::write(
        &other,
        "services:\n  app:\n    image: app.tar\n    command: trocado\n",
    )
    .unwrap();
    let r = Command::new(LOADER)
        .arg("run")
        .arg("-f")
        .arg(&other)
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&r.stdout).contains("argc=2 [/bin/app] [trocado]"),
        "{}",
        describe(&r)
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn invalid_image_and_manifest_are_rejected() {
    let tmp = folder("erro");
    let garbage = tmp.join("lixo.tar");
    fs::write(&garbage, b"isso nao e uma imagem").unwrap();
    let r = Command::new(LOADER)
        .arg("run")
        .arg(&garbage)
        .output()
        .unwrap();
    assert_eq!(r.status.code(), Some(1), "{}", describe(&r));
    assert!(String::from_utf8_lossy(&r.stderr).contains("nao e uma imagem"));

    let rootfs = tmp.join("rootfs");
    fs::create_dir_all(&rootfs).unwrap();
    let man = tmp.join("m");
    fs::write(&man, "services:\n  a:\n    command: /bin/x\n    bogus: 1\n").unwrap();
    let b = Command::new(LOADER)
        .arg("build")
        .arg(&rootfs)
        .arg(&man)
        .arg("-o")
        .arg(tmp.join("x.tar"))
        .output()
        .unwrap();
    assert_eq!(b.status.code(), Some(1), "{}", describe(&b));
    assert!(String::from_utf8_lossy(&b.stderr).contains("bogus"));

    // Um byte trocado dentro da camada quebra o digest.
    fs::write(rootfs.join("dado"), "conteudo-conferido").unwrap();
    let ok = tmp.join("ok.tar");
    fs::write(&man, "services:\n  a:\n    command: /bin/x\n").unwrap();
    let b = Command::new(LOADER)
        .arg("build")
        .arg(&rootfs)
        .arg(&man)
        .arg("-o")
        .arg(&ok)
        .output()
        .unwrap();
    assert!(b.status.success(), "{}", describe(&b));
    let mut bytes = fs::read(&ok).unwrap();
    let pos = bytes
        .windows(18)
        .position(|w| w == b"conteudo-conferido")
        .unwrap();
    bytes[pos] ^= 1;
    let bad = tmp.join("ruim.tar");
    fs::write(&bad, &bytes).unwrap();
    let r = Command::new(LOADER).arg("run").arg(&bad).output().unwrap();
    assert_eq!(r.status.code(), Some(1), "{}", describe(&r));
    assert!(
        String::from_utf8_lossy(&r.stderr).contains("digest"),
        "{}",
        describe(&r)
    );
    let _ = fs::remove_dir_all(&tmp);
}

/// Busybox dinâmico dentro da imagem: o interpretador (ld-musl) sai da camada em RAM, e o
/// shell cria subprocessos que herdam a camada e o volume.
#[test]
fn dynamic_busybox_in_image_with_subprocess() {
    let origin = fixture("alpine-dyn");
    if !origin.join("busybox").exists() {
        eprintln!("pulando: rode fixtures/alpine-dyn/fetch.ps1");
        return;
    }
    let tmp = folder("bb");
    let rootfs = tmp.join("rootfs");
    fs::create_dir_all(rootfs.join("bin")).unwrap();
    fs::create_dir_all(rootfs.join("lib")).unwrap();
    fs::copy(origin.join("busybox"), rootfs.join("bin/busybox")).unwrap();
    fs::copy(
        origin.join("lib/ld-musl-x86_64.so.1"),
        rootfs.join("lib/ld-musl-x86_64.so.1"),
    )
    .unwrap();
    let data = tmp.join("dados");
    let manifest = tmp.join("m");
    fs::write(
        &manifest,
        "services:\n  a:\n    entrypoint: /bin/busybox sh -c\n    command: [\"echo ola > /dados/a.txt; echo x > /tmp-camada; /bin/busybox cat /dados/a.txt\"]\n",
    )
    .unwrap();
    let execution = tmp.join("run.yml");
    fs::write(
        &execution,
        format!(
            "services:\n  a:\n    volumes:\n      - '{}:/dados'\n",
            data.display()
        ),
    )
    .unwrap();
    let img = tmp.join("bb.tar");
    let b = Command::new(LOADER)
        .arg("build")
        .arg(&rootfs)
        .arg(&manifest)
        .arg("-o")
        .arg(&img)
        .output()
        .unwrap();
    assert!(b.status.success(), "{}", describe(&b));
    let r = Command::new(LOADER)
        .arg("run")
        .arg(&img)
        .arg("-f")
        .arg(&execution)
        .output()
        .unwrap();
    assert!(r.status.success(), "{}", describe(&r));
    assert_eq!(
        String::from_utf8_lossy(&r.stdout),
        "ola\n",
        "{}",
        describe(&r)
    );
    assert_eq!(fs::read_to_string(data.join("a.txt")).unwrap(), "ola\n");
    assert!(!rootfs.join("tmp-camada").exists());
    let _ = fs::remove_dir_all(&tmp);
}
