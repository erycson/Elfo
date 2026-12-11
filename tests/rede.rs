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
