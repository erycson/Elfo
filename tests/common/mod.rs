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

/// The processors a container started by this process has, a bit each, and how many the machine has:
/// those this process is allowed without the first two, which are of Windows unless the machine
/// has few.
#[allow(dead_code)]
pub fn processors() -> (u64, u32) {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask};
    let (mut mine, mut all) = (0usize, 0usize);
    // SAFETY: valid pointers, and the pseudo-handle of this process.
    assert!(unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut mine, &mut all) } != 0);
    let n = all.count_ones();
    let usable = if n < 5 { mine } else { mine & !3 };
    (if usable == 0 { mine } else { usable } as u64, n)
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
