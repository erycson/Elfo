//! Degrau 7: imagem OCI (build e run) com o Compose de execução (volumes e limites).

#[allow(dead_code)]
mod common;
use common::{describe, fixture};
use std::fs;
use std::process::Command;

const LOADER: &str = env!("CARGO_BIN_EXE_loader");

fn pasta(nome: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("elfo-imagem-{nome}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

#[test]
fn build_e_run_com_volumes_env_e_workdir() {
    let tmp = pasta("run");
    let rootfs = tmp.join("rootfs");
    fs::create_dir_all(rootfs.join("bin")).unwrap();
    fs::create_dir_all(rootfs.join("etc")).unwrap();
    fs::create_dir_all(rootfs.join("srv")).unwrap();
    fs::copy(fixture("musl/imagem"), rootfs.join("bin/app")).unwrap();
    fs::write(rootfs.join("etc/config"), "modo=teste\n").unwrap();
    let dados = tmp.join("dados");
    let ro = tmp.join("ro");
    fs::create_dir_all(&ro).unwrap();
    fs::write(ro.join("entrada.txt"), "somente leitura").unwrap();
    // O Compose do build só descreve o programa; o de execução traz volumes e limites.
    let manifesto = tmp.join("build.yml");
    fs::write(
        &manifesto,
        "services:\n  app:\n    entrypoint: /bin/app\n    command: padrao\n    working_dir: /srv\n    \
         environment:\n      APP: minha\n    user: nonroot\n",
    )
    .unwrap();
    let execucao = tmp.join("run.yml");
    fs::write(
        &execucao,
        format!(
            "services:\n  app:\n    image: app.tar\n    mem_limit: 1g\n    pids_limit: 16\n    \
             volumes:\n      - '{}:/dados'\n      - '{}:/ro:ro'\n",
            dados.display(),
            ro.display()
        ),
    )
    .unwrap();
    let img = tmp.join("app.tar");

    let b = Command::new(LOADER)
        .args(["build"])
        .arg(&rootfs)
        .arg(&manifesto)
        .arg("-o")
        .arg(&img)
        .output()
        .unwrap();
    assert!(b.status.success(), "{}", describe(&b));

    // A imagem é um tar OCI: tem o layout e o índice.
    let nomes = String::from_utf8_lossy(&fs::read(&img).unwrap()).into_owned();
    assert!(
        nomes.contains("oci-layout")
            && nomes.contains("index.json")
            && nomes.contains("blobs/sha256/")
    );

    let r = Command::new(LOADER)
        .arg("run")
        .arg(&img)
        .arg("-f")
        .arg(&execucao)
        .arg("a b")
        .env("USERPROFILE", "C:/x")
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&r.stdout).into_owned();
    assert_eq!(r.status.code(), Some(7), "{}", describe(&r));
    assert!(
        String::from_utf8_lossy(&r.stderr).contains("aviso: user nonroot"),
        "{}",
        describe(&r)
    );
    for esperado in [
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
            out.contains(esperado),
            "falta {esperado:?}\n{}",
            describe(&r)
        );
    }
    // O volume gravou no host; a camada do rootfs não.
    assert_eq!(
        fs::read_to_string(dados.join("saida.txt")).unwrap(),
        "do convidado"
    );
    assert!(!rootfs.join("etc/escrito").exists());
    assert!(!ro.join("novo.txt").exists() && ro.join("entrada.txt").exists());

    // Sem argumentos extras vale o Cmd da imagem; a imagem vem do `image:` do Compose.
    let r = Command::new(LOADER)
        .arg("run")
        .arg("-f")
        .arg(&execucao)
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&r.stdout).contains("argc=2 [/bin/app] [padrao]"),
        "{}",
        describe(&r)
    );
    // O `command` do Compose troca o Cmd da imagem.
    let outro = tmp.join("outro.yml");
    fs::write(
        &outro,
        "services:\n  app:\n    image: app.tar\n    command: trocado\n",
    )
    .unwrap();
    let r = Command::new(LOADER)
        .arg("run")
        .arg("-f")
        .arg(&outro)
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
fn imagem_e_manifesto_invalidos_sao_recusados() {
    let tmp = pasta("erro");
    let lixo = tmp.join("lixo.tar");
    fs::write(&lixo, b"isso nao e uma imagem").unwrap();
    let r = Command::new(LOADER).arg("run").arg(&lixo).output().unwrap();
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
    let ruim = tmp.join("ruim.tar");
    fs::write(&ruim, &bytes).unwrap();
    let r = Command::new(LOADER).arg("run").arg(&ruim).output().unwrap();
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
fn busybox_dinamico_na_imagem_com_subprocesso() {
    let origem = fixture("alpine-dyn");
    if !origem.join("busybox").exists() {
        eprintln!("pulando: rode fixtures/alpine-dyn/fetch.ps1");
        return;
    }
    let tmp = pasta("bb");
    let rootfs = tmp.join("rootfs");
    fs::create_dir_all(rootfs.join("bin")).unwrap();
    fs::create_dir_all(rootfs.join("lib")).unwrap();
    fs::copy(origem.join("busybox"), rootfs.join("bin/busybox")).unwrap();
    fs::copy(
        origem.join("lib/ld-musl-x86_64.so.1"),
        rootfs.join("lib/ld-musl-x86_64.so.1"),
    )
    .unwrap();
    let dados = tmp.join("dados");
    let manifesto = tmp.join("m");
    fs::write(
        &manifesto,
        "services:\n  a:\n    entrypoint: /bin/busybox sh -c\n    command: [\"echo ola > /dados/a.txt; echo x > /tmp-camada; /bin/busybox cat /dados/a.txt\"]\n",
    )
    .unwrap();
    let execucao = tmp.join("run.yml");
    fs::write(
        &execucao,
        format!(
            "services:\n  a:\n    volumes:\n      - '{}:/dados'\n",
            dados.display()
        ),
    )
    .unwrap();
    let img = tmp.join("bb.tar");
    let b = Command::new(LOADER)
        .arg("build")
        .arg(&rootfs)
        .arg(&manifesto)
        .arg("-o")
        .arg(&img)
        .output()
        .unwrap();
    assert!(b.status.success(), "{}", describe(&b));
    let r = Command::new(LOADER)
        .arg("run")
        .arg(&img)
        .arg("-f")
        .arg(&execucao)
        .output()
        .unwrap();
    assert!(r.status.success(), "{}", describe(&r));
    assert_eq!(
        String::from_utf8_lossy(&r.stdout),
        "ola\n",
        "{}",
        describe(&r)
    );
    assert_eq!(fs::read_to_string(dados.join("a.txt")).unwrap(), "ola\n");
    assert!(!rootfs.join("tmp-camada").exists());
    let _ = fs::remove_dir_all(&tmp);
}
