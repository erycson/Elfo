//! Tests of what a whole process shares, such as its addresses or its window station: each runs
//! itself again, in a process of its own.

use std::os::windows::process::CommandExt;
use std::process::Command;
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

const DEADLINE: Duration = Duration::from_secs(120);

/// `true` in the process of its own, where the test `name`, with its modules, goes on. Otherwise
/// that process was run, and the test passed there.
pub fn alone(name: &str) -> bool {
    const CHILD: &str = "ELFO_TEST_ALONE";
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let mut child = Command::new(std::env::current_exe().expect("the tests"))
        .args(["--exact", name])
        .env(CHILD, "1")
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .expect("run the test again");
    let end = Instant::now() + DEADLINE;
    let status = loop {
        if let Some(status) = child.try_wait().expect("the test") {
            break status;
        }
        if Instant::now() > end {
            let _ = child.kill();
            panic!("{name} did not end in {DEADLINE:?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(status.success(), "{name}: {status}");
    false
}
