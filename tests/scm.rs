//! SCM_RIGHTS: descritores de vários tipos passando por sockets AF_UNIX entre processos.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn passes_descriptors_over_socket() {
    for (name, extra) in [
        ("normal", None),
        ("sem-tramp", Some(("ELFO_NO_TRAMP", "1"))),
    ] {
        let root = std::env::temp_dir().join(format!("elfo-scm-{name}-{}", std::process::id()));
        std::fs::create_dir_all(root.join("tmp")).expect("raiz de teste");
        let mut env = vec![("ELFO_ROOT", root.to_str().expect("caminho em UTF-8"))];
        env.extend(extra);
        let out = run_loader(&fixture("musl/scm"), &[], &env);
        let _ = std::fs::remove_dir_all(&root);
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && !text.contains("FALHOU") && text.contains("fecha_sem_ler ok"),
            "{name}: {}",
            describe(&out)
        );
    }
}
