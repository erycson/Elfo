//! Permissões virtuais: modo, dono e grupo ficam na tabela do loader (sem EA do NTFS),
//! persistem no fluxo `:elfo.perms` da raiz e valem para toda a árvore de processos.

mod common;
use common::{describe, fixture, run_loader};
use std::path::{Path, PathBuf};

fn raiz_nova(nome: &str) -> PathBuf {
    let raiz = std::env::temp_dir().join(format!("elfo-perm-{nome}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&raiz);
    std::fs::create_dir_all(&raiz).expect("criar a raiz de teste");
    raiz
}

fn roda(raiz: &Path, modo: &str) -> String {
    let r = raiz.to_str().expect("UTF-8");
    let out = run_loader(&fixture("musl/perm"), &[modo], &[("ELFO_ROOT", r)]);
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn modos_persistem_entre_execucoes_sem_ea() {
    let raiz = raiz_nova("persiste");
    roda(&raiz, "criar");
    // Outro processo do loader: tudo vem do log da raiz.
    let saida = roda(&raiz, "ler");
    for esperado in [
        "/renomeado=600 0 0\n",
        "/comum=444 0 0\n", // o hardlink compartilha a identidade: o chmod do /hard vale para os dois
        "/hard=444 0 0\n",
        "/exec=4711 0 0\n",
        "/dir700=700 0 0\n",
        "/dir755=755 0 0\n",
        "/fifo=640 0 0\n",
        "/dono=644 1000 100\n",
    ] {
        assert!(saida.contains(esperado), "falta {esperado:?}\n{saida}");
    }
    // O log mora no fluxo da raiz e nenhum arquivo ganhou EA do WSL.
    let mut fluxo = raiz.clone().into_os_string();
    fluxo.push(":elfo.perms");
    let log = std::fs::read(&fluxo).expect("fluxo :elfo.perms");
    assert!(
        !log.is_empty() && log.len().is_multiple_of(32),
        "{} bytes",
        log.len()
    );
    let eas = std::process::Command::new("fsutil")
        .args(["file", "queryEA"])
        .arg(raiz.join("renomeado"))
        .output();
    if let Ok(o) = eas {
        let t = String::from_utf8_lossy(&o.stdout);
        assert!(!t.contains("$LXMOD"), "EA gravado: {t}");
    }
    let _ = std::fs::remove_dir_all(&raiz);
}

#[test]
fn filho_ve_e_define_permissoes_da_arvore() {
    let raiz = raiz_nova("fork");
    assert_eq!(roda(&raiz, "fork"), "/f=600 5 6\n");
    let _ = std::fs::remove_dir_all(&raiz);
}
