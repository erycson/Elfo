//! One deadline for every program the tests start: past it the program is ended with all it
//! started, and the test fails with what was said until then, instead of waiting for ever.

use std::collections::HashSet;
use std::io::{self, Read};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE,
};
use windows_sys::Win32::System::Diagnostics::Debug::{MiniDumpNormal, MiniDumpWriteDump};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    GetProcessId, GetProcessTimes, OpenProcess, PROCESS_ALL_ACCESS,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};

/// What a program that is ended by the deadline exits with.
const ENDED: u32 = 0xE1F0;

/// The deadline: `ELFO_TEST_DEADLINE` seconds, or enough for the slowest one on a busy machine.
fn deadline() -> Duration {
    let set = std::env::var("ELFO_TEST_DEADLINE").ok();
    Duration::from_secs(set.and_then(|s| s.parse().ok()).unwrap_or(300))
}

/// `output`, `status` and `spawn` of a [`Command`], with the deadline.
pub trait InTime {
    /// Like `output`. Past the deadline it panics, with the output so far.
    fn output_in_time(&mut self) -> io::Result<Output>;
    /// Like `output_in_time`, for what takes all the memory it can: see [`bound_commit`].
    fn output_within(&mut self, bytes: usize) -> io::Result<Output>;
    /// Like `output_within`, with `bytes` for all its processes together: a machine that has no
    /// more, or the limit of a service.
    fn output_sharing(&mut self, bytes: usize) -> io::Result<Output>;
    /// Like `output_in_time`, right inside a Job with the limits that `set` writes, as under the
    /// runner of a CI or a service manager.
    fn output_under(
        &mut self,
        set: impl FnOnce(&mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION),
    ) -> io::Result<Output>;
    /// Like `status`, the same way.
    fn status_in_time(&mut self) -> io::Result<ExitStatus>;
    /// Like `spawn`; past the deadline the program ends, and whoever waits for it or for its
    /// output goes on.
    fn spawn_in_time(&mut self) -> io::Result<Child>;
}

impl InTime for Command {
    fn output_in_time(&mut self) -> io::Result<Output> {
        output(self, |_| ())
    }

    fn output_within(&mut self, bytes: usize) -> io::Result<Output> {
        output(self, |child| bound_commit(child, bytes))
    }

    fn output_sharing(&mut self, bytes: usize) -> io::Result<Output> {
        self.output_under(|l| {
            l.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_JOB_MEMORY;
            l.JobMemoryLimit = bytes;
        })
    }

    fn output_under(
        &mut self,
        set: impl FnOnce(&mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION),
    ) -> io::Result<Output> {
        output(self, |child| bound(child, set))
    }

    fn status_in_time(&mut self) -> io::Result<ExitStatus> {
        let mut child = self.spawn()?;
        if !wait(&child, Instant::now() + deadline()) {
            end_tree(child.id());
            panic!("{self:?} did not end in {:?}", deadline());
        }
        child.wait()
    }

    fn spawn_in_time(&mut self) -> io::Result<Child> {
        let child = self.spawn()?;
        let what = format!("{self:?}");
        // A handle of its own: the number of the process stays taken while it is watched.
        let process: OwnedHandle =
            std::os::windows::io::AsHandle::as_handle(&child).try_clone_to_owned()?;
        std::thread::spawn(move || {
            let limit = deadline();
            // SAFETY: a valid handle, owned by this thread.
            let ended = unsafe {
                let h = process.as_raw_handle() as HANDLE;
                WaitForSingleObject(h, limit.as_millis() as u32) == WAIT_OBJECT_0
            };
            if !ended {
                eprintln!("{what} did not end in {limit:?}");
                // SAFETY: as above.
                end_tree(unsafe { GetProcessId(process.as_raw_handle() as HANDLE) });
            }
        });
        Ok(child)
    }
}

/// Puts `child` under a Job that lets it, and each process that it starts, commit `bytes`, instead
/// of all that the machine has. The Job is gone with the last of them.
pub fn bound_commit(child: &Child, bytes: usize) {
    bound(child, |l| {
        l.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY;
        l.ProcessMemoryLimit = bytes;
    });
}

fn bound(child: &Child, set: impl FnOnce(&mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION)) {
    // SAFETY: plain data of the size passed and valid handles.
    unsafe {
        let mut l: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        set(&mut l);
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        let size = size_of_val(&l) as u32;
        let info = (&raw const l).cast();
        assert!(SetInformationJobObject(job, JobObjectExtendedLimitInformation, info, size) != 0);
        assert!(AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE) != 0);
        CloseHandle(job);
    }
}

