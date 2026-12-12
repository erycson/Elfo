//! Sockets: socketpair, TCP, UDP e AF_UNIX, com fork.

mod common;
use common::{describe, fixture, run_loader};

fn rede(nome: &str, extra: &[(&str, &str)]) {
    // Raiz própria: o AF_UNIX cria nós em /tmp.
    let raiz = std::env::temp_dir().join(format!("elfo-{nome}-{}", std::process::id()));
    std::fs::create_dir_all(raiz.join("tmp")).expect("criar a raiz");
    let programa = raiz.join("rede");
    std::fs::copy(fixture("musl/rede"), &programa).expect("copiar o programa");
    let mut env = vec![("ELFO_ROOT", raiz.to_str().expect("caminho em UTF-8"))];
    env.extend_from_slice(extra);
    let out = run_loader(&programa, &[], &env);
    std::fs::remove_dir_all(&raiz).expect("limpar a raiz");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "rede: tudo certo\n",
        "{}",
        describe(&out)
    );
}

#[test]
fn com_trampolins() {
    rede("rede-tramp", &[]);
}

#[test]
fn sem_trampolins() {
    rede("rede-veh", &[("ELFO_NO_TRAMP", "1")]);
}

#[test]
fn com_tmpfs_em_ram() {
    rede("rede-ram", &[("ELFO_TMPFS", "/tmp")]);
}

/// Ida e volta TCP no loopback entre duas threads (medição do degrau 13). O teste só confere
/// que o laço termina e fica dentro de um teto folgado; os números estão em `git show ea5afb4:DEGRAUS.md`.
#[test]
fn pingpong_tcp_dentro_do_teto() {
    let out = run_loader(&fixture("musl/pingpong"), &[], &[]);
    let texto = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "{}", describe(&out));
    let us: f64 = texto
        .split(", ")
        .nth(1)
        .and_then(|s| s.split(' ').next())
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("saida inesperada: {texto}"));
    assert!(us < 200.0, "ida e volta de {us} us: {texto}");
}

#[test]
fn connect_nao_bloqueante_em_filho() {
    let out = run_loader(&fixture("musl/connect_filho"), &[], &[]);
    let saida = String::from_utf8_lossy(&out.stdout);
    assert!(saida.ends_with("fim 0\n"), "{saida}\n{}", describe(&out));
}
