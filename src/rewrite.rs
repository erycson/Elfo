//! Linear disassembly (iced-x86) and rewriting of the executable sections.
//!
//! Three ways of handling an instruction:
//! - `syscall` (0F 05) becomes int3 + nop (2 bytes). The VEH executes the syscall (slow path).
//! - Syscall trampoline: a window of linear instructions (>= 5 bytes) ending in the
//!   `syscall` becomes `jmp rel32` to a stub. The stub runs the copy of the window (which leaves the
//!   number in rax), calls `sys::fast` and returns. It works for any syscall number.
//! - fs trampoline: an `fs:[base + index*scale + disp]` access becomes `jmp` to a stub. The stub
//!   saves a free register, reads the fs base from the TEB (`gs:[0x28]`, per thread), redoes the
//!   access with that base in place of the segment and restores the register. It does not touch the
//!   flags. An access shorter than the `jmp` takes the linear instructions after it along. What is
//!   left (branch targets in the way, stack instructions) stays as int3 (the VEH emulates them).
//!
//! A window is only used if none of its instructions branches or uses RIP-relative addressing, and if no
//! jump target falls inside it after the start. Otherwise, int3.
//!
//! Only bytes on instruction boundaries are changed, so 0F 05 inside an
//! immediate or displacement is not mistaken for a syscall. Constants kept among the code
//! (OpenSSL's table of P-256 points) are left alone too: they read as invalid instructions,
//! and nothing between two of those is changed (see [`among_constants`]).
//!
//! Limitation: an indirect jump (jmp/call through a register or memory) has no known target,
//! so it is not checked. musl's code does not generate that pattern in the middle of a window.

use crate::elf::{Elf, Functions, PF_X};
use crate::fsemu::{self, TEB_FS_OFF};
use crate::scans::{self, Found};
use crate::section;
use crate::signals::delivery;
use crate::{elf_image, mem, mm, process, trace};
use iced_x86::{
    Code, Decoder, DecoderOptions, Encoder, FlowControl, Instruction, InstructionInfoFactory,
    MemoryOperand, Mnemonic, OpKind, Register,
};
use std::cell::OnceCell;
use std::sync::{Arc, Mutex};
use std::{env, ptr, slice};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
};

pub mod built;

const INT3: u8 = 0xCC;
const NOP: u8 = 0x90;
const PAGE: u64 = 0x1000;
const GRAN: u64 = 0x10000;
/// Size reserved per stub (the body plus the jmp back fits with room to spare).
const STUB_MAX: usize = 256;
/// Environment variable that turns the trampolines off (to compare against the VEH path).
const VAR_WITHOUT_TRAMP: &str = "ELFO_NO_TRAMP";
/// Minimum bytes to hold `jmp rel32`.
const JMP_LEN: u64 = 5;
/// Registers the fs trampoline may use as a temporary base (never rsp/rbp).
const SCRATCH: [Register; 10] = [
    Register::R11,
    Register::R10,
    Register::R9,
    Register::R8,
    Register::RDI,
    Register::RSI,
    Register::RDX,
    Register::RCX,
    Register::RBX,
    Register::RAX,
];

/// An instruction that becomes a `jmp` to a stub. The window `ip..ret` is replaced.
#[derive(Clone)]
struct Tramp {
    /// Start of the window (where the jmp goes).
    ip: u64,
    /// End of the window: the instruction after the original, where the stub returns.
    ret: u64,
    /// Stub body, without the final jmp.
    body: Vec<u8>,
    /// RIP-relative instructions copied into the body, whose displacement depends on where the
    /// stub ends up.
    relative: Vec<Relative>,
    /// The original instruction, to fall back to int3 if the trampoline cannot be installed.
    sys: Instruction,
}

/// A RIP-relative instruction inside a stub body.
#[derive(Clone, Copy)]
struct Relative {
    /// Where its 32-bit displacement is, and where the instruction ends, in the body.
    disp: usize,
    end: usize,
    /// The address it refers to.
    target: u64,
}

/// Scan result: what becomes int3 and what becomes a trampoline.
#[derive(Default)]
struct Scan {
    traps: Vec<Instruction>,
    tramps: Vec<Tramp>,
}

/// Instructions of `code` (loaded at `ip0`) that need int3.
#[cfg(test)]
pub fn sites_in(code: &[u8], ip0: u64) -> Vec<Instruction> {
    scan(code, ip0).traps
}

/// Code already patched in this process or in one it was forked from (the rest of the container's
/// is in [`built`]): what a `fork` child `exec`ing a program with the same libraries needs, without decoding the code or building the stubs again.
/// Everything in it is relative, so it serves at any address where the stubs keep their distance.
static BUILT: Mutex<Vec<(Key, Arc<Patched>)>> = Mutex::new(Vec::new());
/// Enough for the libraries of the programs a shell script runs one after another.
const BUILT_KEPT: usize = 512;
/// Hash (or [`Origin`]) and length of the code.
type Key = ([u64; 2], usize);

struct Patched {
    /// Where the code was when it was patched.
    addr: u64,
    /// The stub block, as a distance from the code, and its bytes.
    delta: u64,
    stubs: Vec<u8>,
    /// The bytes written over the code: (offset, length), and all of them in a row.
    writes: Vec<(u32, u32)>,
    bytes: Vec<u8>,
    /// The int3 points, at the addresses of `addr`.
    sites: Vec<Instruction>,
}

impl Patched {
    /// Patches the code at `addr`, the same bytes this was built from. `None`, with nothing
    /// changed, if the place of the stubs is taken.
    fn apply(&self, addr: u64) -> Option<Vec<Instruction>> {
        let pool = addr.wrapping_add(self.delta);
        let len = self.stubs.len() as u64;
        if !mm::reserve_at(pool, len) {
            return None;
        }
        mm::commit_rw(pool, len).ok()?;
        // SAFETY: the block just committed RW.
        unsafe { mem::slice_mut(pool, self.stubs.len()) }.copy_from_slice(&self.stubs);
        let mut old = 0u32;
        // SAFETY: the same block.
        let ok =
            unsafe { VirtualProtect(pool as *const _, len as usize, PAGE_EXECUTE_READ, &mut old) };
        if ok == 0 {
            return None;
        }
        if let Ok(mut b) = BLOCKS.write() {
            b.push((pool, pool + len));
        }
        let mut from = 0;
        for &(at, n) in &self.writes {
            let n = n as usize;
            // SAFETY: inside the code, which the caller keeps writable.
            unsafe { mem::slice_mut(addr + u64::from(at), n) }
                .copy_from_slice(&self.bytes[from..from + n]);
            from += n;
        }
        Some(self.sites_at(addr))
    }

    fn sites_at(&self, addr: u64) -> Vec<Instruction> {
        let shift = addr.wrapping_sub(self.addr);
        self.sites.iter().map(|i| moved(*i, shift)).collect()
    }

    /// Maps the pages another process patched, if there are any, with their stubs.
    fn show(&self, addr: u64, (name, code_len): Key) -> Option<Vec<Instruction>> {
        let at = built::pages_at(name, code_len, self.delta)?;
        let pool = addr.wrapping_add(self.delta);
        let len = self.stubs.len() as u64;
        let pages = pages_of(addr, code_len);
        mm::show_patched(pages, (pool, len), built::code()?, at).then(|| {
            if let Ok(mut b) = BLOCKS.write() {
                b.push((pool, pool + len));
            }
            self.sites_at(addr)
        })
    }

