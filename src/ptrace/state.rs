//! What a tracer reads and writes of a stopped thread: its registers and the memory of its process.

use super::frame::{
    CS, EFLAGS, FS_BASE, GS_BASE, ORIG_RAX, R8, R9, R10, RAX, RDI, RDX, RIP, RSI, RSP, SS,
};
use super::table::{self, FP, REGISTERS, REGS, Tracee};
use super::tracer::{get, put};
use super::watch::{self, CONTROL, STATUS};
use super::{CALL_ENDS, CALL_STARTS, EFAULT, EINVAL, EIO};
use crate::signals::SIGTRAP;
use crate::signals::delivery::{self, USER_FLAGS, XFEATURES, XSTATE};
use crate::vmaccess;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

const PEEKTEXT: u64 = 1;
const PEEKDATA: u64 = 2;
const PEEKUSER: u64 = 3;
const POKETEXT: u64 = 4;
const POKEDATA: u64 = 5;
const POKEUSER: u64 = 6;
const GETREGS: u64 = 12;
const SETREGS: u64 = 13;
const GETFPREGS: u64 = 14;
const SETFPREGS: u64 = 15;
const ARCH_PRCTL: u64 = 30;
const GETREGSET: u64 = 0x4204;
const SETREGSET: u64 = 0x4205;
const GET_SYSCALL_INFO: u64 = 0x420e;

/// The sets of registers, as notes of a core file.
const NT_PRSTATUS: u64 = 1;
const NT_PRFPREG: u64 = 2;
const NT_X86_XSTATE: u64 = 0x202;

const WORD: usize = 8;
const REGS_LEN: usize = REGISTERS * WORD;
const FXSAVE: usize = 512;
/// `struct user`: how long it is, and where the debug registers are in it.
const USER: u64 = 912;
const DEBUG: u64 = 848;
/// The end of the addresses a program may have.
const TASK_SIZE: u64 = 0x7FFF_FFFF_F000;

/// `None`: `request` is not one of these.
pub fn state(e: &Tracee, request: u64, addr: u64, data: u64) -> Option<i64> {
    let real = e.real.load(SeqCst);
    Some(match request {
        PEEKTEXT | PEEKDATA => {
            let mut word = [0; WORD];
            match vmaccess::peek(real, addr, &mut word) {
                WORD => put(data, &word),
                _ => -EIO,
            }
        }
        POKETEXT | POKEDATA => match vmaccess::poke(real, addr, &data.to_le_bytes()) {
            WORD => 0,
            _ => -EIO,
        },
        PEEKUSER => peek_user(e, addr, data),
        POKEUSER => poke_user(e, addr, data),
        GETREGS => put(data, &bytes(&e.regs)),
        SETREGS => match get::<REGS_LEN>(data) {
            Some(b) => set_registers(e, &b),
            None => -EFAULT,
        },
        GETFPREGS => put(data, &bytes(&e.fp)),
        SETFPREGS => match get::<FXSAVE>(data) {
            Some(b) => set_legacy(e, &b),
            None => -EFAULT,
        },
        GETREGSET | SETREGSET => set_of(e, request == SETREGSET, addr, data),
        GET_SYSCALL_INFO => call_info(e, addr, data),
        ARCH_PRCTL => arch(e, data, addr),
        _ => return None,
    })
}

/// `ptrace_get_syscall_info`: which stop of a system call this is, told only with
/// `PTRACE_O_TRACESYSGOOD`.
fn call_info(e: &Tracee, room: u64, to: u64) -> i64 {
    const AUDIT_ARCH_X86_64: u32 = 0xC000_003E;
    let reg = |i: usize| e.regs[i].load(SeqCst);
    let at_call = (e.info()).is_some_and(|b| {
        b[8..12] == (SIGTRAP | 0x80).to_le_bytes() && b[..4] == SIGTRAP.to_le_bytes()
    });
    let op = match e.message.load(SeqCst) {
        m @ (CALL_STARTS | CALL_ENDS) if at_call => m as u8,
        _ => 0,
    };
    let mut b = vec![op, 0, 0, 0];
    b.extend(AUDIT_ARCH_X86_64.to_le_bytes());
    let mut add = |v: u64| b.extend(v.to_le_bytes());
    add(reg(RIP));
    add(reg(RSP));
    match u64::from(op) {
        CALL_STARTS => [ORIG_RAX, RDI, RSI, RDX, R10, R8, R9]
            .into_iter()
            .for_each(|i| add(reg(i))),
        CALL_ENDS => {
            add(reg(RAX));
            b.push(u8::from((-4095..0).contains(&(reg(RAX) as i64))));
        }
        _ => {}
    }
    match put(to, &b[..b.len().min(room as usize)]) {
        0 => b.len() as i64,
        r => r,
    }
}

