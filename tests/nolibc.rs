//! Programas Linux sem libc: só syscalls inline (cobre a reescrita e o VEH sem musl).

mod common;
use common::{describe, fixture, run_loader};

#[test]
fn hello_sem_libc_escreve_e_sai_com_zero() {
    let out = run_loader(&fixture("nolibc/hello"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "hello nolibc\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn exit_group_propaga_codigo_de_saida() {
    let out = run_loader(&fixture("nolibc/exit_code"), &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "exit 7\n",
        "{}",
        describe(&out)
    );
    assert_eq!(out.status.code(), Some(7), "{}", describe(&out));
}

#[test]
fn argv_chega_intacto_ate_o_programa() {
    let out = run_loader(&fixture("nolibc/argv"), &["primeiro", "segundo arg"], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "primeiro\nsegundo arg\n",
        "{}",
        describe(&out)
    );
    // argc = programa + 2 argumentos = 3
    assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
}

#[test]
fn memoria_de_arquivo_em_ram_some_e_volta_como_no_linux() {
    // 'o' roda todas as checagens; t, u, w e x fazem um acesso que no Linux mata o processo.
    for passo in ["kb:64", "mb:2"] {
        let env = [("ELFO_TMPFS", "/ram"), ("ELFO_CRESCE", passo)];
        let out = run_loader(&fixture("nolibc/memoria"), &["o"], &env);
        assert_eq!(out.status.code(), Some(0), "{passo} {}", describe(&out));
        for modo in ["t", "u", "w", "x"] {
            let out = run_loader(&fixture("nolibc/memoria"), &[modo], &env);
            let texto = String::from_utf8_lossy(&out.stdout);
            assert!(
                !texto.contains("FALHOU"),
                "{passo} {modo} {}",
                describe(&out)
            );
            // Além do fim do arquivo é SIGBUS (7); o resto é SIGSEGV (11), como no Linux.
            assert_eq!(
                out.status.code(),
                Some(128 + if modo == "t" { 7 } else { 11 }),
                "{passo} {modo} {}",
                describe(&out)
            );
        }
    }
}