    /// Keeps the pages of the code at `addr`, where this was just applied, for other processes.
    fn share(&self, addr: u64, (name, code_len): Key) {
        let (lo, hi) = pages_of(addr, code_len);
        let size = hi - lo + self.stubs.len() as u64;
        if let Some(sec) = built::code()
            && self.many_pages()
            && let Some(at) = built::claim_pages(name, code_len, self.delta, size)
        {
            // SAFETY: the pages of the view with the code, readable.
            let patched = unsafe { mem::slice(lo, (hi - lo) as usize) };
            if section::write_code(sec, at, [patched, &self.stubs]).is_ok() {
                built::pages_written(name, code_len, self.delta, at);
            }
        }
    }

    /// Would patching the code in place copy enough pages to be worth a view of patched ones?
    fn many_pages(&self) -> bool {
        const MANY: usize = 16;
        let mut last = u32::MAX;
        let mut pages = self.writes.iter().filter(|(at, _)| {
            let page = at / PAGE as u32;
            std::mem::replace(&mut last, page) != page
        });
        pages.nth(MANY - 1).is_some()
    }
}

/// The whole pages with the `len` bytes at `addr`.
fn pages_of(addr: u64, len: usize) -> (u64, u64) {
    (
        addr & !(PAGE - 1),
        (addr + len as u64).next_multiple_of(PAGE),
    )
}

/// The instruction as decoded `shift` bytes further on.
fn moved(mut i: Instruction, shift: u64) -> Instruction {
    if i.is_ip_rel_memory_operand() {
        i.set_memory_displacement64(i.memory_displacement64().wrapping_add(shift));
    }
    if i.op_count() > 0 && i.op0_kind() == OpKind::NearBranch64 {
        i.set_near_branch64(i.near_branch64().wrapping_add(shift));
    }
    i.set_ip(i.ip().wrapping_add(shift));
    i
}

/// Names bytes that never change (a place in the image file), in the space of the content hashes:
/// what was found in them is looked up without reading them all.
pub type Origin = [u64; 2];

/// Where functions start in the code at hand, as offsets into it: asked only to disassemble.
type Starts<'a> = &'a dyn Fn() -> Vec<u64>;

/// The scan of `code`. Also says whether all of `code` was read.
/// `offset` is where the code is in its file.
fn scan_at(
    code: &[u8],
    ip0: u64,
    origin: Option<Origin>,
    offset: u64,
    starts: Starts,
) -> (Scan, bool) {
    if let Some(found) = origin.and_then(|o| scans::get(o, code.len())) {
        return (restore(code, ip0, &found), false);
    }
    let (scan, found) = scan_records(code, ip0, starts);
    if let Some(o) = origin {
        scans::put(o, code.len(), &found);
        crate::hostfs::scanned(o[0], code.len() as u64, o[0].wrapping_sub(offset));
    }
    (scan, true)
}

/// The disassembly of `code`, from the container's cache when these bytes were seen before.
fn scan(code: &[u8], ip0: u64) -> Scan {
    scan_records(code, ip0, &Vec::new).0
}

/// [`scan`], with the records the cache keeps of it.
fn scan_records(code: &[u8], ip0: u64, starts: Starts) -> (Scan, Vec<Found>) {
    let hash = scans::hash(code);
    if let Some(found) = scans::get(hash, code.len()) {
        return (restore(code, ip0, &found), found);
    }
    let out = disassemble(code, ip0, &starts());
    let found = found_in(&out, ip0);
    scans::put(hash, code.len(), &found);
    (out, found)
}

/// What a scan of `code` finds, without looking in or adding to any cache.
pub fn records(code: &[u8], starts: &[u64]) -> Vec<Found> {
    // Offsets alone are kept: where the code would be loaded does not change them.
    const AT: u64 = 0x1_0000_0000;
    found_in(&disassemble(code, AT, starts), AT)
}

fn found_in(out: &Scan, ip0: u64) -> Vec<Found> {
    let offset = |ip: u64| (ip - ip0) as u32;
    let mut found: Vec<Found> = out
        .traps
        .iter()
        .map(|i| Found {
            at: offset(i.ip()),
            begin: scans::TRAP,
        })
        .chain(out.tramps.iter().map(|t| Found {
            at: offset(t.sys.ip()),
            begin: offset(t.ip),
        }))
        .collect();
    found.sort_unstable_by_key(|f| f.at);
    found
}

/// The same [`Scan`] from the positions alone: one instruction decoded per record.
fn restore(code: &[u8], ip0: u64, found: &[Found]) -> Scan {
    let mut out = Scan::default();
    for f in found {
        let at = f.at as usize;
        let ins =
            Decoder::with_ip(64, &code[at..], ip0 + u64::from(f.at), DecoderOptions::NONE).decode();
        if f.begin == scans::TRAP {
            out.traps.push(ins);
        } else if ins.code() == Code::Syscall {
            out.tramps.push(Tramp {
                ip: ip0 + u64::from(f.begin),
                ret: ins.next_ip(),
                body: body_sys(&code[f.begin as usize..at]),
                relative: Vec::new(),
                sys: ins,
            });
        } else {
            let begin = f.begin as usize;
            // A window holds no function start.
            let before: Vec<Instruction> =
                instructions(&code[begin..at], ip0 + u64::from(f.begin), &[]).collect();
            out.tramps.extend(fs_tramp(&ins, &before, &[], code, ip0));
        }
    }
    out
}

fn disassemble(code: &[u8], ip0: u64, starts: &[u64]) -> Scan {
    let mut out = Scan::default();
    // Where the decoding fails, in order.
    let mut invalid = Vec::new();
    // Direct jump targets: no window may contain one of them after its start.
    // A function may be called through a pointer, so its start is one too.
    let mut targets: Vec<u64> = instructions(code, ip0, starts)
        .inspect(|i| {
            if i.is_invalid() {
                invalid.push(i.ip());
            }
        })
        .filter(|i| !i.is_invalid() && detour_direct(i))
        .map(|i| i.near_branch_target())
        .chain(starts.iter().map(|s| ip0 + s))
        .collect();
    targets.sort_unstable();
    targets.dedup();

    // Only the last few instructions are kept: a large binary has tens of millions of them.
    let mut recent: Vec<Instruction> = Vec::with_capacity(LOOK_BACK + 1);
    // End of the last fs window: the window after it must not reach into it.
    let mut claimed = 0;
    for ins in instructions(code, ip0, starts) {
        if recent.len() == LOOK_BACK {
            recent.remove(0);
        }
        recent.push(ins);
        if ins.is_invalid()
            || ((ins.code() == Code::Syscall || ins.segment_prefix() == Register::FS)
                && among_constants(ins.ip() - ip0, ip0, starts, &invalid))
        {
            continue;
        }
        if ins.code() == Code::Syscall {
            let mut found = window(&recent, recent.len() - 1, &targets, code, ip0);
            if !emulates_fs() {
                // The syscall comes first: an fs: access left alone still works.
                while let Some(begin) = found.as_ref().map(|t| t.ip)
                    && out
                        .tramps
                        .last()
                        .is_some_and(|t| t.ret > begin && t.sys.code() != Code::Syscall)
                {
                    out.tramps.pop();
                    claimed = out.tramps.last().map_or(0, |t| t.ret);
                }
            }
            match found.take().filter(|t| t.ip >= claimed) {
                Some(t) => out.tramps.push(t),
                None => out.traps.push(ins),
            }
        } else if ins.segment_prefix() == Register::FS {
            let found = fs_tramp(&ins, &[], &targets, code, ip0).or_else(|| {
                let before = preceding(&recent, claimed)?;
                fs_tramp(&ins, before, &targets, code, ip0)
            });
            match found {
                Some(t) => {
                    claimed = t.ret;
                    out.tramps.push(t);
                }
                None if emulates_fs() => out.traps.push(ins),
                None => {}
            }
        }
    }
    out
}

