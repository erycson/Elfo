//! `process_vm_readv` and `process_vm_writev`. Unlike `ptrace`, they honour the page protections,
//! and those of the program are not always the ones Windows has: memory only reserved until used,
//! or writable and executable and closed for writing while it runs. What may be accessed is
//! decided by the mappings of the process that owns the memory, which makes it ready; the bytes
//! then move with `Nt*VirtualMemory`, which never lifts a protection (`WriteProcessMemory` does).
//!
//! Another process is asked on a pipe, which it starts to serve when first rung. A stopped one
//! cannot answer: then the protections Windows has decide, which never let more be written than
//! the program may write. What Windows has closed and the program has not (the memory above) is
//! `EFAULT` there.

use crate::{mm, peer, threads, tree};
use std::ffi::c_void;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtReadVirtualMemory(
        process: HANDLE,
        base: *const c_void,
        buffer: *mut c_void,
        size: usize,
        done: *mut usize,
    ) -> i32;
    fn NtWriteVirtualMemory(
        process: HANDLE,
        base: *mut c_void,
        buffer: *const c_void,
        size: usize,
        done: *mut usize,
    ) -> i32;
}

/// How much moves at a time.
const CHUNK: usize = 64 << 10;
/// Another thread of the owner may close a page again, by running it, between it being made ready
/// and the copy: how many times a piece is tried.
const TRIES: usize = 16;
/// How long another process has to answer for its memory.
const ANSWER: Duration = Duration::from_secs(2);

/// The process whose memory is the other side.
struct Target {
    handle: HANDLE,
    /// `None` for this process itself.
    other: Option<u32>,
}

impl Target {
    /// How many of the `len` bytes at `addr` may be read (or written), made ready.
    fn reach(&self, addr: u64, len: usize, write: bool) -> usize {
        match self.other {
            None => mm::reach(addr, len as u64, write) as usize,
            Some(pid) => ask(pid, addr, len, write),
        }
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        if self.other.is_some() {
            // SAFETY: opened in `copy`.
            unsafe { CloseHandle(self.handle) };
        }
    }
}

fn pipe(pid: u32) -> String {
    format!("memory-{pid}")
}

/// Another process rang: from now on this one answers for its memory.
pub fn serve() {
    peer::serve(&pipe(std::process::id()), |asked| {
        let Ok(asked) = <[u8; 17]>::try_from(asked) else {
            return Vec::new();
        };
        let number = |at: usize| u64::from_le_bytes(asked[at..at + 8].try_into().expect("8"));
        // Fork waits for it: the lock of the memory must not be cloned while held.
        let _p = threads::port_host();
        mm::reach(number(0), number(8), asked[16] != 0)
            .to_le_bytes()
            .to_vec()
    });
}

/// [`mm::reach`] in process `pid`. Without an answer the whole length: Windows decides.
fn ask(pid: u32, addr: u64, len: usize, write: bool) -> usize {
    let mut request = [0u8; 17];
    request[..8].copy_from_slice(&addr.to_le_bytes());
    request[8..16].copy_from_slice(&(len as u64).to_le_bytes());
    request[16] = u8::from(write);
    let start = Instant::now();
    threads::run_blocking(|| {
        loop {
            // Looked at before asking: a suspended process takes the question and does not
            // answer until it goes on.
            if tree::record(pid).is_none_or(|(_, stopped)| stopped) || start.elapsed() > ANSWER {
                return len;
            }
            if let Ok(reply) = peer::ask(&pipe(pid), &request)
                && let Ok(reply) = <[u8; 8]>::try_from(reply)
            {
                return (u64::from_le_bytes(reply) as usize).min(len);
            }
            tree::ring_for_memory(pid);
            std::thread::sleep(Duration::from_millis(1));
        }
    })
}

/// Copies `buffer.len()` bytes at most from `from` in one process to `to` in another; returns how
/// many got there.
fn transfer(from: (HANDLE, u64), to: (HANDLE, u64), buffer: &mut [u8]) -> usize {
    let (mut read, mut written) = (0, 0);
    // SAFETY: the kernel checks both guest ranges; `buffer` has the length asked for.
    unsafe {
        NtReadVirtualMemory(
            from.0,
            from.1 as *const c_void,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut read,
        );
        if read != 0 {
            NtWriteVirtualMemory(
                to.0,
                to.1 as *mut c_void,
                buffer.as_ptr().cast(),
                read,
                &mut written,
            );
        }
    }
    written
}

/// Between the `local` vectors (in this process) and `remote` (in process `pid`). What Linux
/// returns: the bytes moved up to the first that may not be accessed, or `EFAULT` if none were.
pub fn copy(pid: u32, local: &[(u64, usize)], remote: &[(u64, usize)], write: bool) -> i64 {
    // SAFETY: a pseudo handle.
    let own = unsafe { GetCurrentProcess() };
    let target = if pid == std::process::id() {
        Target {
            handle: own,
            other: None,
        }
    } else {
        let access = PROCESS_VM_READ | PROCESS_VM_WRITE | PROCESS_VM_OPERATION;
        // SAFETY: pid checked by the caller; `Target` closes the handle.
        let handle = unsafe { OpenProcess(access, 0, pid) };
        if handle.is_null() {
            return -crate::sys::errno::EPERM;
        }
        Target {
            handle,
            other: Some(pid),
        }
    };
    let (mut i, mut j, mut a, mut b, mut total) = (0, 0, 0usize, 0usize, 0usize);
    let mut buffer = vec![0u8; CHUNK];
    while i < local.len() && j < remote.len() {
        let n = (local[i].1 - a).min(remote[j].1 - b).min(CHUNK);
        let (l, r) = (local[i].0 + a as u64, remote[j].0 + b as u64);
        let mut moved = 0;
        for _ in 0..TRIES {
            if n == 0 {
                break;
            }
            let far = target.reach(r, n, write);
            let m = mm::reach(l, far as u64, !write) as usize;
            let (near, far) = ((own, l), (target.handle, r));
            let (from, to) = if write { (near, far) } else { (far, near) };
            moved = if m == 0 {
                0
            } else {
                transfer(from, to, &mut buffer[..m])
            };
            // A shorter piece is as far as it goes; a failed copy of it is tried again.
            if moved == m {
                break;
            }
        }
        total += moved;
        if moved < n {
            return if total == 0 {
                -crate::sys::errno::EFAULT
            } else {
                total as i64
            };
        }
        a += n;
        b += n;
        if a == local[i].1 {
            (i, a) = (i + 1, 0);
        }
        if b == remote[j].1 {
            (j, b) = (j + 1, 0);
        }
    }
    total as i64
}
