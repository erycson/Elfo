//! SCM_RIGHTS: descritores de vários tipos passando por sockets AF_UNIX entre processos.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn passa_descritores_por_socket() {
    for (nome, extra) in [
        ("normal", None),
        ("sem-tramp", Some(("ELFO_NO_TRAMP", "1"))),
    ] {
        let raiz = std::env::temp_dir().join(format!("elfo-scm-{nome}-{}", std::process::id()));
        std::fs::create_dir_all(raiz.join("tmp")).expect("raiz de teste");
        let mut env = vec![("ELFO_ROOT", raiz.to_str().expect("caminho em UTF-8"))];
        env.extend(extra);
        let out = run_loader(&fixture("musl/scm"), &[], &env);
        let _ = std::fs::remove_dir_all(&raiz);
        let texto = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && !texto.contains("FALHOU") && texto.contains("fecha_sem_ler ok"),
            "{nome}: {}",
            describe(&out)
        );
    }
}