/// How far to each side of an instruction [`among_constants`] looks for a place where the
/// decoding fails. Code has none; in random bytes about one instruction in a dozen is one.
const AROUND: u64 = 256;

/// Is what reads as an instruction at offset `at` part of constants kept among the code? It is if
/// the decoding fails both before it and after it: code with constants only on one side of it is
/// still code. Only asked of a file that says where its functions start: the look does not leave
/// the function (and what follows it up to the next one).
fn among_constants(at: u64, ip0: u64, starts: &[u64], invalid: &[u64]) -> bool {
    if starts.is_empty() {
        return false;
    }
    let next = starts.partition_point(|&s| s <= at);
    let low = next.checked_sub(1).map_or(0, |k| starts[k]);
    let from = ip0 + at.saturating_sub(AROUND).max(low);
    let high = starts.get(next).map_or(u64::MAX, |&s| ip0 + s);
    let to = (ip0 + at + AROUND).min(high);
    let after = invalid.partition_point(|&i| i <= ip0 + at);
    let before = after.checked_sub(1).map(|k| invalid[k]);
    before.is_some_and(|i| i >= from) && invalid.get(after).is_some_and(|&i| i < to)
}

/// Is every `fs:` access rewritten or emulated? Not when the FS register can hold the guest's
/// base. Those with room for a `jmp` are rewritten either way: Windows zeroes the register at a
/// thread switch, and it would write the fault it takes then on the guest's stack, which can be a
/// few KB (Go).
fn emulates_fs() -> bool {
    cfg!(test) || !fsemu::native()
}

/// Instructions kept behind the current one: a window covers `JMP_LEN` bytes, at most one each.
const LOOK_BACK: usize = JMP_LEN as usize + 1;

/// The instructions of `code` in a row. The decoding starts anew at each of `starts` (sorted
/// offsets of functions): what would run across one is not code, but constants. A `nop` that runs
/// across one is kept: it is padding, and the unwind entry of a signal return starts in it, one
/// byte before the code.
fn instructions<'a>(
    code: &'a [u8],
    ip0: u64,
    starts: &'a [u64],
) -> impl Iterator<Item = Instruction> + 'a {
    let mut decoder = Decoder::with_ip(64, code, ip0, DecoderOptions::NONE);
    let mut next_start = 0;
    let go = move |decoder: &mut Decoder, at: usize| {
        decoder.set_position(at).expect("inside the code");
        decoder.set_ip(ip0 + at as u64);
    };
    std::iter::from_fn(move || {
        loop {
            while ignored_rex(&code[decoder.position()..]) {
                let next = decoder.position() + 1;
                go(&mut decoder, next);
            }
            if !decoder.can_decode() {
                return None;
            }
            let at = decoder.position() as u64;
            let instruction = decoder.decode();
            while starts.get(next_start).is_some_and(|&s| s <= at) {
                next_start += 1;
            }
            match starts.get(next_start) {
                Some(&s)
                    if s < decoder.position() as u64
                        && s < code.len() as u64
                        && instruction.mnemonic() != Mnemonic::Nop =>
                {
                    go(&mut decoder, s as usize);
                }
                _ => return Some(instruction),
            }
        }
    })
}

/// Does `code` start with a REX prefix that another prefix follows? The processor ignores it and no
/// assembler writes it: the decoding is out of step, after constants kept among the code, and this
/// byte ends the instruction before. Libgcrypt has such a table before a function: the `0x48` of its
/// `sub rsp, 0x48` read as the start of the `fs:` load that follows, which a trampoline there would
/// have cut in two.
fn ignored_rex(code: &[u8]) -> bool {
    matches!(
        code,
        [
            0x40..=0x4F,
            0x26 | 0x2E | 0x36 | 0x3E | 0x40
                ..=0x4F | 0x64 | 0x65 | 0x66 | 0x67 | 0xF0 | 0xF2 | 0xF3,
            ..
        ]
    )
}

/// Is there a jump target in `from..=to`? (`targets` is sorted.)
fn lands_in(targets: &[u64], from: u64, to: u64) -> bool {
    let at = targets.partition_point(|&t| t < from);
    targets.get(at).is_some_and(|&t| t <= to)
}

/// Direct branch (call, jmp or jcc with a fixed target in the code).
fn detour_direct(i: &Instruction) -> bool {
    matches!(
        i.flow_control(),
        FlowControl::Call | FlowControl::UnconditionalBranch | FlowControl::ConditionalBranch
    ) && matches!(
        i.op0_kind(),
        OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64
    )
}

/// The instructions before the last one of `recent` that a window can take along to reach the
/// size of a jmp, none of them starting before `claimed`.
fn preceding(recent: &[Instruction], claimed: u64) -> Option<&[Instruction]> {
    let k = recent.len() - 1;
    let end = recent[k].next_ip();
    let mut j = k;
    while end - recent[j].ip() < JMP_LEN {
        j = j.checked_sub(1)?;
        let i = &recent[j];
        // Padding may sit just before the entry of a function called through a pointer.
        if i.ip() < claimed || !movable(i) || matches!(i.mnemonic(), Mnemonic::Nop | Mnemonic::Int3)
        {
            return None;
        }
    }
    (j < k).then(|| &recent[j..k])
}

/// Instruction that can run from another address once its RIP-relative displacement is redone.
fn movable(i: &Instruction) -> bool {
    !i.is_invalid()
        && i.code() != Code::Syscall
        && i.segment_prefix() != Register::FS
        && i.flow_control() == FlowControl::Next
        && (!i.is_ip_rel_memory_operand() || i.memory_base() == Register::RIP)
}

/// Instruction that can be copied into the stub without changing its meaning.
fn copyable(i: &Instruction) -> bool {
    movable(i) && !i.is_ip_rel_memory_operand()
}

/// Window of at least 5 bytes ending at the syscall `all[k]`, or None if it is not possible.
fn window(all: &[Instruction], k: usize, targets: &[u64], code: &[u8], ip0: u64) -> Option<Tramp> {
    let sys = all[k];
    let ret = sys.ip() + sys.len() as u64;
    let mut j = k;
    while ret - all[j].ip() < JMP_LEN {
        if j == 0 {
            return None;
        }
        j -= 1;
        if !copyable(&all[j]) {
            return None;
        }
    }
    let begin = all[j].ip();
    // A jump target inside (begin, syscall] would make the stub be entered in the middle.
    if lands_in(targets, begin + 1, sys.ip()) {
        return None;
    }
    let a = (begin - ip0) as usize;
    let b = (sys.ip() - ip0) as usize;
    Some(Tramp {
        ip: begin,
        ret,
        body: body_sys(&code[a..b]),
        relative: Vec::new(),
        sys,
    })
}

