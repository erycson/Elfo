//! `process_vm_readv` and `process_vm_writev`. Unlike `ptrace`, they honour the page protections,
//! and those of the program are not always the ones Windows has: memory only reserved until used,
//! or writable and executable and closed for writing while it runs. What may be accessed is
//! decided by the mappings of the process that owns the memory, which makes it ready; the bytes
//! then move with `Nt*VirtualMemory`, which never lifts a protection (`WriteProcessMemory` does).
//!
//! A tracer goes past the protections ([`peek`], [`poke`]): there the owner itself moves the bytes.
//!
//! Another process is asked on a pipe, which it starts to serve when first rung. One stopped by a
//! signal answers too: only the threads of the program stop.

use crate::{
    mm::{self, outside},
    peer, threads,
};
use std::ffi::c_void;
use std::time::Duration;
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
/// How long another process has to answer for its memory. One that does not in all this time (its
/// container is paused) has none.
const ANSWER: Duration = Duration::from_secs(10);

/// The process whose memory is the other side.
struct Target {
    handle: HANDLE,
    /// `None` for this process itself.
    other: Option<u32>,
}

impl Target {
    /// How many of the `len` bytes at `addr` may be read (or written), made ready, and whether
    /// they are code that the loader changed.
    fn reach(&self, addr: u64, len: usize, write: bool) -> (usize, bool) {
        match self.other {
            None => (mm::reach(addr, len as u64, write) as usize, false),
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

/// What is asked: an address, a length, one of these and, for the last, what to write.
const REACH_READ: u8 = 0;
const REACH_WRITE: u8 = 1;
const PEEK: u8 = 2;
const POKE: u8 = 3;
const HEAD: usize = 17;

/// Another process rang: from now on this one answers for its memory. False
/// if it cannot.
pub fn serve() -> bool {
    peer::serve(&pipe(std::process::id()), |asked| {
        let Some((head, data)) = asked.split_first_chunk::<HEAD>() else {
            return Vec::new();
        };
        let number = |at: usize| u64::from_le_bytes(head[at..at + 8].try_into().expect("8"));
        let (addr, len) = (number(0), number(8));
        // Fork waits for it: the lock of the memory must not be cloned while held.
        let _p = threads::port_host();
        match head[16] {
            PEEK => {
                let mut out = vec![0; (len as usize).min(CHUNK)];
                let n = outside::peek(addr, &mut out);
                out.truncate(n);
                out
            }
            POKE => (outside::poke(addr, data) as u64).to_le_bytes().to_vec(),
            write => {
                let n = mm::reach(addr, len, write == REACH_WRITE);
                let changed = write == REACH_READ && outside::changed(addr, n);
                let mut out = n.to_le_bytes().to_vec();
                out.push(u8::from(changed));
                out
            }
        }
    })
}

fn send(pid: u32, addr: u64, len: usize, what: u8, data: &[u8]) -> Option<Vec<u8>> {
    let mut request = Vec::with_capacity(HEAD + data.len());
    request.extend_from_slice(&addr.to_le_bytes());
    request.extend_from_slice(&(len as u64).to_le_bytes());
    request.push(what);
    request.extend_from_slice(data);
    threads::run_blocking(|| peer::ask_process(pid, &pipe(pid), &request, ANSWER))
}

/// [`mm::reach`] in process `pid`, and whether the loader changed something there.
fn ask(pid: u32, addr: u64, len: usize, write: bool) -> (usize, bool) {
    let what = if write { REACH_WRITE } else { REACH_READ };
    let reply = send(pid, addr, len, what, &[]);
    let Some(reply) = reply.and_then(|r| <[u8; 9]>::try_from(r).ok()) else {
        return (0, false);
    };
    let n = u64::from_le_bytes(reply[..8].try_into().expect("8"));
    ((n as usize).min(len), reply[8] != 0)
}

/// The memory of process `pid` at `addr` as its program has it, whatever the protection. Returns
/// how many bytes there were.
pub fn peek(pid: u32, addr: u64, out: &mut [u8]) -> usize {
    let mut done = 0;
    for part in out.chunks_mut(CHUNK) {
        let at = addr.wrapping_add(done as u64);
        let n = if pid == std::process::id() {
            outside::peek(at, part)
        } else {
            let got = send(pid, at, part.len(), PEEK, &[]).unwrap_or_default();
            let n = got.len().min(part.len());
            part[..n].copy_from_slice(&got[..n]);
            n
        };
        done += n;
        if n < part.len() {
            break;
        }
    }
    done
}

/// Writes `data` there. Returns how many bytes could be.
pub fn poke(pid: u32, addr: u64, data: &[u8]) -> usize {
    let mut done = 0;
    for part in data.chunks(CHUNK) {
        let at = addr.wrapping_add(done as u64);
        let n = if pid == std::process::id() {
            outside::poke(at, part)
        } else {
            send(pid, at, part.len(), POKE, part)
                .and_then(|r| <[u8; 8]>::try_from(r).ok())
                .map_or(0, |r| u64::from_le_bytes(r) as usize)
        };
        done += n;
        if n < part.len() {
            break;
        }
    }
    done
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

/// Writes `data` at `to`; returns how much got there.
fn transfer_in(data: &[u8], to: (HANDLE, u64)) -> usize {
    let mut written = 0;
    // SAFETY: the kernel checks the guest range.
    unsafe {
        NtWriteVirtualMemory(
            to.0,
            to.1 as *mut c_void,
            data.as_ptr().cast(),
            data.len(),
            &mut written,
        );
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
            let (far, changed) = target.reach(r, n, write);
            let m = mm::reach(l, far as u64, !write) as usize;
            let (near, far) = ((own, l), (target.handle, r));
            let (from, to) = if write { (near, far) } else { (far, near) };
            moved = if m == 0 {
                0
            } else if changed {
                let n = peek(pid, r, &mut buffer[..m]);
                transfer_in(&buffer[..n], (own, l))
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
