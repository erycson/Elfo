//! Operações de arquivo e de sistema do convidado, no disco e no temp FS em RAM.

mod common;
use common::{describe, fixture, run_loader};
use std::path::{Path, PathBuf};

fn root_new(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("elfo-{name}-{}", std::process::id()));
    std::fs::create_dir_all(root.join("trabalho")).expect("criar a raiz de teste");
    root
}

fn run(root: &Path, dir: &str) {
    let root = root.to_str().expect("caminho temporário em UTF-8");
    let out = run_loader(
        &fixture("musl/files"),
        &[dir],
        &[("ELFO_ROOT", root), ("ELFO_TMPFS", "/ram")],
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
fn operations_on_disk() {
    let root = root_new("disco");
    run(&root, "/trabalho");
    let leftovers = std::fs::read_dir(root.join("trabalho"))
        .expect("ler o diretório de trabalho")
        .count();
    std::fs::remove_dir_all(&root).expect("limpar a raiz de teste");
    assert_eq!(leftovers, 0);
}

#[test]
fn operations_in_ram() {
    let root = root_new("ram");
    run(&root, "/ram");
    std::fs::remove_dir_all(&root).expect("limpar a raiz de teste");
}
