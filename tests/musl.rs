//! Programas Linux linkados com musl estático (stdio, getenv, TLS via fs:).

mod common;
use common::{describe, fixture, run_loader};

#[test]
fn hello_musl_imprime_e_sai_com_zero() {
    let out = run_loader(&fixture("musl/hello"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Hello from musl static!\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn leitura_de_fs_0_retorna_self_pointer() {
    let out = run_loader(&fixture("musl/fs"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "fs0 ok\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn args_e_ambiente_chegam_ao_musl() {
    let out = run_loader(
        &fixture("musl/args"),
        &["x", "y"],
        &[("LOADER_TEST_VAR", "valor-42")],
    );
    let expected = "argc=3\nargv[1]=x\nargv[2]=y\nenv=valor-42\n";
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(2), "{}", describe(&out));
}
