//! Sockets: socketpair, TCP, UDP e AF_UNIX, com fork.

mod common;
use common::{describe, fixture, run_loader};

fn network(name: &str, extra: &[(&str, &str)]) {
    // Raiz própria: o AF_UNIX cria nós em /tmp.
    let root = std::env::temp_dir().join(format!("elfo-{name}-{}", std::process::id()));
    std::fs::create_dir_all(root.join("tmp")).expect("criar a raiz");
    let program = root.join("rede");
    std::fs::copy(fixture("musl/network"), &program).expect("copiar o programa");
    let mut env = vec![("ELFO_ROOT", root.to_str().expect("caminho em UTF-8"))];
    env.extend_from_slice(extra);
    let out = run_loader(&program, &[], &env);
    std::fs::remove_dir_all(&root).expect("limpar a raiz");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "rede: tudo certo\n",
        "{}",
        describe(&out)
    );
}

#[test]
fn with_trampolines() {
    network("rede-tramp", &[]);
}

#[test]
fn without_trampolines() {
    network("rede-veh", &[("ELFO_NO_TRAMP", "1")]);
}

#[test]
fn with_tmpfs_in_ram() {
    network("rede-ram", &[("ELFO_TMPFS", "/tmp")]);
}

/// Ida e volta TCP no loopback entre duas threads (medição do degrau 13). O teste só confere
/// que o laço termina e fica dentro de um teto folgado; os números estão em `git show ea5afb4:DEGRAUS.md`.
#[test]
fn pingpong_tcp_within_ceiling() {
    let out = run_loader(&fixture("musl/pingpong"), &[], &[]);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "{}", describe(&out));
    let us: f64 = text
        .split(", ")
        .nth(1)
        .and_then(|s| s.split(' ').next())
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("saida inesperada: {text}"));
    assert!(us < 200.0, "ida e volta de {us} us: {text}");
}

#[test]
fn nonblocking_connect_in_child() {
    let out = run_loader(&fixture("musl/connect_child"), &[], &[]);
    let output = String::from_utf8_lossy(&out.stdout);
    assert!(output.ends_with("fim 0\n"), "{output}\n{}", describe(&out));
}