fn bytes(from: &[AtomicU64]) -> Vec<u8> {
    from.iter()
        .flat_map(|v| v.load(SeqCst).to_le_bytes())
        .collect()
}

fn words(from: &[u8]) -> impl Iterator<Item = u64> + '_ {
    from.as_chunks::<WORD>()
        .0
        .iter()
        .map(|b| u64::from_le_bytes(*b))
}

/// `putreg`.
fn set_register(e: &Tracee, i: usize, mut v: u64) -> i64 {
    match i {
        CS | SS if v & 3 != 3 => return -EIO,
        // ds, es, fs and gs.
        23..REGISTERS if v & 0xffff != 0 && v & 3 != 3 => return -EIO,
        FS_BASE if v >= TASK_SIZE => return -EIO,
        // The threads here have no base of their own there.
        GS_BASE if v != 0 => return -EIO,
        // They are the same in all the programs.
        CS | SS | GS_BASE | 23..REGISTERS => return 0,
        EFLAGS => {
            let kept = e.regs[i].load(SeqCst) & !u64::from(USER_FLAGS);
            v = kept | v & u64::from(USER_FLAGS);
        }
        _ => {}
    }
    e.regs[i].store(v, SeqCst);
    e.dirty.fetch_or(REGS, SeqCst);
    0
}

fn set_registers(e: &Tracee, b: &[u8]) -> i64 {
    let bad = (words(b).enumerate())
        .map(|(i, v)| set_register(e, i, v))
        .find(|&r| r != 0);
    bad.unwrap_or(0)
}

fn peek_user(e: &Tracee, at: u64, to: u64) -> i64 {
    if !at.is_multiple_of(WORD as u64) || at >= USER {
        return -EIO;
    }
    let i = at as usize / WORD;
    let v = match e.regs.get(i) {
        Some(r) => r.load(SeqCst),
        None if at >= DEBUG => {
            let n = (at - DEBUG) as usize / WORD;
            let v = e.debug[n].load(SeqCst);
            if n == STATUS { v ^ watch::RESERVED } else { v }
        }
        None => 0,
    };
    put(to, &v.to_le_bytes())
}

fn poke_user(e: &Tracee, at: u64, v: u64) -> i64 {
    if !at.is_multiple_of(WORD as u64) {
        return -EIO;
    }
    match at {
        DEBUG..USER => set_debug(e, (at - DEBUG) as usize / WORD, v),
        _ if at < REGS_LEN as u64 => set_register(e, at as usize / WORD, v),
        _ => -EIO,
    }
}

/// `ptrace_set_debugreg`.
fn set_debug(e: &Tracee, n: usize, mut v: u64) -> i64 {
    match n {
        0..4 if v >= TASK_SIZE => return -EINVAL,
        4 | 5 => return -EIO,
        STATUS => v ^= watch::RESERVED,
        CONTROL => {
            /// How long less one, by what the two high bits of a field say.
            const REST: [u64; 4] = [0, 1, 7, 3];
            // For what, in the low bits: 2 is for the ports.
            let allowed = |k: usize| match watch::field(v, k) {
                None | Some(0) => true,
                Some(f) => {
                    let place = e.debug[k].load(SeqCst);
                    f & 3 != 0 && f & 3 != 2 && place & REST[f as usize >> 2] == 0
                }
            };
            if !(0..4).all(allowed) {
                return -EINVAL;
            }
        }
        _ => {}
    }
    e.debug[n].store(v, SeqCst);
    e.dirty.fetch_or(table::DEBUG, SeqCst);
    0
}

