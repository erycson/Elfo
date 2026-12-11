//! Encolher um arquivo do disco que outra execução do loader tem mapeado com `MAP_SHARED`.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn arquivo_mapeado_por_outro_processo() {
    let raiz = std::env::temp_dir().join(format!("elfo-corte-{}", std::process::id()));
    std::fs::create_dir_all(raiz.join("tmp")).unwrap();
    let env = [("ELFO_ROOT", raiz.to_str().unwrap())];
    let args = |modo: &'static str| [modo, "/tmp/a", "/tmp/pronto", "/tmp/fim"];
    std::thread::scope(|s| {
        let dono = s.spawn(|| run_loader(&fixture("musl/corte"), &args("mapeia"), &env));
        for _ in 0..3000 {
            if raiz.join("tmp/pronto").exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let outro = run_loader(&fixture("musl/corte"), &args("corta"), &env);
        let dono = dono.join().unwrap();
        for (out, texto) in [(outro, "cortado\n"), (dono, "visto\n")] {
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                texto,
                "{}",
                describe(&out)
            );
        }
    });
    std::fs::remove_dir_all(&raiz).ok();
}