/// Trampoline for an `fs:` access. Redoes the instruction with a free register as the base,
/// holding the fs base loaded from the TEB just before (plus the original base, if any). The
/// window starts at the first of `before`, instructions that move into the stub with it.
fn fs_tramp(
    ins: &Instruction,
    before: &[Instruction],
    targets: &[u64],
    code: &[u8],
    ip0: u64,
) -> Option<Tramp> {
    let begin = before.first().map_or(ins.ip(), Instruction::ip);
    let (base, index) = (ins.memory_base(), ins.memory_index());
    // rsp is moved by the stub, so neither the address nor the instruction may depend on it.
    let address = |r: Register| r == Register::None || (r.is_gpr64() && r != Register::RSP);
    if ins.segment_prefix() != Register::FS
        || ins.is_ip_rel_memory_operand()
        || ins.flow_control() != FlowControl::Next
        || !address(base)
        || !address(index)
    {
        return None;
    }
    let used = registers(ins);
    if used & bit(Register::RSP) != 0 {
        return None;
    }
    // The window: the access plus, if it is too short for the jmp, what follows it.
    let mut ret = ins.next_ip();
    let mut after = instructions(&code[(ret - ip0) as usize..], ret, &[]);
    while ret - begin < JMP_LEN {
        let next = after.next().filter(copyable)?;
        ret = next.next_ip();
    }
    if lands_in(targets, begin + 1, ret - 1) {
        return None;
    }
    // A load into a register the address does not use takes the base in it: nothing on the stack.
    let into = (ins.mnemonic() == Mnemonic::Mov && ins.op0_kind() == OpKind::Register)
        .then(|| ins.op0_register())
        .filter(|r| r.is_gpr32() || r.is_gpr64())
        .map(Register::full_register)
        .filter(|&d| d != base.full_register() && d != index.full_register())
        .filter(|_| base == Register::None || index == Register::None);
    let s = match into {
        Some(d) => d,
        None => *SCRATCH.iter().find(|&&r| used & bit(r) == 0)?,
    };

    let mut access = *ins;
    access.set_segment_prefix(Register::None);
    let mut enc = Encoder::new(64);
    if into.is_some() && index != Register::None {
        access.set_memory_base(s);
    } else if base != Register::None && index != Register::None {
        // Three registers do not fit in one address: add the base first (lea keeps the flags).
        let sum = MemoryOperand::with_base_index(s, base);
        let lea = Instruction::with2(Code::Lea_r64_m, s, sum).ok()?;
        enc.encode(&lea, 0).ok()?;
        access.set_memory_base(s);
    } else if base != Register::None {
        access.set_memory_base(s);
        access.set_memory_index(base);
        access.set_memory_index_scale(1);
    } else {
        access.set_memory_base(s);
    }
    enc.encode(&access, 0).ok()?;
    let redone = enc.take_buffer();

    let mut body = Vec::with_capacity(64);
    let mut relative = Vec::new();
    for b in before {
        let bytes = &code[(b.ip() - ip0) as usize..(b.next_ip() - ip0) as usize];
        let at = body.len();
        body.extend_from_slice(bytes);
        if b.is_ip_rel_memory_operand() {
            let mut decoder = Decoder::with_ip(64, bytes, b.ip(), DecoderOptions::NONE);
            let decoded = decoder.decode();
            let offsets = decoder.get_constant_offsets(&decoded);
            relative.push(Relative {
                disp: at + offsets.displacement_offset(),
                end: body.len(),
                target: b.ip_rel_memory_address(),
            });
        }
    }
    if into.is_some() {
        body.extend_from_slice(&load_base_fs(s));
        body.extend_from_slice(&redone);
    } else {
        body.extend_from_slice(&LEA_RED_ZONE_LOW);
        push_pop(&mut body, s, false);
        body.extend_from_slice(&load_base_fs(s));
        body.extend_from_slice(&redone);
        push_pop(&mut body, s, true);
        body.extend_from_slice(&LEA_RED_ZONE_TOP);
    }
    body.extend_from_slice(&code[(ins.next_ip() - ip0) as usize..(ret - ip0) as usize]);
    Some(Tramp {
        ip: begin,
        ret,
        body,
        relative,
        sys: *ins,
    })
}

/// `lea rsp, [rsp-128]` e `lea rsp, [rsp+128]`: skip the guest's red zone.
const LEA_RED_ZONE_LOW: [u8; 5] = [0x48, 0x8D, 0x64, 0x24, 0x80];
const LEA_RED_ZONE_TOP: [u8; 8] = [0x48, 0x8D, 0xA4, 0x24, 0x80, 0x00, 0x00, 0x00];

/// Bit of a register's full 64-bit form, in a set of general registers (others: none).
fn bit(r: Register) -> u32 {
    let full = r.full_register();
    if full.is_gpr64() {
        1 << full.number()
    } else {
        0
    }
}

/// The general registers `ins` reads or writes. A program has thousands of `fs:` accesses (stack
/// canaries), rewritten at every exec: the usual ones use only the registers they name.
fn registers(ins: &Instruction) -> u32 {
    use Mnemonic::{Add, And, Cmp, Mov, Or, Sub, Test, Xor};
    if matches!(
        ins.mnemonic(),
        Mov | Add | Sub | And | Or | Xor | Cmp | Test
    ) {
        let named = (0..ins.op_count())
            .filter(|&i| ins.op_kind(i) == OpKind::Register)
            .fold(0, |set, i| set | bit(ins.op_register(i)));
        return named | bit(ins.memory_base()) | bit(ins.memory_index());
    }
    InstructionInfoFactory::new()
        .info(ins)
        .used_registers()
        .iter()
        .fold(0, |set, u| set | bit(u.register()))
}

/// Appends `push r` (or `pop r`) for a 64-bit register.
fn push_pop(body: &mut Vec<u8>, r: Register, pop: bool) {
    let n = r.number() as u8;
    if n >= 8 {
        body.push(0x41);
    }
    body.push(if pop { 0x58 } else { 0x50 } + (n & 7));
}

/// `mov r, gs:[TEB_FS_OFF]`: reads the Linux fs base from the current thread's TEB.
fn load_base_fs(r: Register) -> [u8; 9] {
    let n = r.number() as u8;
    let rex = 0x48 | if n >= 8 { 0x04 } else { 0 };
    let [a, b, c, d] = TEB_FS_OFF.to_le_bytes();
    [0x65, rex, 0x8B, ((n & 7) << 3) | 0x04, 0x25, a, b, c, d]
}

/// Syscall stub body: the copy of the window, then the call to `sys::fast` in the Win64 ABI.
/// Where, after the relocated instructions, the thread clone's int3 sits.
const CLONE_INT3: usize = 25 + TO_HOST.len();

/// Length of [`to_host_stack`].
const TO_HOST: [u8; 23] = [0; 23];

/// `mov gs:[guest], rsp; mov rcx, gs:[host]; jrcxz +3; mov rsp, rcx`, before an int3 of a stub:
/// Windows writes the exception record on the stack in use, and a guest stack can be a few KB
/// (Go). rcx is destroyed by a Linux system call anyway.
fn to_host_stack() -> [u8; TO_HOST.len()] {
    let mut c = [
        0x65, 0x48, 0x89, 0x24, 0x25, 0, 0, 0, 0, 0x65, 0x48, 0x8B, 0x0C, 0x25, 0, 0, 0, 0, 0xE3,
        3, 0x48, 0x89, 0xCC,
    ];
    c[5..9].copy_from_slice(&process::teb_stack_guest().to_le_bytes());
    c[14..18].copy_from_slice(&process::teb_stack_host().to_le_bytes());
    c
}

