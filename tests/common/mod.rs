//! Helpers shared by the integration tests.

#[allow(dead_code)]
pub mod console;
#[allow(dead_code)]
pub mod in_time;
#[allow(unused_imports)]
pub use in_time::{InTime, bound_commit};

use std::path::PathBuf;
use std::process::{Command, Output};

/// Path of a fixture inside `fixtures/` (e.g. "musl/hello").
#[allow(dead_code)]
pub fn fixture(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(rel)
}

/// Runs `elfo <program> <args...>` with extra variables and captures the output.
#[allow(dead_code)]
pub fn run_loader(program: &PathBuf, args: &[&str], env: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_elfo"))
        .arg(program)
        .args(args)
        .envs(env.iter().copied())
        .output_in_time()
        .expect("could not run the loader")
}

/// Text of stdout and stderr together, for failure messages.
#[allow(dead_code)]
pub fn describe(out: &Output) -> String {
    format!(
        "status={:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}
