//! The program's own bytes where others were written over them, for who looks at the code from
//! outside (`ptrace`): what each window had, and where a place inside one is in its stub.

use super::{
    Code, GRAN, INT3, Instruction, JMP_LEN, Patched, STUB_MAX, align_down, em_stub, instructions,
    original,
};
use crate::mm;
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

/// The code patched all at once: where it is, its length, and what was done to it.
static WHOLE: RwLock<Vec<(u64, u64, Arc<Patched>)>> = RwLock::new(Vec::new());
/// What is in a window now, and what was.
type Bytes = (Vec<u8>, Vec<u8>);
/// The windows made one by one.
static ALONE: RwLock<BTreeMap<u64, Bytes>> = RwLock::new(BTreeMap::new());

/// Memory as it is, which must be readable: nothing is made ready for it, as `mem` would.
fn raw<'a>(at: u64, len: usize) -> &'a [u8] {
    // SAFETY: the callers see to it.
    unsafe { std::slice::from_raw_parts(at as *const u8, len) }
}

/// Bytes of the program that changed.
#[derive(Clone)]
pub struct Window {
    pub ip: u64,
    pub was: Vec<u8>,
    now: Vec<u8>,
}

impl Window {
    pub fn end(&self) -> u64 {
        self.ip + self.was.len() as u64
    }

    /// Where the `syscall` it was made for is, if that is what for.
    pub fn call(&self) -> Option<u64> {
        let i = instructions(&self.was, self.ip).find(|i| i.code() == Code::Syscall)?;
        (i.next_ip() <= self.end()).then_some(i.ip())
    }

    /// Is it an int3 in the place of the instruction, with nothing more?
    pub fn traps(&self) -> bool {
        self.now[0] == INT3
    }

    /// The stub it leads to.
    fn stub(&self) -> Option<u64> {
        let i = instructions(&self.now, self.ip).next()?;
        (i.code() == Code::Jmp_rel32_64).then(|| i.near_branch_target())
    }

    /// Where the stub has what comes after the call, right before the jump back.
    fn suffix(&self, stub: u64) -> Option<u64> {
        let back = instructions(stub_code(stub), stub)
            .take_while(|i| !i.is_invalid())
            .find(|i| i.code() == Code::Jmp_rel32_64 && i.near_branch_target() == self.end())?;
        Some(back.ip() - (self.end() - (self.call()? + 2)))
    }

    /// Does the memory still have what was written over it? The program, or another mapping, may
    /// have changed it since.
    fn holds(&self) -> bool {
        mm::readable(self.ip) && mm::readable(self.end() - 1) && {
            raw(self.ip, self.now.len()) == self.now
        }
    }
}

/// The `len` bytes at `addr` are as `patched` says.
pub(super) fn whole(addr: u64, len: usize, patched: &Arc<Patched>) {
    let end = addr + len as u64;
    if let Ok(mut w) = WHOLE.write() {
        w.retain(|&(at, n, _)| at >= end || at + n <= addr);
        w.push((addr, len as u64, patched.clone()));
    }
}

/// The bytes `was` at `ip` are now `now`.
pub fn alone(ip: u64, was: Vec<u8>, now: Vec<u8>) {
    if let Ok(mut a) = ALONE.write() {
        a.insert(ip, (now, was));
    }
}

/// execve: the code of the old program is gone, except in these ranges.
pub fn keep(ranges: &[(u64, u64)]) {
    let stays = |at: u64| ranges.iter().any(|&(a, b)| (a..b).contains(&at));
    if let (Ok(mut w), Ok(mut a)) = (WHOLE.write(), ALONE.write()) {
        w.retain(|w| stays(w.0));
        a.retain(|&at, _| stays(at));
    }
}

/// The windows with some byte in `a..b`, in order.
pub fn windows(a: u64, b: u64) -> Vec<Window> {
    let mut out = Vec::new();
    let mut add = |ip: u64, was: &[u8], now: &[u8]| {
        if ip < b && ip + was.len() as u64 > a {
            out.push(Window {
                ip,
                was: was.to_vec(),
                now: now.to_vec(),
            });
        }
    };
    if let Ok(w) = WHOLE.read() {
        for (addr, _, p) in w.iter().filter(|w| w.0 < b && w.0 + w.1 > a) {
            let mut from = 0;
            for &(at, n) in &p.writes {
                let part = from..from + n as usize;
                from = part.end;
                add(addr + u64::from(at), &p.was[part.clone()], &p.bytes[part]);
            }
        }
    }
    if let Ok(l) = ALONE.read() {
        for (&ip, (now, was)) in l.range(a.saturating_sub(STUB_MAX as u64)..b) {
            add(ip, was, now);
        }
    }
    out.retain(Window::holds);
    out.sort_by_key(|w| w.ip);
    out
}

/// The code of a stub from `at` on. What follows the last one of a block is zeros.
fn stub_code(at: u64) -> &'static [u8] {
    let rest = align_down(at, GRAN) + GRAN - at;
    raw(at, rest.min(STUB_MAX as u64 + JMP_LEN) as usize)
}

/// Where `rip`, which may be in a stub, is in the program's code. In the middle of the system call
/// that the stub does, it is right after it.
pub fn guest(rip: u64) -> u64 {
    if !em_stub(rip) {
        return rip;
    }
    let mut at = rip;
    while let Some(to) = instructions(stub_code(at), at)
        .take_while(|i| !i.is_invalid())
        .find(|i| i.code() == Code::Jmp_rel32_64)
        .map(|i| i.near_branch_target())
        .filter(|&to| em_stub(to))
    {
        at = to;
    }
    let place = || {
        let ip = original(at, 0)?.0;
        let w = windows(ip, ip + 1).into_iter().find(|w| w.ip == ip)?;
        let (call, stub) = (w.call()?, w.stub()?);
        if rip <= stub + (call - ip) {
            return Some(ip + (rip - stub));
        }
        let last = w.suffix(stub)?;
        Some(call + 2 + rip.saturating_sub(last))
    };
    place().unwrap_or(rip)
}

/// Where the program goes on for it to be at `rip`: inside a window there is another code. Where
/// that has no such place, the bytes of the window are put back.
pub fn enter(rip: u64) -> u64 {
    let Some(w) = (windows(rip, rip + 1).into_iter()).find(|w| w.ip < rip) else {
        return rip;
    };
    let place = || {
        let (call, stub) = (w.call()?, w.stub()?);
        match rip {
            _ if rip <= call => Some(stub + (rip - w.ip)),
            _ if rip == call + 1 => None,
            _ => Some(w.suffix(stub)? + (rip - (call + 2))),
        }
    };
    place().unwrap_or_else(|| {
        mm::outside::undo(rip);
        rip
    })
}
/// An instruction that became an int3 with nothing else, for [`alone`].
pub(super) fn trapped(ins: &Instruction, was: Vec<u8>) {
    let mut now = vec![super::NOP; was.len()];
    now[0] = INT3;
    alone(ins.ip(), was, now);
}