/// `PTRACE_ARCH_PRCTL`.
fn arch(e: &Tracee, code: u64, addr: u64) -> i64 {
    const SET_GS: u64 = 0x1001;
    const SET_FS: u64 = 0x1002;
    const GET_FS: u64 = 0x1003;
    const GET_GS: u64 = 0x1004;
    let set = |i: usize| match set_register(e, i, addr) {
        0 => 0,
        _ => -super::EPERM,
    };
    match code {
        SET_GS => set(GS_BASE),
        SET_FS => set(FS_BASE),
        GET_FS => put(addr, &e.regs[FS_BASE].load(SeqCst).to_le_bytes()),
        GET_GS => put(addr, &e.regs[GS_BASE].load(SeqCst).to_le_bytes()),
        _ => -EINVAL,
    }
}

/// The bits of MXCSR that may be set.
const MXCSR: u32 = 0xFFFF;

fn mxcsr(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[24], b[25], b[26], b[27]])
}

fn set_legacy(e: &Tracee, b: &[u8]) -> i64 {
    if mxcsr(b) & !MXCSR != 0 {
        return -EINVAL;
    }
    for (to, v) in e.fp.iter().zip(words(b)) {
        to.store(v, SeqCst);
    }
    e.dirty.fetch_or(FP, SeqCst);
    0
}

/// How much of the state of `xsave` there is, and which parts.
fn extended() -> (usize, u64) {
    if delivery::has_avx() {
        (XSTATE, XFEATURES)
    } else {
        (FXSAVE + 64, XFEATURES & 3)
    }
}

fn get_extended(e: &Tracee) -> Vec<u8> {
    let (len, parts) = extended();
    let mut b = bytes(&e.fp);
    b.resize(FXSAVE + 64, 0);
    b.extend_from_slice(&bytes(&e.high));
    b.truncate(len);
    // `xfeatures` of the software, where the hardware has nothing, and the header.
    b[464..472].copy_from_slice(&parts.to_le_bytes());
    b[FXSAVE..FXSAVE + 8].copy_from_slice(&parts.to_le_bytes());
    b
}

fn set_extended(e: &Tracee, b: &mut [u8]) -> i64 {
    const X87: u64 = 1;
    const SSE: u64 = 2;
    let (len, parts) = extended();
    if b.len() != len {
        return -EFAULT;
    }
    let header: Vec<u64> = words(&b[FXSAVE..FXSAVE + 64]).collect();
    let has = header[0];
    if has & !parts != 0 || header[1..].iter().any(|&v| v != 0) {
        return -EINVAL;
    }
    // What is not there is as when the processor starts.
    if has & X87 == 0 {
        b[..24].fill(0);
        b[..2].copy_from_slice(&0x37Fu16.to_le_bytes());
        b[32..160].fill(0);
    }
    if has & SSE == 0 {
        b[160..416].fill(0);
    }
    if has & 4 == 0 {
        b[FXSAVE + 64..].fill(0);
    }
    b[464..FXSAVE].fill(0);
    let r = set_legacy(e, &b[..FXSAVE]);
    if r == 0 {
        for (to, v) in e.high.iter().zip(words(&b[FXSAVE + 64..])) {
            to.store(v, SeqCst);
        }
    }
    r
}

/// `PTRACE_GETREGSET` and `PTRACE_SETREGSET`, with an `iovec` of the tracer at `vector`.
fn set_of(e: &Tracee, write: bool, kind: u64, vector: u64) -> i64 {
    let Some(v) = get::<16>(vector) else {
        return -EFAULT;
    };
    let mut parts = words(&v);
    let (base, len) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    let whole = match kind {
        NT_PRSTATUS => REGS_LEN,
        NT_PRFPREG => FXSAVE,
        NT_X86_XSTATE => extended().0,
        _ => return -EINVAL,
    };
    if !len.is_multiple_of(WORD as u64) {
        return -EINVAL;
    }
    let n = len.min(whole as u64) as usize;
    let r = if write {
        let mut b = vec![0; n];
        if vmaccess::peek(std::process::id(), base, &mut b) < n {
            return -EFAULT;
        }
        match kind {
            NT_PRSTATUS => set_registers(e, &b),
            NT_PRFPREG if n < whole => -EINVAL,
            NT_PRFPREG => set_legacy(e, &b),
            _ => set_extended(e, &mut b),
        }
    } else {
        let b = match kind {
            NT_PRSTATUS => bytes(&e.regs),
            NT_PRFPREG => bytes(&e.fp),
            _ => get_extended(e),
        };
        put(base, &b[..n])
    };
    if r != 0 {
        return r;
    }
    put(vector + WORD as u64, &(n as u64).to_le_bytes())
}
