//! Portas publicadas, vários contêineres na mesma porta e modos de rede.

mod common;
use common::{describe, fixture};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn pasta(nome: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("elfo-{nome}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("criar a pasta");
    p
}

/// Imagem com o busybox como entrypoint, na loja `casa`.
fn imagem(casa: &Path, ctx: &Path) -> bool {
    let busybox = fixture("alpine/busybox");
    if !busybox.is_file() {
        return false;
    }
    std::fs::copy(&busybox, ctx.join("busybox")).expect("copiar");
    std::fs::write(
        ctx.join("Dockerfile"),
        "FROM scratch\nCOPY busybox /bin/busybox\nENTRYPOINT [\"/bin/busybox\"]\n",
    )
    .expect("escrever");
    let o = elfo(
        casa,
        &[],
        &["build", "-t", "bb", ctx.to_str().expect("utf8")],
    );
    assert!(o.status.success(), "{}", describe(&o));
    true
}

fn elfo(casa: &Path, env: &[(&str, &str)], args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_loader"))
        .args(args)
        .env("ELFO_HOME", casa)
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .output()
        .expect("executar o loader")
}

fn compose(ctx: &Path, extra: &str) -> String {
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    static N: AtomicU32 = AtomicU32::new(0);
    let f = ctx.join(format!("compose{}.yml", N.fetch_add(1, Relaxed)));
    std::fs::write(&f, format!("services:\n  a:\n    image: bb\n{extra}")).expect("escrever");
    f.to_str().expect("utf8").to_string()
}

const SERVIDOR: &str = "B=/bin/busybox; ($B echo $MSG | $B nc -l -p 80 -w 8 >/dev/null &); $B sleep 1; $B nc -w 3 127.0.0.1 80";

#[test]
fn dois_conteineres_escutam_na_mesma_porta() {
    let casa = pasta("casa-portas");
    let ctx = pasta("ctx-portas");
    if !imagem(&casa, &ctx) {
        return;
    }
    let f = |msg: &str| {
        let c = compose(&ctx, &format!("    environment:\n      MSG: {msg}\n"));
        let casa = casa.clone();
        std::thread::spawn(move || elfo(&casa, &[], &["run", "-f", &c, "sh", "-c", SERVIDOR]))
    };
    let (a, b) = (f("um"), f("dois"));
    let (a, b) = (a.join().expect("a"), b.join().expect("b"));
    assert_eq!(
        String::from_utf8_lossy(&a.stdout),
        "um\n",
        "{}",
        describe(&a)
    );
    assert_eq!(
        String::from_utf8_lossy(&b.stdout),
        "dois\n",
        "{}",
        describe(&b)
    );
    for p in [casa, ctx] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn porta_publicada_chega_do_host() {
    let casa = pasta("casa-pub");
    let ctx = pasta("ctx-pub");
    if !imagem(&casa, &ctx) {
        return;
    }
    let c = compose(&ctx, "    ports:\n      - \"18480:80\"\n");
    let mut filho = Command::new(env!("CARGO_BIN_EXE_loader"))
        .args([
            "run",
            "-f",
            &c,
            "sh",
            "-c",
            "/bin/busybox echo publicada | /bin/busybox nc -l -p 80 -w 10",
        ])
        .env("ELFO_HOME", &casa)
        .env("ELFO_SANDBOX", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .expect("executar");
    let fim = Instant::now() + Duration::from_secs(8);
    let mut texto = String::new();
    while Instant::now() < fim {
        if let Ok(mut s) = TcpStream::connect(("127.0.0.1", 18480)) {
            let _ = s.write_all(b"x");
            let _ = s.read_to_string(&mut texto);
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = filho.kill();
    let _ = filho.wait();
    assert_eq!(texto, "publicada\n");
    for p in [casa, ctx] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn rede_none_nao_sai_do_conteiner() {
    let casa = pasta("casa-none");
    let ctx = pasta("ctx-none");
    if !imagem(&casa, &ctx) {
        return;
    }
    // Um servidor local do host: o contêiner sem rede não chega nele.
    let l = std::net::TcpListener::bind("127.0.0.1:0").expect("escutar");
    let porta = l.local_addr().expect("endereco").port();
    let cmd = format!("/bin/busybox nc -w 2 127.0.0.1 {porta}");
    let c = compose(&ctx, "    network_mode: none\n");
    let o = elfo(&casa, &[], &["run", "-f", &c, "sh", "-c", &cmd]);
    assert!(!o.status.success(), "{}", describe(&o));
    for p in [casa, ctx] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn rede_none_ainda_fala_consigo_mesmo() {
    let casa = pasta("casa-none2");
    let ctx = pasta("ctx-none2");
    if !imagem(&casa, &ctx) {
        return;
    }
    let c = compose(
        &ctx,
        "    network_mode: none\n    environment:\n      MSG: eco\n",
    );
    let o = elfo(&casa, &[], &["run", "-f", &c, "sh", "-c", SERVIDOR]);
    assert_eq!(
        String::from_utf8_lossy(&o.stdout),
        "eco\n",
        "{}",
        describe(&o)
    );
    for p in [casa, ctx] {
        let _ = std::fs::remove_dir_all(p);
    }
}

#[test]
fn rede_fechada_recusa_destino_externo_na_hora() {
    let casa = pasta("casa-fechada");
    let ctx = pasta("ctx-fechada");
    if !imagem(&casa, &ctx) {
        return;
    }
    let interna = "networks:\n  dentro:\n    internal: true\nservices:\n  a:\n    image: bb\n    networks: [dentro]\n";
    let f = ctx.join("interna.yml");
    std::fs::write(&f, interna).expect("escrever");
    let f = f.to_str().expect("utf8").to_string();
    let none = compose(&ctx, "    network_mode: none\n");
    for c in [f, none] {
        let t = Instant::now();
        let o = elfo(
            &casa,
            &[],
            &[
                "run",
                "-f",
                &c,
                "sh",
                "-c",
                "/bin/busybox nc -w 5 192.0.2.1 80",
            ],
        );
        assert!(!o.status.success(), "{}", describe(&o));
        assert!(
            t.elapsed() < Duration::from_secs(4),
            "demorou: {}",
            describe(&o)
        );
    }
    for p in [casa, ctx] {
        let _ = std::fs::remove_dir_all(p);
    }
}
