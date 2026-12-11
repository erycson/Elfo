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

#[test]
fn entre_execucoes_separadas() {
    let raiz = std::env::temp_dir().join(format!("elfo-travas-{}-duas", std::process::id()));
    std::fs::create_dir_all(raiz.join("tmp")).unwrap();
    let env = [("ELFO_ROOT", raiz.to_str().unwrap())];
    let args = |modo: &'static str| [modo, "/tmp/a", "/tmp/pronto", "/tmp/solta"];
    std::thread::scope(|s| {
        let dono = s.spawn(|| run_loader(&fixture("musl/trava2"), &args("segura"), &env));
        for _ in 0..3000 {
            if raiz.join("tmp/pronto").exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let outro = run_loader(&fixture("musl/trava2"), &args("tenta"), &env);
        assert_eq!(
            String::from_utf8_lossy(&outro.stdout),
            "tomado\n",
            "{}",
            describe(&outro)
        );
        let dono = dono.join().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&dono.stdout),
            "solto\n",
            "{}",
            describe(&dono)
        );
    });
    std::fs::remove_dir_all(&raiz).ok();
}
