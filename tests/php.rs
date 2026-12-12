//! PHP 8.3 do Alpine (fixtures/alpine-php, musl dinâmico). Gerado por fixtures/alpine-php/fetch.py.
//! Se o binário não existir, cada teste avisa e passa.
//!
//! Duas opções de ini são passadas na linha de comando; motivos em `git show ea5afb4:DEGRAUS.md`:
//! - zend.max_allowed_stack_size=-1: a detecção automática de pilha do PHP não acerta no convidado.

mod common;
use common::{describe, fixture, run_loader};
use std::path::PathBuf;

const PHP_INI: [&str; 2] = ["-d", "zend.max_allowed_stack_size=-1"];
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

fn run(php: &PathBuf, code: &str) -> std::process::Output {
    let mut args: Vec<&str> = PHP_INI.to_vec();
    args.extend(["-r", code]);
    run_loader(php, &args, &PHP_ENV)
}

#[test]
fn prints_arithmetic() {
    let Some(php) = php() else { return };
    let out = run(&php, r#"echo 1+1, "\n";"#);
    assert_eq!(stdout(&out), "2\n", "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn json_regex_hash_and_formatting() {
    let Some(php) = php() else { return };
    let code = r#"echo json_encode(["a" => [1, 2]]), "\n";
        echo preg_replace("/o/", "0", "foo"), "\n";
        echo hash("sha256", "elfo"), "\n";
        echo sprintf("%.4f", M_PI), "\n";"#;
    let out = run(&php, code);
    let expected = concat!(
        "{\"a\":[1,2]}\n",
        "f00\n",
        "f6cf96cf6bd160cd207a74f53ecae5b90c6918346364ed9cbfb2097b707d21a5\n",
        "3.1416\n"
    );
    assert_eq!(stdout(&out), expected, "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

#[test]
fn writes_file_to_host_disk() {
    let Some(php) = php() else { return };
    let target = fixture("alpine-php/teste-escrita-php.txt");
    let out = run(
        &php,
        r#"file_put_contents("/teste-escrita-php.txt", "ola do php\n");"#,
    );
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    let content = std::fs::read_to_string(&target).unwrap_or_default();
    let _ = std::fs::remove_file(&target);
    assert_eq!(content, "ola do php\n", "{}", describe(&out));
}
