//! The memory as a tracer sees it and writes to it (`access_process_vm` with `FOLL_FORCE`): what the
//! program may do with a page does not matter, and its code has the bytes it had before the loader
//! changed them.

use super::{
    Obj, PAGE, PROT_WRITE, State, close, drop_gates, em_rwx, has_view, protection, put,
    raw_suspects, readable, ready, runs, state,
};
use crate::rewrite::plain::{self, Window};
use crate::{section, veh};
use iced_x86::{Decoder, DecoderOptions};
use windows_sys::Win32::System::Memory::{
    PAGE_EXECUTE_READ, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY,
};

/// Length of a `syscall`.
const CALL: u64 = 2;

/// The program's memory, or the loader's, as it is, already seen to be readable.
fn raw<'a>(at: u64, len: usize) -> &'a [u8] {
    // SAFETY: the callers see to it.
    unsafe { std::slice::from_raw_parts(at as *const u8, len) }
}

/// How many of the `len` bytes at `addr` are of the program and, to be written, may ever change.
fn there(addr: u64, len: u64, write: bool) -> u64 {
    let end = addr.saturating_add(len);
    state(|st| {
        let mut at = addr;
        while at < end {
            let Some((_, v)) = st.vmas.range(..=at).next_back().filter(|(_, v)| v.end > at) else {
                break;
            };
            let shared = matches!(&v.obj, Obj::File(m) if m.shared);
            if write && shared && v.prot & PROT_WRITE == 0 {
                break;
            }
            at = v.end;
        }
        at.min(end) - addr
    })
}

/// The parts of `[a, b)` in each page.
fn pages(a: u64, b: u64) -> impl Iterator<Item = (u64, u64, u64)> {
    let first = a & !(PAGE - 1);
    (first..b)
        .step_by(PAGE as usize)
        .map(move |p| (p, a.max(p), b.min(p + PAGE)))
}

/// Is `page` in a mapping of a file, after its end?
fn beyond(st: &State, page: u64) -> bool {
    let v = st.vmas.range(..=page).next_back().map(|(_, v)| v);
    v.is_some_and(|v| matches!(v.obj, Obj::File(_))) && !has_view(st, page)
}

/// Copies the memory at `addr` to `out`; returns how many bytes there were.
pub fn peek(addr: u64, out: &mut [u8]) -> usize {
    let have = there(addr, out.len() as u64, false);
    ready(addr, have as usize, false);
    let end = addr + have;
    state(|st| {
        let mut done = 0;
        for (page, a, b) in pages(addr, end) {
            let to = &mut out[done..][..(b - a) as usize];
            match protection(page) {
                0 if beyond(st, page) => break,
                0 => to.fill(0),
                PAGE_NOACCESS => {
                    if section::protect(page, PAGE, PAGE_READONLY).is_err() {
                        break;
                    }
                    to.copy_from_slice(raw(a, to.len()));
                    let _ = section::protect(page, PAGE, PAGE_NOACCESS);
                }
                _ => to.copy_from_slice(raw(a, to.len())),
            }
            done += to.len();
        }
        let end = addr + done as u64;
        let mut set = |at: u64, byte: u8| {
            if (addr..end).contains(&at) {
                out[(at - addr) as usize] = byte;
            }
        };
        for w in plain::windows(addr, end) {
            for (at, &byte) in (w.ip..).zip(&w.was) {
                set(at, byte);
            }
        }
        for &at in st.jit.range(addr..end) {
            set(at, 0x0F);
        }
        done
    })
}

/// Has the loader changed something in the `len` bytes at `addr`?
pub fn changed(addr: u64, len: u64) -> bool {
    let end = addr.saturating_add(len);
    state(|st| st.jit.range(addr..end).next().is_some()) || !plain::windows(addr, end).is_empty()
}

/// Writes `data` at `addr`; returns how many bytes could be.
pub fn poke(addr: u64, data: &[u8]) -> usize {
    let have = there(addr, data.len() as u64, true);
    ready(addr, have as usize, true);
    let end = addr + have;
    let mut done = 0;
    state(|st| {
        st.images.retain(|i| !i.code_overlaps(addr, end));
        let mut touched = Vec::new();
        for w in plain::windows(addr, end) {
            if expose(st, &w).is_err() {
                return;
            }
            touched.extend([w.ip, w.end() - 1]);
        }
        let near = addr.saturating_sub(CALL - 1);
        for p in super::points_in(st, near, end) {
            st.jit.remove(&p);
            veh::remove_site(p);
            if put(st, p, 0x0F).is_err() {
                return;
            }
            touched.push(p);
        }
        for (page, a, b) in pages(addr, end) {
            let from = &data[done..][..(b - a) as usize];
            let before = protection(page);
            if before == 0 || !write(st, a, from) {
                break;
            }
            done += from.len();
            if runs(st, page) {
                touched.push(page);
            } else if !matches!(before, PAGE_READWRITE | PAGE_WRITECOPY) {
                let _ = section::protect(page, PAGE, before);
            }
        }
        // The byte before may make a `syscall` with the first one.
        if addr.is_multiple_of(PAGE) && done != 0 && runs(st, addr - 1) && readable(addr - 1) {
            touched.push(addr - 1);
        }
        reopen(st, touched);
    });
    done
}

/// Writes in one page, which is left writable.
fn write(st: &mut State, at: u64, data: &[u8]) -> bool {
    let ready = protection(at) == PAGE_READWRITE;
    if data.is_empty() || !ready && put(st, at, data[0]).is_err() {
        return false;
    }
    // SAFETY: in a page that can be written to, in one piece.
    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), at as *mut u8, data.len()) };
    true
}

/// The pages of these addresses, whose code was written to, may run again.
fn reopen(st: &mut State, mut at: Vec<u64>) {
    for at in &mut at {
        *at &= !(PAGE - 1);
    }
    at.sort_unstable();
    at.dedup();
    // The next program takes the image from its file.
    st.images
        .retain(|i| !at.iter().any(|&p| i.overlaps(p, p + PAGE)));
    at.retain(|&p| !em_rwx(st, p));
    for page in at {
        drop_gates(st, page, page + PAGE);
        let suspects = raw_suspects(st, page);
        let closed = section::protect(page, PAGE, PAGE_EXECUTE_READ).is_ok()
            && (suspects.is_empty() || close(st, &suspects).is_ok());
        if !closed {
            eprintln!("[loader] a page of code could not be protected");
            std::process::abort();
        }
    }
}

/// Puts the program's bytes back in the window, but for the `syscall` it is for, which traps in its
/// place. The pages are left writable.
fn expose(st: &mut State, w: &Window) -> Result<(), i64> {
    for (at, &byte) in (w.ip..).zip(&w.was) {
        put(st, at, byte)?;
    }
    veh::remove_site(w.ip);
    if let Some(call) = w.call() {
        let ins = Decoder::with_ip(64, &[0x0F, 0x05], call, DecoderOptions::NONE).decode();
        veh::add_sites(vec![ins]);
        st.jit.insert(call);
        put(st, call, 0xCC)?;
    }
    Ok(())
}

/// Has the program's own instructions at `rip`, one after another, in place of what leads to a stub.
pub fn undo(rip: u64) {
    state(|st| {
        for w in plain::windows(rip, rip + 1) {
            if w.traps() {
                continue;
            }
            if expose(st, &w).is_ok() {
                reopen(st, vec![w.ip, w.end() - 1]);
            }
        }
    });
}
