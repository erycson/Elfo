use std::process::Command;

/// Roda o hello world estático compilado com musl e confere a saída e o código de saída.
#[test]
fn hello_musl_estatico_imprime_e_sai_com_zero() {
    let elf = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/hello-musl");
    let out = Command::new(env!("CARGO_BIN_EXE_loader"))
        .arg(elf)
        .output()
        .expect("nao consegui executar o loader");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Hello from musl static!\n",
        "stderr:\n{stderr}"
    );
    assert_eq!(out.status.code(), Some(0), "stderr:\n{stderr}");
}

/// Lê %fs:0 dentro do musl estático; exercita a emulação de acessos fs: (rewrite + VEH).
#[test]
fn acesso_fs_0_via_loader_retorna_self_pointer() {
    let elf = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/fs-musl");
    let out = Command::new(env!("CARGO_BIN_EXE_loader"))
        .arg(elf)
        .output()
        .expect("nao consegui executar o loader");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "fs0 ok\n",
        "stderr:\n{stderr}"
    );
    assert_eq!(out.status.code(), Some(0), "stderr:\n{stderr}");
}