fn body_sys(reloc: &[u8]) -> Vec<u8> {
    let fast = crate::simd::entry() as u64;
    let mut c: Vec<u8> = Vec::with_capacity(STUB_MAX);
    // 1) original instructions of the window (rax receives the syscall number here)
    c.extend_from_slice(reloc);
    // 2) the guest's red zone
    c.extend_from_slice(&LEA_RED_ZONE_LOW);
    // push rbx, rcx, r11, rdi, rsi, rdx, r8, r9, r10
    c.extend_from_slice(&[
        0x53, 0x51, 0x41, 0x53, 0x57, 0x56, 0x52, 0x41, 0x50, 0x41, 0x51, 0x41, 0x52,
    ]);
    // mov rbx, rsp ; mov gs:[guest], rbx
    c.extend_from_slice(&[0x48, 0x89, 0xE3, 0x65, 0x48, 0x89, 0x1C, 0x25]);
    c.extend_from_slice(&process::teb_stack_guest().to_le_bytes());
    // The loader does not run on the guest's stack, which can be tiny (Go):
    // mov rcx, gs:[host] ; test rcx, rcx ; cmovnz rsp, rcx
    c.extend_from_slice(&[0x65, 0x48, 0x8B, 0x0C, 0x25]);
    c.extend_from_slice(&process::teb_stack_host().to_le_bytes());
    c.extend_from_slice(&[0x48, 0x85, 0xC9, 0x48, 0x0F, 0x45, 0xE1]);
    // and rsp, -16 ; sub rsp, 64
    c.extend_from_slice(&[0x48, 0x83, 0xE4, 0xF0, 0x48, 0x83, 0xEC, 0x40]);
    // args 5..7 on the stack (Win64): [rsp+32]=r10, [rsp+40]=r8, [rsp+48]=r9
    c.extend_from_slice(&[0x4C, 0x89, 0x54, 0x24, 0x20]);
    c.extend_from_slice(&[0x4C, 0x89, 0x44, 0x24, 0x28]);
    c.extend_from_slice(&[0x4C, 0x89, 0x4C, 0x24, 0x30]);
    // rcx=nr (rax), rdx=rdi, r8=rsi, r9=rdx (in this order, so no values are lost)
    c.extend_from_slice(&[0x49, 0x89, 0xD1]); // mov r9, rdx
    c.extend_from_slice(&[0x49, 0x89, 0xF0]); // mov r8, rsi
    c.extend_from_slice(&[0x48, 0x89, 0xFA]); // mov rdx, rdi
    c.extend_from_slice(&[0x48, 0x89, 0xC1]); // mov rcx, rax
    c.extend_from_slice(&[0x48, 0xB8]); // mov rax, fast
    c.extend_from_slice(&fast.to_le_bytes());
    c.extend_from_slice(&[0xFF, 0xD0]); // call rax
    // mov rsp, rbx ; restores the guest
    c.extend_from_slice(&[0x48, 0x89, 0xDC]);
    c.extend_from_slice(&[
        0x41, 0x5A, 0x41, 0x59, 0x41, 0x58, 0x5A, 0x5E, 0x5F, 0x41, 0x5B, 0x59, 0x5B,
    ]);
    c.extend_from_slice(&LEA_RED_ZONE_TOP);
    c.extend(stack_swap());
    // Signal to deliver: `mov rcx, gs:[slot]; jrcxz +24; <to the host stack>; int3`.
    c.extend_from_slice(&[0x65, 0x48, 0x8B, 0x0C, 0x25]);
    c.extend_from_slice(&delivery::teb_delivery().to_le_bytes());
    c.extend_from_slice(&[0xE3, TO_HOST.len() as u8 + 1]);
    c.extend_from_slice(&to_host_stack());
    c.push(INT3);

    // clone(CLONE_THREAD), rt_sigreturn and sigaltstack need registers that only int3
    // provides: `cmp eax, 15; je int3; cmp eax, 131; je int3; cmp eax, 56; jne;
    // test edi, 0x10000; jz; int3; nop; jmp <end of body>`.
    let rest = c.split_off(reloc.len());
    c.extend_from_slice(&[0x83, 0xF8, 15, 0x74, 20]);
    c.extend_from_slice(&[0x3D, 131, 0, 0, 0, 0x74, 13]);
    let skip = TO_HOST.len() as u8;
    c.extend_from_slice(&[0x83, 0xF8, 56, 0x75, 15 + skip]);
    c.extend_from_slice(&[0xF7, 0xC7, 0x00, 0x00, 0x01, 0x00, 0x74, 7 + skip]);
    c.extend_from_slice(&to_host_stack());
    c.extend_from_slice(&[INT3, NOP, 0xE9]);
    c.extend_from_slice(&(rest.len() as u32).to_le_bytes());
    c.extend(rest);
    c
}

/// Child of a clone with its own stack: `mov rcx, gs:[slot]; jrcxz +16; mov rsp, rcx;
/// mov qword gs:[slot], 0`. The Linux syscall already destroys rcx, and jrcxz does not touch the flags.
fn stack_swap() -> Vec<u8> {
    let slot = process::teb_stack_new().to_le_bytes();
    let mut c = vec![0x65, 0x48, 0x8B, 0x0C, 0x25];
    c.extend_from_slice(&slot);
    c.extend_from_slice(&[0xE3, 16, 0x48, 0x89, 0xCC, 0x65, 0x48, 0xC7, 0x04, 0x25]);
    c.extend_from_slice(&slot);
    c.extend_from_slice(&[0; 4]);
    c
}

/// Complete body: the body followed by `jmp ret`, for a stub at `at`.
fn finish(t: &Tramp, at: u64) -> Vec<u8> {
    let mut c = t.body.clone();
    for r in &t.relative {
        let rel = r.target.wrapping_sub(at + r.end as u64) as i64;
        let rel = i32::try_from(rel).expect("target out of range (checked earlier)");
        c[r.disp..r.disp + 4].copy_from_slice(&rel.to_le_bytes());
    }
    let ret = t.ret;
    let jmp_em = at + c.len() as u64;
    let rel = ret as i64 - (jmp_em as i64 + JMP_LEN as i64);
    c.push(0xE9);
    c.extend_from_slice(&(rel as i32).to_le_bytes());
    c
}

/// How many stub blocks there are: with `blocks_from`, what one image added.
pub fn block_count() -> usize {
    BLOCKS.read().map_or(0, |b| b.len())
}

/// The stub blocks made after the first `n`.
pub fn blocks_from(n: usize) -> Vec<(u64, u64)> {
    BLOCKS
        .read()
        .map_or_else(|_| Vec::new(), |b| b[n..].to_vec())
}

/// Rewrites the executable sections of an image loaded at `base`, read from `file`, and returns
/// the points.
pub fn rewrite(elf: &Elf, base: u64, file: &[u8]) -> Result<Vec<Instruction>, String> {
    let read = |at: u64, out: &mut [u8]| {
        let bytes = usize::try_from(at)
            .ok()
            .and_then(|at| file.get(at..at.checked_add(out.len())?));
        bytes.map(|b| out.copy_from_slice(b)).is_some()
    };
    let code = crate::elf::code_ranges(read);
    let functions = || crate::elf::function_starts(read);
    let mut found = Vec::new();
    for seg in elf.segments.iter().filter(|s| s.flags & PF_X != 0) {
        let at = base + seg.vaddr;
        let code = code.as_deref();
        found.extend(rewrite_code(at, seg.filesz, seg.offset, code, None, &functions).0);
    }
    Ok(found)
}

/// [`rewrite_from`] of the parts of `addr..addr+len`, which shows the file from `offset` on, that
/// are in `code` (see [`crate::elf::code_ranges`]); all of it when the file does not say.
pub fn rewrite_code(
    addr: u64,
    len: u64,
    offset: u64,
    code: Option<&[(u64, u64)]>,
    origin: Option<Origin>,
    functions: &dyn Fn() -> Option<Functions>,
) -> (Vec<Instruction>, bool) {
    // Read at most once, and not at all when the scans are known.
    let kept = OnceCell::new();
    let starts_in = |from: u64, to: u64| {
        kept.get_or_init(functions)
            .as_ref()
            .map_or_else(Vec::new, |f| f.within(from, to))
    };
    let Some(code) = code else {
        let starts = || starts_in(offset, offset + len);
        return rewrite_from(addr, len as usize, origin, offset, &starts, false);
    };
    let (mut sites, mut read) = (Vec::new(), false);
    let alone = parts(code, offset, len).count() == 1;
    for (from, to) in parts(code, offset, len) {
        let skip = from - offset;
        let origin = origin.map(|[at, size]| [at + skip, size]);
        let starts = || starts_in(from, to);
        let (found, all) = rewrite_from(
            addr + skip,
            (to - from) as usize,
            origin,
            from,
            &starts,
            alone,
        );
        sites.extend(found);
        read |= all;
    }
    (sites, read)
}

