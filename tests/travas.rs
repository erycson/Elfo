//! Travas de arquivo (`fcntl` e `flock`) entre processos do fork, no disco e no temp FS.

mod common;

use common::{describe, fixture, run_loader};

fn travas(tmpfs: &str, nome: &str) {
    let raiz = std::env::temp_dir().join(format!("elfo-travas-{}-{nome}", std::process::id()));
    std::fs::create_dir_all(raiz.join("tmp")).unwrap();
    let env = [
        ("ELFO_ROOT", raiz.to_str().unwrap()),
        ("ELFO_TMPFS", tmpfs),
    ];
    let out = run_loader(&fixture("musl/travas"), &["/tmp"], &env);
    std::fs::remove_dir_all(&raiz).ok();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "travas ok\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn no_disco() {
    travas("", "disco");
}

#[test]
fn no_temp_fs() {
    travas("/tmp", "ram");
}
