//! chroot: a raiz do convidado muda; `..` e links absolutos ficam dentro da jaula.

mod common;
use common::{describe, fixture, run_loader};

fn roda(nome: &str, dir: &str, env: &[(&str, &str)]) {
    let raiz = std::env::temp_dir().join(format!("elfo-{nome}-{}", std::process::id()));
    std::fs::create_dir_all(raiz.join("trabalho")).expect("criar a raiz de teste");
    let r = raiz.to_str().expect("caminho em UTF-8");
    let mut todos = vec![("ELFO_ROOT", r), ("ELFO_TMPFS", "/ram")];
    todos.extend_from_slice(env);
    let out = run_loader(&fixture("musl/chroot"), &[dir], &todos);
    let texto = String::from_utf8_lossy(&out.stdout);
    std::fs::remove_dir_all(&raiz).expect("limpar a raiz de teste");
    assert!(
        out.status.success() && !texto.contains("FALHOU") && texto.ends_with("fim 0\n"),
        "{}",
        describe(&out)
    );
}

#[test]
fn chroot_na_ram() {
    roda("chroot-ram", "/ram", &[]);
}

#[test]
fn chroot_no_disco() {
    roda("chroot-disco", "/trabalho", &[]);
    roda("chroot-disco2", "/trabalho", &[("ELFO_NO_TRAMP", "1")]);
}