/// The parts of `code` in the `len` bytes of the file from `offset` on.
fn parts(code: &[(u64, u64)], offset: u64, len: u64) -> impl Iterator<Item = (u64, u64)> {
    code.iter()
        .map(move |&(from, to)| (from.max(offset), to.min(offset + len)))
        .filter(|(from, to)| from < to)
}

/// Does what [`rewrite_code`] would to a clean view of the image, by mapping the pages that
/// another process of the container patched. `None`: nothing was done.
pub fn show(
    addr: u64,
    len: u64,
    offset: u64,
    code: Option<&[(u64, u64)]>,
    origin: Option<Origin>,
) -> Option<Vec<Instruction>> {
    let mut parts = parts(code?, offset, len);
    let (from, to) = parts.next().filter(|_| parts.next().is_none())?;
    let ([at, size], skip) = (origin?, from - offset);
    let key = ([at + skip, size], (to - from) as usize);
    known(key, env::var_os(VAR_WITHOUT_TRAMP).is_none())?.show(addr + skip, key)
}

/// What was already built for that code, in this process or in another of the container.
fn known(key: Key, trampolines: bool) -> Option<Arc<Patched>> {
    let own = BUILT
        .lock()
        .expect("patch cache")
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, p)| p.clone());
    // A statement of its own: the lock above must be gone before `keep` takes it.
    own.or_else(|| {
        let shared = Arc::new(built::get(key.0, key.1).filter(|_| trampolines)?);
        keep(key, shared.clone());
        Some(shared)
    })
}

/// Rewrites `addr..addr+len` (RW memory already filled) and returns the int3 points.
pub fn rewrite_range(addr: u64, len: usize) -> Vec<Instruction> {
    rewrite_from(addr, len, None, 0, &Vec::new, false).0
}

/// [`rewrite_range`] of memory that shows `origin`. Also says whether the whole range was read.
/// `alone`: no other code of the mapping is patched.
fn rewrite_from(
    addr: u64,
    len: usize,
    origin: Option<Origin>,
    offset: u64,
    starts: Starts,
    alone: bool,
) -> (Vec<Instruction>, bool) {
    // SAFETY: the caller guarantees the range is readable and writable guest memory.
    // Borrowed only while scanning: what follows writes over it.
    let code = unsafe { mem::slice(addr, len) };
    let name = origin.unwrap_or_else(|| scans::hash(code));
    let mut read = origin.is_none();
    let key = (name, len);
    let trampolines = env::var_os(VAR_WITHOUT_TRAMP).is_none();
    if let Some(p) = known(key, trampolines)
        && let Some(sites) = p.apply(addr)
    {
        if alone && origin.is_some() {
            p.share(addr, key);
        }
        return (sites, read);
    }
    let (scan, all) = scan_at(code, addr, origin, offset, starts);
    read |= all;
    let mut traps = scan.traps;
    let tramps = scan.tramps;
    let mut block = None;
    if !tramps.is_empty() && trampolines {
        match install(&tramps, addr + len as u64) {
            Some((nos_stubs, pool, size)) => {
                block = Some((pool, size, nos_stubs));
            }
            // No room near the code: those points go back to using int3.
            None => {
                traps.extend(tramps.iter().map(|t| t.sys).filter(needs_trap));
            }
        }
    } else {
        traps.extend(tramps.iter().map(|t| t.sys).filter(needs_trap));
    }
    for ins in &traps {
        trap_in_place(ins.ip(), ins.len());
    }
    if let Some((pool, size, nos_stubs)) = block {
        let windows = tramps.iter().map(|t| (t.ip, (t.ret - t.ip) as usize));
        let trapped = traps.iter().map(|i| (i.ip(), i.len()));
        let (mut writes, mut bytes) = (Vec::new(), Vec::new());
        for (ip, n) in windows.chain(trapped) {
            writes.push(((ip - addr) as u32, n as u32));
            // SAFETY: just written, inside the code.
            bytes.extend_from_slice(unsafe { mem::slice(ip, n) });
        }
        // Those in the stubs are born with the int3 already written.
        traps.extend(nos_stubs);
        let patched = Arc::new(Patched {
            addr,
            delta: pool.wrapping_sub(addr),
            // SAFETY: the stub block, readable.
            stubs: unsafe { mem::slice(pool, size as usize) }.to_vec(),
            writes,
            bytes,
            sites: traps.clone(),
        });
        built::put(name, len, &patched);
        keep(key, patched);
    }
    (traps, read)
}

fn keep(key: Key, patched: Arc<Patched>) {
    let mut kept = BUILT.lock().expect("patch cache");
    kept.retain(|(k, _)| *k != key);
    if kept.len() == BUILT_KEPT {
        kept.remove(0);
    }
    kept.push((key, patched));
}

/// Rewrite that can be undone (code generated by the program): int3 only, and returns the
/// original bytes of each point. RW memory already filled; only instructions that start before
/// `until` count.
pub fn points(addr: u64, len: usize, until: u64) -> Vec<(Instruction, Vec<u8>)> {
    // SAFETY: the caller guarantees the range is readable and writable guest memory.
    let code = unsafe { mem::slice(addr, len) }.to_vec();
    let Scan { traps, tramps } = scan(&code, addr);
    traps
        .into_iter()
        .chain(tramps.into_iter().map(|t| t.sys).filter(needs_trap))
        .filter(|i| i.ip() < until)
        .map(|i| {
            let a = (i.ip() - addr) as usize;
            trap_in_place(i.ip(), i.len());
            (i, code[a..a + i.len()].to_vec())
        })
        .collect()
}

/// Must this instruction trap where it has no trampoline?
fn needs_trap(ins: &Instruction) -> bool {
    ins.code() == Code::Syscall || emulates_fs()
}

fn trap_in_place(ip: u64, len: usize) {
    // SAFETY: `ip..ip+len` is a decoded instruction of an executable segment
    // that is still RW (before `elf_image::protect`), so the write is valid.
    let dst = unsafe { slice::from_raw_parts_mut(ip as *mut u8, len) };
    dst[0] = INT3;
    dst[1..].fill(NOP);
}

