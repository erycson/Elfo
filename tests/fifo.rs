//! FIFO: mkfifo, encontro do open, EOF, EPIPE, poll e escrita grande, no disco e no temp FS.

mod common;
use common::{describe, fixture, run_loader};
use std::path::PathBuf;

fn root_new(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("elfo-{name}-{}", std::process::id()));
    std::fs::create_dir_all(root.join("trabalho")).expect("criar a raiz de teste");
    root
}

fn run(name: &str, dir: &str, env: &[(&str, &str)]) {
    let root = root_new(name);
    let r = root.to_str().expect("caminho em UTF-8");
    let mut all = vec![("ELFO_ROOT", r), ("ELFO_TMPFS", "/ram")];
    all.extend_from_slice(env);
    let out = run_loader(&fixture("musl/fifo"), &[dir], &all);
    let text = String::from_utf8_lossy(&out.stdout);
    std::fs::remove_dir_all(&root).expect("limpar a raiz de teste");
    assert!(
        out.status.success() && !text.contains("FALHOU") && text.ends_with("fim 0\n"),
        "{}",
        describe(&out)
    );
}

#[test]
fn fifo_na_ram() {
    run("fifo-ram", "/ram", &[]);
    run("fifo-ram2", "/ram", &[("ELFO_NO_TRAMP", "1")]);
}

#[test]
fn fifo_on_disk() {
    run("fifo-disco", "/trabalho", &[]);
}
