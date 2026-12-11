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