/// Builds the stubs in an RX block near `end` and replaces each window with `jmp stub`.
/// Returns the int3 points that exist inside the stubs and the block, or None (without altering
/// code) if there is no block within reach of all the points.
fn install(tramps: &[Tramp], end: u64) -> Option<(Vec<Instruction>, u64, u64)> {
    if tramps
        .iter()
        .any(|t| t.body.len() + JMP_LEN as usize > STUB_MAX)
    {
        return None;
    }
    // The block must reach the code, and whatever the moved instructions refer to.
    let ips: Vec<u64> = tramps
        .iter()
        .flat_map(|t| std::iter::once(t.ip).chain(t.relative.iter().map(|r| r.target)))
        .collect();
    // Packed, each on a 16-byte boundary: a program has thousands, and every page is a fault.
    let mut size = 0;
    let offsets: Vec<u64> = tramps
        .iter()
        .map(|t| {
            let at = size;
            size += ((t.body.len() + JMP_LEN as usize) as u64).next_multiple_of(16);
            at
        })
        .collect();
    let len = size.next_multiple_of(GRAN);
    let pool = allocate_block(len, &ips, end)?;
    if let Ok(mut b) = BLOCKS.write() {
        b.push((pool, pool + len));
    }
    let mut nos_stubs = Vec::new();
    // The block is RW while the stubs are written; afterwards it becomes RX (W^X).
    for (i, t) in tramps.iter().enumerate() {
        let at = pool + offsets[i];
        let code = finish(t, at);
        if t.sys.code() == Code::Syscall {
            // The syscall is the last instruction of the window; before it comes what was relocated.
            let reloc = t.ret - t.sys.len() as u64 - t.ip;
            let mut ins = t.sys;
            ins.set_ip(at + reloc + CLONE_INT3 as u64);
            nos_stubs.push(ins);
            // The delivery int3 is the last byte of the body; restarting means returning to this point
            // after the relocated instructions.
            let mut delivery = Instruction::with_branch(Code::Jmp_rel32_64, at + reloc)
                .expect("jmp with a 64-bit destination");
            delivery.set_ip(at + t.body.len() as u64 - 1);
            nos_stubs.push(delivery);
        }
        // SAFETY: `at..at+code.len()` is inside the block committed RW.
        unsafe { ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len()) };
    }
    let mut old = 0u32;
    // SAFETY: block created by allocate_block; VirtualProtect validates the range.
    let ok = unsafe { VirtualProtect(pool as *const _, len as usize, PAGE_EXECUTE_READ, &mut old) };
    if ok == 0 {
        return None;
    }
    let fs = tramps
        .iter()
        .filter(|t| t.sys.segment_prefix() == Register::FS)
        .count();
    trace!(
        "{} trampolines installed at 0x{pool:x} ({fs} of fs:)",
        tramps.len()
    );
    for (i, t) in tramps.iter().enumerate() {
        let target = pool + offsets[i];
        let rel = target as i64 - (t.ip as i64 + JMP_LEN as i64);
        let rel = i32::try_from(rel).expect("stub out of range (checked earlier)");
        let window = (t.ret - t.ip) as usize;
        // SAFETY: `t.ip..t.ret` is the window of decoded instructions, still RW.
        unsafe {
            let dst = slice::from_raw_parts_mut(t.ip as *mut u8, window);
            dst[0] = 0xE9;
            dst[1..5].copy_from_slice(&rel.to_le_bytes());
            dst[5..].fill(NOP);
        }
    }
    Some((nos_stubs, pool, len))
}

/// Stub blocks: loader code outside any module.
static BLOCKS: std::sync::RwLock<Vec<(u64, u64)>> = std::sync::RwLock::new(Vec::new());

/// Is `rip` in a trampoline, with the guest state half-way through?
pub fn em_stub(rip: u64) -> bool {
    BLOCKS
        .read()
        .is_ok_and(|b| b.iter().any(|&(begin, end)| (begin..end).contains(&rip)))
}

/// Block of `len` bytes committed RW within reach of all the `ips` and near `end`.
fn allocate_block(len: u64, ips: &[u64], end: u64) -> Option<u64> {
    // 1) Arena: the first free space after the code, so the jump can reach it.
    if let Ok(at) = mm::reserve_near(len, end)
        && in_range(at, ips)
        && mm::commit_rw(at, len).is_ok()
    {
        return Some(at);
    }
    // 2) ET_EXEC (outside the arena): below the image, or well past it (the gap after the
    // image belongs to its other segments and to brk).
    let step = 0x10_0000;
    let first = ips.iter().min().copied().unwrap_or(end);
    let below = (1..=256).map_while(|i| (first & !(GRAN - 1)).checked_sub(len + i * step));
    let above = (0..256).map(|i| end.next_multiple_of(GRAN) + 0x1000_0000 + i * step);
    for hint in below
        .chain(above)
        .filter(|&h| h >= GRAN && in_range(h, ips))
    {
        // SAFETY: reserve and commit of a new range; the result is checked.
        let p = unsafe {
            VirtualAlloc(
                hint as *const _,
                len as usize,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            )
        } as u64;
        if p == hint {
            elf_image::register_fixed(p);
            return Some(p);
        }
    }
    None
}

