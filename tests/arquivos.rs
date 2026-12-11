//! Operações de arquivo e de sistema do convidado, no disco e no temp FS em RAM.

mod common;
use common::{describe, fixture, run_loader};
use std::path::{Path, PathBuf};

fn raiz_nova(nome: &str) -> PathBuf {
    let raiz = std::env::temp_dir().join(format!("elfo-{nome}-{}", std::process::id()));
    std::fs::create_dir_all(raiz.join("trabalho")).expect("criar a raiz de teste");
    raiz
}

fn roda(raiz: &Path, dir: &str) {
    let raiz = raiz.to_str().expect("caminho temporário em UTF-8");
    let out = run_loader(
        &fixture("musl/arquivos"),
        &[dir],
        &[("ELFO_ROOT", raiz), ("ELFO_TMPFS", "/ram")],
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "fim 0\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn operacoes_no_disco() {
    let raiz = raiz_nova("disco");
    roda(&raiz, "/trabalho");
    let sobras = std::fs::read_dir(raiz.join("trabalho"))
        .expect("ler o diretório de trabalho")
        .count();
    std::fs::remove_dir_all(&raiz).expect("limpar a raiz de teste");
    assert_eq!(sobras, 0);
}

#[test]
fn operacoes_na_ram() {
    let raiz = raiz_nova("ram");
    roda(&raiz, "/ram");
    std::fs::remove_dir_all(&raiz).expect("limpar a raiz de teste");
}
