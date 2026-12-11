//! Busybox dinâmico do Alpine (fixtures/alpine-dyn/busybox, com PT_INTERP -> ld-musl).
//! Gerado por fixtures/alpine-dyn/fetch.ps1. Se o binário não existir, cada teste avisa e passa.

mod common;
use common::{describe, fixture, run_loader};
use std::path::PathBuf;

fn busybox() -> Option<PathBuf> {
    let p = fixture("alpine-dyn/busybox");
    if p.exists() {
        Some(p)
    } else {
        eprintln!("pulando: rode fixtures/alpine-dyn/fetch.ps1 para baixar o busybox dinamico");
        None
    }
}

fn stdout(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn echo_pelo_interpretador_ld_musl() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["echo", "ola"], &[]);
    assert_eq!(stdout(&out), "ola\n", "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn sh_executa_comandos_com_ponto_e_virgula() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["sh", "-c", "echo a; echo b"], &[]);
    assert_eq!(stdout(&out), "a\nb\n", "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn uname_reporta_linux_x86_64() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["uname", "-m"], &[]);
    assert_eq!(stdout(&out), "x86_64\n", "{}", describe(&out));
}

#[test]
fn ls_mostra_a_pasta_da_imagem_com_a_biblioteca() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["ls", "/"], &[]);
    let s = stdout(&out);
    assert!(
        s.contains("busybox") && s.contains("lib"),
        "{}",
        describe(&out)
    );
}

#[test]
fn proc_self_maps_mostra_o_interpretador_carregado() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["cat", "/proc/self/maps"], &[]);
    assert!(stdout(&out).contains("busybox"), "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn redirecao_grava_no_arquivo_do_host() {
    let Some(bb) = busybox() else { return };
    let nome = format!("teste-escrita-{}.txt", std::process::id());
    let alvo = fixture("alpine-dyn").join(&nome);
    let script = format!("echo ola > {nome}; echo mundo >> {nome}");
    let out = run_loader(&bb, &["sh", "-c", &script], &[]);
    let gravado = std::fs::read_to_string(&alvo);
    std::fs::remove_file(&alvo).ok();
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    assert_eq!(
        gravado.unwrap(),
        "ola
mundo
",
        "{}",
        describe(&out)
    );
}
