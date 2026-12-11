//! Modo sandbox (degrau 5): Job Object sempre que `ELFO_SANDBOX` está setado; AppContainer com
//! `ELFO_SANDBOX=appcontainer`. Usa o busybox dinâmico; se ele não existir, o teste pula.

mod common;
use common::{describe, fixture, run_loader};
use std::path::PathBuf;

fn busybox() -> Option<PathBuf> {
    let p = fixture("alpine-dyn/busybox");
    if p.exists() {
        Some(p)
    } else {
        eprintln!("pulando: rode fixtures/alpine-dyn/fetch.ps1 para baixar o busybox");
        None
    }
}

#[test]
fn job_object_roda_o_convidado_e_devolve_saida() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["echo", "ola-job"], &[("ELFO_SANDBOX", "1")]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "ola-job\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn job_object_propaga_codigo_de_saida() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["sh", "-c", "exit 7"], &[("ELFO_SANDBOX", "1")]);
    assert_eq!(out.status.code(), Some(7), "{}", describe(&out));
}

#[test]
fn appcontainer_cria_perfil_e_mostra_como_conceder() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(
        &bb,
        &["echo", "ola-ac"],
        &[("ELFO_SANDBOX", "appcontainer")],
    );
    // O perfil é criado e o SID impresso. Sem ACL para o SID na pasta do convidado o filho
    // não lê o binário; com a ACL concedida ele roda. Os dois resultados são aceitos.
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("AppContainer S-1-15-2-"), "{}", describe(&out));
    let rodou = String::from_utf8_lossy(&out.stdout) == "ola-ac\n";
    assert!(rodou || err.contains("Acesso negado"), "{}", describe(&out));
}
