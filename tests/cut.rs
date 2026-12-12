//! Encolher um arquivo do disco que outra execução do loader tem mapeado com `MAP_SHARED`.

mod common;

use common::{describe, fixture, run_loader};

#[test]
fn file_mapped_by_another_process() {
    let root = std::env::temp_dir().join(format!("elfo-corte-{}", std::process::id()));
    std::fs::create_dir_all(root.join("tmp")).unwrap();
    let env = [("ELFO_ROOT", root.to_str().unwrap())];
    let args = |mode: &'static str| [mode, "/tmp/a", "/tmp/pronto", "/tmp/fim"];
    std::thread::scope(|s| {
        let owner = s.spawn(|| run_loader(&fixture("musl/cut"), &args("mapeia"), &env));
        for _ in 0..3000 {
            if root.join("tmp/pronto").exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let other = run_loader(&fixture("musl/cut"), &args("corta"), &env);
        let owner = owner.join().unwrap();
        for (out, text) in [(other, "cortado\n"), (owner, "visto\n")] {
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                text,
                "{}",
                describe(&out)
            );
        }
    });
    std::fs::remove_dir_all(&root).ok();
}