fn output(command: &mut Command, started: impl FnOnce(&Child)) -> io::Result<Output> {
    // As `output` does when it is not told of an input; here there is never one.
    command.stdin(Stdio::null());
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    started(&child);
    let end = Instant::now() + deadline();
    let out = collect(child.stdout.take().expect("piped"));
    let err = collect(child.stderr.take().expect("piped"));
    let finished = wait(&child, end) && out.finished(end) && err.finished(end);
    if !finished {
        end_tree(child.id());
        panic!(
            "{command:?} did not end in {:?}\nstdout:\n{}\nstderr:\n{}",
            deadline(),
            String::from_utf8_lossy(&out.so_far()),
            String::from_utf8_lossy(&err.so_far())
        );
    }
    Ok(Output {
        status: child.wait()?,
        stdout: out.so_far(),
        stderr: err.so_far(),
    })
}

fn wait(child: &Child, end: Instant) -> bool {
    let left = end.saturating_duration_since(Instant::now());
    // SAFETY: the handle of a child that was not waited for yet.
    unsafe {
        WaitForSingleObject(child.as_raw_handle() as HANDLE, left.as_millis() as u32)
            == WAIT_OBJECT_0
    }
}

/// What a pipe has said, read by a thread that may outlive the test: a process that is not ended
/// can hold the other end.
struct Said {
    text: Arc<Mutex<Vec<u8>>>,
    reader: std::thread::JoinHandle<()>,
}

fn collect(mut pipe: impl Read + Send + 'static) -> Said {
    let text = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&text);
    let reader = std::thread::spawn(move || {
        let mut piece = [0; 65536];
        while let Ok(n @ 1..) = pipe.read(&mut piece) {
            kept.lock()
                .expect("the text")
                .extend_from_slice(&piece[..n]);
        }
    });
    Said { text, reader }
}

impl Said {
    fn finished(&self, end: Instant) -> bool {
        // SAFETY: the handle of a thread that was not joined.
        unsafe {
            let left = end.saturating_duration_since(Instant::now());
            WaitForSingleObject(
                self.reader.as_raw_handle() as HANDLE,
                left.as_millis() as u32,
            ) == WAIT_OBJECT_0
        }
    }

    fn so_far(&self) -> Vec<u8> {
        self.text.lock().expect("the text").clone()
    }
}

/// When the process started, `None` if it cannot be asked.
fn started(pid: u32) -> Option<u64> {
    // SAFETY: valid outputs; the handle is closed once.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut times: [FILETIME; 4] = std::mem::zeroed();
        let [created, exited, kernel, user] = &mut times;
        let ok = GetProcessTimes(h, created, exited, kernel, user);
        CloseHandle(h);
        let t = times[0];
        (ok != 0).then_some(u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime))
    }
}

/// `root` and what it started, and what those did, each one after who started it.
pub fn tree(root: u32) -> Vec<u32> {
    let mut all = Vec::new();
    // SAFETY: a structure of integers that carries its size; the handle is closed once.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry);
        while more != 0 {
            all.push((entry.th32ProcessID, entry.th32ParentProcessID));
            more = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
    }
    let mut found = vec![root];
    let mut seen = HashSet::from([root]);
    let mut next = 0;
    while let Some(&parent) = found.get(next) {
        next += 1;
        for &(pid, of) in &all {
            // The number of a parent that ended may be another process now, younger than the child.
            if of == parent && pid != 0 && started(pid) >= started(parent) && seen.insert(pid) {
                found.push(pid);
            }
        }
    }
    found
}

/// Ends `root` and all it started. With `ELFO_TEST_DUMPS`, what each one was doing is left there.
fn end_tree(root: u32) {
    let dumps = std::env::var_os("ELFO_TEST_DUMPS");
    // Again: one may be started while the others end.
    for turn in 0..3 {
        for pid in tree(root) {
            if let (0, Some(folder)) = (turn, &dumps) {
                dump(
                    pid,
                    &std::path::Path::new(folder).join(format!("late-{root}-{pid}.dmp")),
                );
            }
            // SAFETY: the handle is closed once.
            unsafe {
                let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
                if !h.is_null() {
                    TerminateProcess(h, ENDED);
                    CloseHandle(h);
                }
            }
        }
    }
}

/// The stacks of the process, for a debugger.
fn dump(pid: u32, to: &std::path::Path) {
    use std::os::windows::ffi::OsStrExt;
    let name: Vec<u16> = to.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: a name that ends in zero, valid handles, each closed once.
    unsafe {
        let process = OpenProcess(PROCESS_ALL_ACCESS, 0, pid);
        if process.is_null() {
            return;
        }
        let (none, file) = (std::ptr::null(), FILE_ATTRIBUTE_NORMAL);
        let empty = std::ptr::null_mut();
        let file = CreateFileW(
            name.as_ptr(),
            FILE_GENERIC_WRITE,
            0,
            none,
            CREATE_ALWAYS,
            file,
            empty,
        );
        MiniDumpWriteDump(
            process,
            pid,
            file,
            MiniDumpNormal,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
        );
        CloseHandle(file);
        CloseHandle(process);
    }
}
