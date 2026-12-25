//! The memory the processes of a container share does not run out with the processes it had, and
//! running out of it is an error of the call, not the end of the container.

mod common;

use common::{InTime, describe, fixture};
use std::io::{BufRead, Write};
use std::process::{Command, Output, Stdio};
use std::time::Duration;
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, STILL_ACTIVE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessHandleCount, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_TERMINATE, TerminateProcess,
};

/// The longest wait for a line.
const DEADLINE: Duration = Duration::from_secs(180);

fn run(name: &str, args: &[&str], more: &[(&str, &str)]) -> Output {
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-forkmany-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .arg(fixture("musl/forkmany"))
        .args(args)
        .env("ELFO_ROOT", &root)
        .env("ELFO_TMPFS", "/tmp")
        .env("ELFO_SANDBOX", "0")
        .envs(more.iter().copied())
        .output_in_time()
        .unwrap();
    std::fs::remove_dir_all(&root).ok();
    out
}

/// 600 processes one after the other over 300 files, half of them killed: with one entry for
/// each of them in each file, the lists alone would take over 2 MB.
#[test]
fn processes_that_ended_take_no_memory() {
    let out = run(
        "forks",
        &["forks", "/tmp", "600"],
        &[("ELFO_COMMON_KB", "1024")],
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(text, "forks ok\n", "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

/// Files and processes until there is no room for one more: the guest gets the error, and all
/// works again once it gives the room back.
#[test]
fn without_room_the_call_fails() {
    let out = run("full", &["full", "/tmp"], &[("ELFO_COMMON_KB", "1024")]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(text, "full ok\n", "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

/// Next to no room, and more living children than fit in it if each took an entry for every file:
/// what a fork takes does not depend on the files the process does not have open.
#[test]
fn files_that_are_not_open_take_nothing_in_a_fork() {
    let out = run("closed", &["closed", "/tmp"], &[("ELFO_COMMON_KB", "1024")]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(text, "closed ok\n", "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
}

/// A living process: its pid, that of its parent, its threads and its handles.
struct Living {
    pid: u32,
    parent: u32,
    threads: u32,
    handles: u32,
}

/// The processes that descend from `pid`, and itself.
fn tree(pid: u32) -> Vec<Living> {
    let mut all = Vec::new();
    // SAFETY: the entry has its size filled in, and the handles are closed here.
    unsafe {
        let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(list, &mut e);
        while more != 0 {
            all.push(Living {
                pid: e.th32ProcessID,
                parent: e.th32ParentProcessID,
                threads: e.cntThreads,
                handles: 0,
            });
            more = Process32NextW(list, &mut e);
        }
        CloseHandle(list);
    }
    let mut mine = vec![pid];
    while let Some(p) = all
        .iter()
        .find(|p| mine.contains(&p.parent) && !mine.contains(&p.pid))
    {
        mine.push(p.pid);
    }
    all.retain(|p| mine.contains(&p.pid));
    all.retain_mut(|p| {
        // SAFETY: the handle is closed here.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, p.pid);
            if h.is_null() {
                let e = std::io::Error::last_os_error();
                // It ended since the list was made.
                let ended = e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32);
                assert!(ended, "process {} cannot be asked: {e}", p.pid);
                return false;
            }
            GetProcessHandleCount(h, &mut p.handles);
            CloseHandle(h);
        }
        true
    });
    all
}

/// Windows copies the handles of a process in a fork and closes them at its end: only the process
/// that never runs has those of the files, and it goes away with the container, even if it is
/// killed.
fn handles_of_the_files(name: &str, more: &[(&str, &str)]) {
    const FILES: u32 = 3000;
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("elfo-forkmany-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .arg(fixture("musl/forkmany"))
        .args(["idle", "/tmp", &FILES.to_string()])
        .env("ELFO_ROOT", &root)
        .env("ELFO_TMPFS", "/tmp")
        .envs(more.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn_in_time()
        .unwrap();
    let out = child.stdout.take().unwrap();
    let (tell, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        std::io::BufReader::new(out).read_line(&mut line).ok();
        tell.send(line).ok();
    });
    let line = told.recv_timeout(DEADLINE).unwrap_or_default();
    let all = tree(child.id());
    for p in all.iter().filter(|p| p.threads != 0) {
        // Outside the sandbox the others go on without the first. SAFETY: closed at once.
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, 0, p.pid);
            TerminateProcess(h, 1);
            CloseHandle(h);
        }
    }
    child.wait().unwrap();
    let left = std::time::Instant::now() + Duration::from_secs(20);
    let gone = loop {
        // SAFETY: the handles are closed at once.
        let living = all.iter().any(|p| unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, p.pid);
            let mut code = 0;
            let living = !h.is_null()
                && GetExitCodeProcess(h, &mut code) != 0
                && code == STILL_ACTIVE as u32;
            CloseHandle(h);
            living
        });
        if !living || std::time::Instant::now() > left {
            break !living;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    std::fs::remove_dir_all(&root).ok();
    assert_eq!(line, "ready\n");
    let (still, run): (Vec<_>, Vec<_>) = all.iter().partition(|p| p.threads == 0);
    assert_eq!(still.len(), 1, "one process holds the files");
    assert!(still[0].handles >= FILES, "{} handles", still[0].handles);
    assert!(run.len() >= 2, "the program and its child");
    for p in run {
        assert!(p.handles < FILES / 2, "{} has {}", p.pid, p.handles);
    }
    assert!(gone, "a process outlived the container");
}

#[test]
fn no_process_that_runs_holds_the_files() {
    handles_of_the_files("bare", &[("ELFO_SANDBOX", "0")]);
}

#[test]
fn no_process_that_runs_holds_the_files_in_the_sandbox() {
    handles_of_the_files("sandbox", &[("ELFO_SANDBOX", "1")]);
}

/// A process that dies inside `fork`, with the lock of the common memory and its other threads
/// stopped, is one that aborted: the lock goes to the others, and the container goes on.
#[test]
fn a_process_that_dies_with_the_lock_does_not_stop_the_others() {
    let out = run("death", &["death", "/tmp"], &[("ELFO_DIE_IN_FORK", "1")]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(text, "ended by 6\ndeath ok\n", "{}", describe(&out));
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains("told to die in fork"), "{error}");
}

/// The handles of the process that holds the files: the only one of the tree without a thread.
fn held_files(pid: u32) -> u32 {
    let all = tree(pid);
    let holder = all
        .iter()
        .filter(|p| p.threads == 0)
        .map(|p| p.handles)
        .max();
    holder.expect("a process that holds the files")
}

/// A process with unlinked files open, or mapped, is killed: they are freed while the container
/// goes on, each round in the room the one before gave back.
fn killed_holding(how: &str, who: &str, sandbox: &str) {
    const FILES: u32 = 300;
    let root = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "elfo-forkmany-{}-{how}-{who}-{sandbox}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_elfo"))
        .arg(fixture("musl/forkmany"))
        .args(["killed", "/tmp", how, who])
        .env("ELFO_ROOT", &root)
        .env("ELFO_TMPFS", "/tmp")
        .env("ELFO_SANDBOX", sandbox)
        .env("ELFO_COMMON_KB", "1024")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn_in_time()
        .unwrap();
    let out = child.stdout.take().unwrap();
    let mut told = child.stdin.take().unwrap();
    let (tell, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
            tell.send(line).ok();
        }
    });
    let id = child.id();
    let mut rounds = || -> Result<(), String> {
        // What the first round starts with: the next ones may still be giving back.
        let mut before = None;
        loop {
            let line = lines
                .recv_timeout(DEADLINE)
                .map_err(|_| "no more lines".to_string())?;
            match line.as_str() {
                "start" => {
                    before.get_or_insert_with(|| held_files(id));
                }
                "held" => {
                    let before = before.expect("a start");
                    let now = held_files(id);
                    if now < before + FILES {
                        return Err(format!("{now} handles with the files, {before} without"));
                    }
                }
                "killed" => {
                    let before = before.expect("a start");
                    let left = std::time::Instant::now() + Duration::from_secs(10);
                    while held_files(id) >= before + FILES / 2 {
                        if std::time::Instant::now() > left {
                            let now = held_files(id);
                            return Err(format!("{now} handles left, {before} before"));
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
                "killed ok" => return Ok(()),
                other => return Err(other.to_string()),
            }
            told.write_all(b"\n").map_err(|e| e.to_string())?;
        }
    };
    let result = rounds();
    if result.is_err() {
        child.kill().ok();
    }
    child.wait().unwrap();
    std::fs::remove_dir_all(&root).ok();
    assert_eq!(result, Ok(()));
}

#[test]
fn a_killed_process_gives_back_the_files_it_had_open() {
    for sandbox in ["0", "1"] {
        killed_holding("fd", "child", sandbox);
    }
}

#[test]
fn a_killed_process_gives_back_the_files_it_had_mapped() {
    for sandbox in ["0", "1"] {
        killed_holding("map", "child", sandbox);
    }
}

#[test]
fn a_killed_process_nobody_waits_for_gives_back_its_files() {
    for sandbox in ["0", "1"] {
        killed_holding("fd", "orphan", sandbox);
        killed_holding("map", "orphan", sandbox);
    }
}
