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
fn echo_through_ld_musl_interpreter() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["echo", "ola"], &[]);
    assert_eq!(stdout(&out), "ola\n", "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn sh_runs_commands_with_semicolon() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["sh", "-c", "echo a; echo b"], &[]);
    assert_eq!(stdout(&out), "a\nb\n", "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn uname_reports_linux_x86_64() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["uname", "-m"], &[]);
    assert_eq!(stdout(&out), "x86_64\n", "{}", describe(&out));
}

#[test]
fn ls_shows_image_dir_with_library() {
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
fn proc_self_maps_shows_loaded_interpreter() {
    let Some(bb) = busybox() else { return };
    let out = run_loader(&bb, &["cat", "/proc/self/maps"], &[]);
    assert!(stdout(&out).contains("busybox"), "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn redirection_writes_to_host_file() {
    let Some(bb) = busybox() else { return };
    let name = format!("teste-escrita-{}.txt", std::process::id());
    let target = fixture("alpine-dyn").join(&name);
    let script = format!("echo ola > {name}; echo mundo >> {name}");
    let out = run_loader(&bb, &["sh", "-c", &script], &[]);
    let written = std::fs::read_to_string(&target);
    std::fs::remove_file(&target).ok();
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    assert_eq!(
        written.unwrap(),
        "ola
mundo
",
        "{}",
        describe(&out)
    );
}
