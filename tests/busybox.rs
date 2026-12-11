//! Busybox estático do Alpine (fixtures/alpine/busybox, gerado por fixtures/alpine/fetch.ps1).
//! Se o binário não existir, cada teste avisa e passa sem rodar: o arquivo não vai para o git.

mod common;
use common::{describe, fixture, run_loader};
use std::path::PathBuf;

fn busybox() -> Option<PathBuf> {
    let p = fixture("alpine/busybox");
    if p.exists() {
        Some(p)
    } else {
        eprintln!("pulando: rode fixtures/alpine/fetch.ps1 para baixar o busybox");
        None
    }
}

fn stdout(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn echo_imprime_argumentos() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["echo", "oi", "mundo"], &[]);
    assert_eq!(stdout(&out), "oi mundo\n", "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn printf_formata_inteiros_e_strings() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["printf", "%s-%d\n", "x", "5"], &[]);
    assert_eq!(stdout(&out), "x-5\n", "{}", describe(&out));
}

#[test]
fn sh_executa_comandos_com_ponto_e_virgula() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["sh", "-c", "echo a; echo b"], &[]);
    assert_eq!(stdout(&out), "a\nb\n", "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn ls_lista_a_pasta_da_imagem_como_raiz() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["ls", "/"], &[]);
    assert!(stdout(&out).contains("busybox"), "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn uname_reporta_linux_x86_64() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["uname", "-m"], &[]);
    assert_eq!(stdout(&out), "x86_64\n", "{}", describe(&out));
}

#[test]
fn cat_de_arquivo_inexistente_falha_com_codigo_1() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["cat", "/nao_existe"], &[]);
    assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("No such file"),
        "{}",
        describe(&out)
    );
}

#[test]
fn caminho_com_dotdot_e_recusado() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["cat", "/../fora"], &[]);
    assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
}
