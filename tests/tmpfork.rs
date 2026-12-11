//! O temp FS é um só para os processos do fork: arquivos, nomes, atributos, cursor e mapeamentos.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn compartilhado_entre_pai_e_filhos() {
    let raiz = std::env::temp_dir().join(format!("elfo-tmpfork-{}", std::process::id()));
    std::fs::create_dir_all(raiz.join("tmp")).unwrap();
    let env = [
        ("ELFO_ROOT", raiz.to_str().unwrap()),
        ("ELFO_TMPFS", "/tmp"),
    ];
    let out = run_loader(&fixture("musl/tmpfork"), &["/tmp"], &env);
    // Nada do temp FS foi para o disco.
    let no_disco = std::fs::read_dir(raiz.join("tmp")).unwrap().count();
    std::fs::remove_dir_all(&raiz).ok();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "tmpfork ok\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    assert_eq!(no_disco, 0);
}
