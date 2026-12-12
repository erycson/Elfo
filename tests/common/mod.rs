//! Helpers compartilhados pelos testes de integração.

use std::path::PathBuf;
use std::process::{Command, Output};

/// Caminho de um fixture dentro de `fixtures/` (ex.: "musl/hello").
pub fn fixture(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(rel)
}

/// Executa `loader <program> <args...>` com variáveis extras e captura a saída.
#[allow(dead_code)]
pub fn run_loader(program: &PathBuf, args: &[&str], env: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_loader"))
        .arg(program)
        .args(args)
        .envs(env.iter().copied())
        .output()
        .expect("nao consegui executar o loader")
}

/// Texto de stdout e stderr juntos, para mensagens de falha.
pub fn describe(out: &Output) -> String {
    format!(
        "status={:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}
