//! A job object that ends a process with all it started: a build given up by its client, a hook
//! past its time.

use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Console::GetConsoleCP;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtResumeProcess(process: HANDLE) -> i32;
}

pub struct Job(HANDLE);

// SAFETY: a job handle is used from any thread.
unsafe impl Send for Job {}
// SAFETY: as above.
unsafe impl Sync for Job {}

impl Job {
    pub fn of(child: &Child) -> Job {
        // SAFETY: the child's handle is open for as long as `child`; the job is ours.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            AssignProcessToJobObject(job, child.as_raw_handle());
            Job(job)
        }
    }

    /// Starts the command inside a job of its own: nothing it starts is left outside.
    pub fn spawn(command: &mut Command) -> std::io::Result<(Child, Job)> {
        let mut flags = CREATE_SUSPENDED;
        // With no console (a detached container) Windows would open one for the program, with a
        // window; when that console fails or is closed, the program ends with
        // STATUS_CONTROL_C_EXIT. It gets one with no window, which what it starts shares.
        // SAFETY: no preconditions.
        if unsafe { GetConsoleCP() } == 0 {
            flags |= CREATE_NO_WINDOW;
        }
        let child = command.creation_flags(flags).spawn()?;
        let job = Job::of(&child);
        // SAFETY: the handle of the child just started, suspended.
        unsafe { NtResumeProcess(child.as_raw_handle()) };
        Ok((child, job))
    }

    pub fn end(&self) {
        // SAFETY: the handle is open until the drop.
        unsafe { TerminateJobObject(self.0, 1) };
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: closed once.
        unsafe { CloseHandle(self.0) };
    }
}
