//! Helpers shared by the integration tests.

use std::path::PathBuf;
use std::process::{Command, Output};

/// Path of a fixture inside `fixtures/` (e.g. "musl/hello").
pub fn fixture(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(rel)
}

/// Runs `loader <program> <args...>` with extra variables and captures the output.
#[allow(dead_code)]
pub fn run_loader(program: &PathBuf, args: &[&str], env: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_loader"))
        .arg(program)
        .args(args)
        .envs(env.iter().copied())
        .output()
        .expect("could not run the loader")
}

/// Text of stdout and stderr together, for failure messages.
pub fn describe(out: &Output) -> String {
    format!(
        "status={:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}
