//! O temp FS é um só para os processos do fork: arquivos, nomes, atributos, cursor e mapeamentos.

mod common;

use common::{describe, fixture, run_loader};

fn roda(tmpfs: &str, nome: &str) {
    let raiz = std::env::temp_dir().join(format!("elfo-tmpfork-{}-{nome}", std::process::id()));
    std::fs::create_dir_all(raiz.join("tmp")).unwrap();
    let env = [
        ("ELFO_ROOT", raiz.to_str().unwrap()),
        ("ELFO_TMPFS", tmpfs),
    ];
    let out = run_loader(&fixture("musl/tmpfork"), &["/tmp"], &env);
    // Nada do temp FS vai para o disco.
    let no_disco = std::fs::read_dir(raiz.join("tmp")).unwrap().count();
    std::fs::remove_dir_all(&raiz).ok();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "tmpfork ok
",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    assert!(tmpfs.is_empty() || no_disco == 0);
}

#[test]
fn no_temp_fs() {
    roda("/tmp", "ram");
}

#[test]
fn no_disco() {
    roda("", "disco");
}
