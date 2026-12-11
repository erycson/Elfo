//! FIFO: mkfifo, encontro do open, EOF, EPIPE, poll e escrita grande, no disco e no temp FS.

mod common;
use common::{describe, fixture, run_loader};
use std::path::PathBuf;

fn raiz_nova(nome: &str) -> PathBuf {
    let raiz = std::env::temp_dir().join(format!("elfo-{nome}-{}", std::process::id()));
    std::fs::create_dir_all(raiz.join("trabalho")).expect("criar a raiz de teste");
    raiz
}

fn roda(nome: &str, dir: &str, env: &[(&str, &str)]) {
    let raiz = raiz_nova(nome);
    let r = raiz.to_str().expect("caminho em UTF-8");
    let mut todos = vec![("ELFO_ROOT", r), ("ELFO_TMPFS", "/ram")];
    todos.extend_from_slice(env);
    let out = run_loader(&fixture("musl/fifo"), &[dir], &todos);
    let texto = String::from_utf8_lossy(&out.stdout);
    std::fs::remove_dir_all(&raiz).expect("limpar a raiz de teste");
    assert!(
        out.status.success() && !texto.contains("FALHOU") && texto.ends_with("fim 0\n"),
        "{}",
        describe(&out)
    );
}

#[test]
fn fifo_na_ram() {
    roda("fifo-ram", "/ram", &[]);
    roda("fifo-ram2", "/ram", &[("ELFO_NO_TRAMP", "1")]);
}

#[test]
fn fifo_no_disco() {
    roda("fifo-disco", "/trabalho", &[]);
}
