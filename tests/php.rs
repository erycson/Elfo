//! PHP 8.3 do Alpine (fixtures/alpine-php, musl dinâmico). Gerado por fixtures/alpine-php/fetch.py.
//! Se o binário não existir, cada teste avisa e passa.
//!
//! Duas opções de ini são passadas na linha de comando; motivos em DEGRAUS.md:
//! - zend.max_allowed_stack_size=-1: a detecção automática de pilha do PHP não acerta no convidado.
//! - pcre.jit=0: o JIT do PCRE pede memória RWX, que o loader recusa (W^X).

mod common;
use common::{describe, fixture, run_loader};
use std::path::PathBuf;

const PHP_INI: [&str; 4] = ["-d", "zend.max_allowed_stack_size=-1", "-d", "pcre.jit=0"];
const PHP_ENV: [(&str, &str); 1] = [("ELFO_ROOT", "fixtures/alpine-php")];

fn php() -> Option<PathBuf> {
    let p = fixture("alpine-php/usr/bin/php83");
    if p.exists() {
        Some(p)
    } else {
        eprintln!("pulando: rode fixtures/alpine-php/fetch.py para baixar o php");
        None
    }
}

fn stdout(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn rodar(php: &PathBuf, codigo: &str) -> std::process::Output {
    let mut args: Vec<&str> = PHP_INI.to_vec();
    args.extend(["-r", codigo]);
    run_loader(php, &args, &PHP_ENV)
}

#[test]
fn imprime_aritmetica() {
    let Some(php) = php() else { return };
    let out = rodar(&php, r#"echo 1+1, "\n";"#);
    assert_eq!(stdout(&out), "2\n", "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn json_regex_hash_e_formatacao() {
    let Some(php) = php() else { return };
    let codigo = r#"echo json_encode(["a" => [1, 2]]), "\n";
        echo preg_replace("/o/", "0", "foo"), "\n";
        echo hash("sha256", "elfo"), "\n";
        echo sprintf("%.4f", M_PI), "\n";"#;
    let out = rodar(&php, codigo);
    let esperado = concat!(
        "{\"a\":[1,2]}\n",
        "f00\n",
        "f6cf96cf6bd160cd207a74f53ecae5b90c6918346364ed9cbfb2097b707d21a5\n",
        "3.1416\n"
    );
    assert_eq!(stdout(&out), esperado, "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn escreve_arquivo_no_disco_do_host() {
    let Some(php) = php() else { return };
    let alvo = fixture("alpine-php/teste-escrita-php.txt");
    let out = rodar(
        &php,
        r#"file_put_contents("/teste-escrita-php.txt", "ola do php\n");"#,
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    let conteudo = std::fs::read_to_string(&alvo).unwrap_or_default();
    let _ = std::fs::remove_file(&alvo);
    assert_eq!(conteudo, "ola do php\n", "{}", describe(&out));
}