/// JMP rel32 reaches -2 GB to +2 GB: every point must be within 2 GB of the block.
fn in_range(block: u64, ips: &[u64]) -> bool {
    ips.iter().all(|&ip| block.abs_diff(ip) < 0x7000_0000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_syscall_becomes_site() {
        let sites = sites_in(&[0x0F, 0x05, 0xC3], 0x1000);
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].ip(), 0x1000);
        assert_eq!(sites[0].len(), 2);
    }

    #[test]
    fn the_decoding_starts_anew_at_a_function() {
        // Constants that read as the start of `mov rax, imm64`, then a function.
        let code = [0x48, 0xB8, 0xb8, 39, 0, 0, 0, 0x0f, 0x05, 0xc3];
        assert!(records(&code, &[]).is_empty());
        assert_eq!(records(&code, &[2])[0].at, 7);
        // `nop dword [rax]`, then `mov eax, 15; syscall`, with a start on the last byte of the
        // nop: the window still begins at the mov.
        let code = [0x0f, 0x1f, 0x40, 0x00, 0xb8, 15, 0, 0, 0, 0x0f, 0x05, 0xc3];
        assert_eq!(records(&code, &[3])[0].begin, 4);
    }

    #[test]
    fn a_table_before_a_function_does_not_move_its_fs_load() {
        // The end of a table, `sub rsp, 0x48` (which the table's last byte swallows), then
        // `mov rax, fs:[0x28]`.
        let code = [
            0x0B, 0x48, 0x83, 0xEC, 0x48, 0x64, 0x48, 0x8B, 0x04, 0x25, 0x28, 0, 0, 0, 0xC3,
        ];
        let fs: Vec<u64> = instructions(&code, 0x1000, &[])
            .filter(|i| i.segment_prefix() == Register::FS)
            .map(|i| i.ip())
            .collect();
        assert_eq!(fs, [0x1005]);
    }

    #[test]
    fn constants_after_a_function_are_left_alone() {
        // A function of one `ret`, then a table with bytes no instruction starts with (`06`) on
        // both sides of what reads as `mov eax, 1; syscall`, then a function that does the same
        // and has a table after it.
        let call = [0xB8, 0x01, 0, 0, 0, 0x0F, 0x05];
        let mut code = vec![0xC3, 0x06, 0x06, 0x06, 0x06];
        code.extend(call);
        code.extend([0x06, 0x06, 0x06, 0x06, 0xC3]);
        let function = code.len() as u64;
        code.extend(call);
        code.extend([0xC3, 0x06, 0x06, 0x06, 0x06]);
        let found: Vec<u32> = records(&code, &[0, function])
            .iter()
            .map(|f| f.at)
            .collect();
        assert_eq!(found, [function as u32 + 5]);
        // A file that does not say where its functions are is read as before.
        assert_eq!(records(&code, &[]).len(), 2);
    }

    #[test]
    fn bytes_0f05_inside_immediate_are_not_a_site() {
        // mov eax, 0x0000050F : B8 0F 05 00 00 (the 0F 05 is an immediate, not a syscall)
        assert!(sites_in(&[0xB8, 0x0F, 0x05, 0x00, 0x00], 0x1000).is_empty());
    }

    #[test]
    fn short_fs_access_with_nothing_to_take_along_stays_a_site() {
        // mov rax, fs:[rbx] : 64 48 8B 03, then ret (a branch cannot go into the window)
        let sites = sites_in(&[0x64, 0x48, 0x8B, 0x03, 0xC3], 0x2000);
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].len(), 4);
    }

    #[test]
    fn short_fs_access_takes_the_next_instruction_along() {
        // mov rax, fs:[rbx] ; test rdx, rdx ; ret
        let code = [0x64, 0x48, 0x8B, 0x03, 0x48, 0x85, 0xD2, 0xC3];
        let s = scan(&code, 0x3000);
        assert!(s.traps.is_empty());
        let t = &s.tramps[0];
        assert_eq!((t.ip, t.ret), (0x3000, 0x3007));
        // The load takes the base in its own register (mov rax, [rax+rbx]): nothing is pushed on
        // the guest stack. The test is copied at the end.
        assert!(t.body.windows(4).any(|w| w == [0x48, 0x8B, 0x04, 0x18]));
        assert!(!t.body.starts_with(&LEA_RED_ZONE_LOW));
        assert!(t.body.ends_with(&[0x48, 0x85, 0xD2]));
        // The same bytes again come from the cache, with the same stub.
        let again = scan(&code, 0x3000);
        assert_eq!(
            (again.tramps[0].ret, &again.tramps[0].body),
            (t.ret, &t.body)
        );
    }

    #[test]
    fn fs_access_that_is_not_a_load_saves_a_scratch_register() {
        // cmp rax, fs:[0x28] ; ret
        let code = [0x64, 0x48, 0x3B, 0x04, 0x25, 0x28, 0, 0, 0, 0xC3];
        let s = scan(&code, 0x3000);
        assert!(s.traps.is_empty());
        assert!(s.tramps[0].body.starts_with(&LEA_RED_ZONE_LOW));
    }

    #[test]
    fn short_fs_access_before_a_jump_takes_the_load_before_it() {
        // mov rax, [rip+0x100] ; mov rbx, fs:[rax] ; ret
        let code = [
            0x48, 0x8B, 0x05, 0x00, 0x01, 0, 0, 0x64, 0x48, 0x8B, 0x18, 0xC3,
        ];
        let s = scan(&code, 0x6000);
        assert!(s.traps.is_empty());
        let t = &s.tramps[0];
        assert_eq!((t.ip, t.ret), (0x6000, 0x600B));
        // In a stub elsewhere the load still refers to the same address.
        let c = finish(t, 0x9000);
        let disp = i32::from_le_bytes(c[3..7].try_into().unwrap());
        assert_eq!(0x9007u64.wrapping_add_signed(disp.into()), 0x6107);
        // The same bytes again come from the cache, with the same stub.
        assert_eq!(finish(&scan(&code, 0x6000).tramps[0], 0x9000), c);
    }

    #[test]
    fn load_before_an_fs_access_that_is_jumped_to_stays_in_place() {
        // jne +7 ; mov rax, [rip+0x100] ; mov rbx, fs:[rax] ; ret
        let code = [
            0x75, 0x07, 0x48, 0x8B, 0x05, 0x00, 0x01, 0, 0, 0x64, 0x48, 0x8B, 0x18, 0xC3,
        ];
        let s = scan(&code, 0x7000);
        assert!(s.tramps.is_empty());
        assert_eq!(s.traps.len(), 1);
    }

    #[test]
    fn fs_window_is_not_shared_with_the_syscall_after_it() {
        // mov ebx, fs:[rax] ; mov eax, 1 ; syscall
        let code = [0x64, 0x8B, 0x18, 0xB8, 0x01, 0, 0, 0, 0x0F, 0x05];
        let s = scan(&code, 0x4000);
        assert_eq!(s.tramps.len(), 1);
        assert_eq!(s.tramps[0].ret, 0x4008);
        assert_eq!(s.traps.len(), 1);
    }

    #[test]
    fn absolute_fs_access_becomes_trampoline_that_reads_the_teb() {
        // mov rax, fs:[0x28] : 64 48 8B 04 25 28 00 00 00
        let code = [0x64, 0x48, 0x8B, 0x04, 0x25, 0x28, 0, 0, 0, 0xC3];
        let s = scan(&code, 0x2000);
        assert!(s.traps.is_empty());
        assert_eq!(s.tramps.len(), 1);
        let t = &s.tramps[0];
        assert_eq!(t.ip, 0x2000);
        assert_eq!(t.ret, 0x2009);
        // the body loads the base from the TEB (gs:[0x28]) and no longer uses the fs prefix
        assert!(t.body.windows(3).any(|w| w[0] == 0x65 && w[2] == 0x8B));
        assert!(!t.body.windows(3).any(|w| w == [0x64, 0x48, 0x8B]));
    }

    #[test]
    fn absolute_fs_with_jump_target_inside_stays_int3() {
        // je +1 (target = middle of the fs:) ; mov rax, fs:[0x28]
        let code = [
            0x74, 0x01, 0x64, 0x48, 0x8B, 0x04, 0x25, 0x28, 0, 0, 0, 0xC3,
        ];
        let s = scan(&code, 0x2000);
        assert!(s.tramps.is_empty());
        assert_eq!(s.traps.len(), 1);
    }

    #[test]
    fn mov_eax_before_syscall_becomes_trampoline_with_the_copy() {
        // mov eax, 1 (write) ; syscall ; ret
        let s = scan(&[0xB8, 0x01, 0, 0, 0, 0x0F, 0x05, 0xC3], 0x1000);
        assert!(s.traps.is_empty());
        assert_eq!(s.tramps.len(), 1);
        assert_eq!(s.tramps[0].ip, 0x1000);
        assert_eq!(s.tramps[0].ret, 0x1007);
        assert!(s.tramps[0].body.starts_with(&[0xB8, 0x01, 0, 0, 0]));
    }

    #[test]
    fn window_starts_at_the_mov_and_leaves_the_nop_out() {
        // nop ; mov eax, 1 ; syscall: the window starts at the mov (5 bytes); the nop is left out.
        let s = scan(&[0x90, 0xB8, 0x01, 0, 0, 0, 0x0F, 0x05], 0x1000);
        assert_eq!(s.tramps.len(), 1);
        assert_eq!(s.tramps[0].ip, 0x1001);
    }

    #[test]
    fn window_too_small_stays_int3() {
        // nop ; syscall: only 3 bytes available
        let s = scan(&[0x90, 0x0F, 0x05], 0x1000);
        assert!(s.tramps.is_empty());
        assert_eq!(s.traps.len(), 1);
    }

    #[test]
    fn jump_target_at_syscall_prevents_window() {
        // je +5 (target 0x1007 = syscall) ; mov eax, 1 ; syscall
        let s = scan(&[0x74, 0x05, 0xB8, 0x01, 0, 0, 0, 0x0F, 0x05], 0x1000);
        assert!(s.tramps.is_empty());
        assert_eq!(s.traps.len(), 1);
    }

    #[test]
    fn rip_relative_in_window_prevents_copy() {
        // lea rax, [rip+0] (48 8D 05 00 00 00 00) ; syscall
        let s = scan(&[0x48, 0x8D, 0x05, 0, 0, 0, 0, 0x0F, 0x05], 0x1000);
        assert!(s.tramps.is_empty());
        assert_eq!(s.traps.len(), 1);
    }

    #[test]
    fn stub_ends_in_jmp_to_the_return() {
        let ret = 0x4_0000u64 + 0x100;
        let at = 0x4_0000u64;
        let t = Tramp {
            ip: ret - 7,
            ret,
            body: body_sys(&[0xB8, 0x01, 0, 0, 0]),
            relative: Vec::new(),
            sys: Instruction::default(),
        };
        let c = finish(&t, at);
        assert!(c.len() <= STUB_MAX);
        assert_eq!(&c[..5], &[0xB8, 0x01, 0, 0, 0]);
        let n = c.len();
        assert_eq!(c[n - 5], 0xE9);
        let rel = i32::from_le_bytes([c[n - 4], c[n - 3], c[n - 2], c[n - 1]]) as i64;
        assert_eq!(at as i64 + n as i64 + rel, ret as i64);
    }

    #[test]
    fn trap_replaces_first_byte_and_pads_with_nop() {
        let mut buf = [0u8; 4];
        trap_in_place(buf.as_mut_ptr() as u64, 3);
        assert_eq!(buf, [INT3, NOP, NOP, 0]);
    }
}
