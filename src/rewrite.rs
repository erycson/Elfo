//! Finding and rewriting the `syscall`s and `fs:` accesses of the executable sections (iced-x86).
//!
//! Three ways of handling an instruction:
//! - `syscall` (0F 05) becomes int3 + nop (2 bytes). The VEH executes the syscall (slow path).
//! - Syscall trampoline: a window of linear instructions (>= 5 bytes) ending in the
//!   `syscall` becomes `jmp rel32` to a stub. The stub runs the copy of the window (which leaves the
//!   number in rax), calls `sys::fast` and returns. It works for any syscall number. One with no room
//!   before it takes along the comparison of its result, after it.
//! - fs trampoline: an `fs:[base + index*scale + disp]` access becomes `jmp` to a stub. The stub
//!   saves a free register, reads the fs base from the TEB (`gs:[0x28]`, per thread), redoes the
//!   access with that base in place of the segment and restores the register. It does not touch the
//!   flags. An access shorter than the `jmp` takes the linear instructions after it along. What is
//!   left (branch targets in the way, stack instructions) stays as int3 (the VEH emulates them).
//!
//! A window is only used if none of its instructions branches or uses RIP-relative addressing, if no
//! jump target falls inside it after the start, and if its function has no jump to a place not
//! known. Otherwise, int3.
//!
//! An instruction that has those two bytes inside it, in a constant or a distance, moves to a stub
//! too, which does the same without them (see [`carry`]).
//!
//! Only bytes proven to be instructions are changed: those reached from the places the file says
//! are code (see [`reach`]). Executable sections also hold constants (OpenSSL's table of P-256
//! points), and nothing in how such bytes read tells them from code. A `syscall` that is not
//! proven is a [`Points::suspects`] entry: its page is mapped without execution, and what runs in
//! it is proven, and patched, when the processor gets there (see [`arrive`] and
//! `mm::fault`). An `fs:` access that is not proven is left alone: it works as it is, or faults and
//! is emulated.

use crate::elf::layout::{Layout, layout};
use crate::elf::{Elf, PF_X};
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
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, VirtualProtect};

pub mod arrive;
pub mod built;
pub mod carry;
#[cfg(test)]
mod check;
pub mod plain;
pub mod reach;

use reach::{Bits, Known, Reached};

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
    how: How,
}

/// What a trampoline is for.
#[derive(Clone, Copy, PartialEq)]
enum How {
    /// A `syscall` or an `fs:` access: `jmp` to the stub, which jumps back.
    Site,
    /// Instructions with the bytes of a `syscall` inside (see [`carry`]).
    Carrier(Lead),
}

/// What takes the place of a window: these bytes and the distance to the stub.
#[derive(Clone, Copy, PartialEq)]
struct Lead {
    bytes: [u8; 4],
    len: u8,
    /// Does the stub jump back to what comes after the window?
    back: bool,
}

impl Tramp {
    fn lead(&self) -> Lead {
        match self.how {
            How::Carrier(lead) => lead,
            How::Site => Lead {
                bytes: [0xE9, 0, 0, 0],
                len: 1,
                back: true,
            },
        }
    }

    /// The length of the stub.
    fn size(&self) -> usize {
        self.body.len()
            + if self.lead().back {
                JMP_LEN as usize
            } else {
                0
            }
    }

    /// What is written over the window when the stub is at `at`.
    fn patch(&self, at: u64) -> Vec<u8> {
        let mut out = Vec::new();
        self.patch_in(at, &mut out);
        out
    }

    /// The same, in place of what `out` has: a program has thousands, written at every exec.
    fn patch_in(&self, at: u64, out: &mut Vec<u8>) {
        let lead = self.lead();
        out.clear();
        out.extend_from_slice(&lead.bytes[..lead.len.into()]);
        let end = self.ip + out.len() as u64 + 4;
        let distance = i32::try_from(at.wrapping_sub(end) as i64);
        let distance = distance.expect("stub out of range (checked earlier)");
        out.extend(distance.to_le_bytes());
        // Nothing of a carrier goes there: whatever jumps to where those bytes were stops.
        let fill = if self.how == How::Site { NOP } else { INT3 };
        out.resize((self.ret - self.ip) as usize, fill);
    }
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
    /// Bytes of a `syscall` that may be one or not, as offsets.
    suspects: Vec<u32>,
}

/// What a rewrite leaves for the others to know.
#[derive(Default)]
pub struct Points {
    /// The int3 sites.
    pub sites: Vec<Instruction>,
    /// Where there are bytes of a `syscall` not proven to be one, nor to be something else: the
    /// page must not run as it is.
    pub suspects: Vec<u64>,
    /// Was all of the code read?
    pub read: bool,
}

/// Reads the ELF file the code is of: fills the buffer with what is at an offset.
pub type FileRead<'a> = &'a dyn Fn(u64, &mut [u8]) -> bool;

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
    /// What the program has there.
    was: Vec<u8>,
    /// The int3 points, at the addresses of `addr`.
    sites: Vec<Instruction>,
    /// See [`Scan::suspects`].
    suspects: Vec<u32>,
}

impl Patched {
    /// Patches the code at `addr`, the same bytes this was built from. `None`, with nothing
    /// changed, if the place of the stubs is taken.
    fn apply(&self, addr: u64) -> Option<Points> {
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
        Some(self.points_at(addr))
    }

    fn points_at(&self, addr: u64) -> Points {
        let shift = addr.wrapping_sub(self.addr);
        Points {
            sites: self.sites.iter().map(|i| moved(*i, shift)).collect(),
            suspects: self.suspects.iter().map(|&s| addr + u64::from(s)).collect(),
            read: false,
        }
    }

    /// Maps the pages another process patched, if there are any, with their stubs.
    fn show(&self, addr: u64, (name, code_len): Key) -> Option<Points> {
        let at = built::pages_at(name, code_len, self.delta)?;
        let pool = addr.wrapping_add(self.delta);
        let len = self.stubs.len() as u64;
        let pages = pages_of(addr, code_len);
        mm::show_patched(pages, (pool, len), built::code()?, at).then(|| {
            if let Ok(mut b) = BLOCKS.write() {
                b.push((pool, pool + len));
            }
            self.points_at(addr)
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

/// The scan of `code`. Also says whether all of `code` was read.
/// `offset` is where the code is in its file.
fn scan_at(
    code: &[u8],
    ip0: u64,
    origin: Option<Origin>,
    offset: u64,
    file: &Source,
) -> (Scan, bool) {
    if let Some(found) = origin.and_then(|o| scans::get(o, code.len())) {
        return (restore(code, ip0, &found), false);
    }
    // Said before the work: the loader outside, which believes no scan made in here and does its
    // own, does it meanwhile and not after.
    if let Some(o) = origin {
        crate::hostfs::scanned(o[0], code.len() as u64, o[0].wrapping_sub(offset));
    }
    let hash = scans::hash(code);
    let (scan, found) = match scans::get(hash, code.len()) {
        Some(found) => (restore(code, ip0, &found), found),
        None => {
            let scan = file.scan(code, ip0, offset);
            let found = found_in(&scan, ip0);
            scans::put(hash, code.len(), &found);
            (scan, found)
        }
    };
    if let Some(o) = origin {
        scans::put(o, code.len(), &found);
    }
    (scan, true)
}

/// The file some code is of. What it says of its code is read at most once, and not at all when
/// the scans are known.
struct Source<'a> {
    read: FileRead<'a>,
    layout: OnceCell<Layout>,
}

impl Source<'_> {
    fn new(read: FileRead) -> Source {
        Source {
            read,
            layout: OnceCell::new(),
        }
    }

    /// The disassembly of `code`, which is at `offset` of the file.
    fn scan(&self, code: &[u8], ip0: u64, offset: u64) -> Scan {
        let layout = (self.layout).get_or_init(|| layout(self.read).unwrap_or_default());
        with_known(layout, self.read, offset, code.len() as u64, |known| {
            disassemble(code, ip0, known)
        })
    }
}

/// What `layout` says of the `len` bytes of code at `offset` of the file, for [`reach::reach`].
pub fn with_known<T>(
    layout: &Layout,
    read: FileRead,
    offset: u64,
    len: u64,
    f: impl FnOnce(&Known) -> T,
) -> T {
    let end = offset + len;
    let within = |&(from, to): &(u64, u64)| {
        let (from, to) = (from.max(offset), to.min(end));
        (from < to).then(|| (from - offset, to - offset))
    };
    let memory = |address: u64, out: &mut [u8]| {
        let at = layout.offset(address, out.len() as u64);
        at.is_some_and(|at| read(at, out))
    };
    let functions = layout.functions.iter().filter(|x| x.0 >= offset);
    f(&Known {
        memory: layout.address(offset).map(|at| (at, &memory as _)),
        functions: functions.filter_map(within).collect(),
        entries: (layout.entries.iter())
            .filter(|&&at| (offset..end).contains(&at))
            .map(|at| at - offset)
            .collect(),
        objects: layout.objects.iter().filter_map(within).collect(),
        holes: layout.holes.iter().filter_map(within).collect(),
        bare: layout.bare(),
        pointers: (layout.pointers.iter())
            .filter(|&&at| (offset..end).contains(&at))
            .map(|at| at - offset)
            .collect(),
    })
}

/// What a scan of `code`, at `offset` of the file `read` reads, finds, without looking in or adding
/// to any cache.
pub fn records(code: &[u8], offset: u64, read: FileRead) -> Vec<Found> {
    // Offsets alone are kept: where the code would be loaded does not change them.
    const AT: u64 = 0x1_0000_0000;
    found_in(&Source::new(read).scan(code, AT, offset), AT)
}

fn found_in(out: &Scan, ip0: u64) -> Vec<Found> {
    let offset = |ip: u64| (ip - ip0) as u32;
    let traps = out.traps.iter().map(|i| (offset(i.ip()), scans::TRAP));
    let tramps = (out.tramps.iter()).map(|t| match t.how {
        How::Site => (offset(t.sys.ip()), offset(t.ip)),
        How::Carrier(_) => (offset(t.ip), scans::CARRIER + (t.ret - t.ip) as u32),
    });
    let suspects = out.suspects.iter().map(|&at| (at, scans::SUSPECT));
    let mut found: Vec<Found> = traps
        .chain(tramps)
        .chain(suspects)
        .map(|(at, begin)| Found { at, begin })
        .collect();
    found.sort_unstable_by_key(|f| f.at);
    found
}

/// The same [`Scan`] from the positions alone: one instruction decoded per record.
fn restore(code: &[u8], ip0: u64, found: &[Found]) -> Scan {
    let mut out = Scan::default();
    for f in found {
        if f.begin == scans::SUSPECT {
            out.suspects.push(f.at);
            continue;
        }
        let at = f.at as usize;
        if f.begin > scans::CARRIER && f.begin < scans::SUSPECT {
            let end = at + (f.begin - scans::CARRIER) as usize;
            let list: Vec<_> = instructions(&code[at..end], ip0 + u64::from(f.at)).collect();
            match carry::carrier(&list, code, ip0) {
                Some(t) => out.tramps.push(t),
                None => out.suspects.extend(pairs(code, at, end)),
            }
            continue;
        }
        let ins =
            Decoder::with_ip(64, &code[at..], ip0 + u64::from(f.at), DecoderOptions::NONE).decode();
        if f.begin == scans::TRAP {
            out.traps.push(ins);
        } else if ins.code() == Code::Syscall {
            let begin = ip0 + u64::from(f.begin);
            out.tramps.push(if begin < ins.ip() {
                sys_tramp(&ins, begin, ins.next_ip(), code, ip0)
            } else {
                let ret = tested(&ins, code, ip0).expect("found there before");
                sys_tramp(&ins, begin, ret, code, ip0)
            });
        } else {
            let begin = f.begin as usize;
            let before: Vec<Instruction> =
                instructions(&code[begin..at], ip0 + u64::from(f.begin)).collect();
            out.tramps
                .extend(fs_tramp(&ins, &before, &|_, _| false, code, ip0));
        }
    }
    out
}

/// Is there a place in `from..=to` that something may jump to?
type Lands<'a> = &'a dyn Fn(u64, u64) -> bool;

fn disassemble(code: &[u8], ip0: u64, known: &Known) -> Scan {
    let found = reach::reach(code, ip0, known);
    let mut out = Scan::default();
    let lands =
        |from: u64, to: u64| (found.targets).any((from - ip0) as usize, (to - ip0) as usize + 1);
    // End of the last fs window: the window after it must not reach into it.
    let mut claimed = 0;
    for &at in &found.sites {
        let recent = leading(code, ip0, &found.starts, at as usize);
        let ins = *recent.last().expect("the site itself");
        // Some jump of the function may lead into the middle of a window.
        let alone = found.wanders(at);
        if ins.code() == Code::Syscall {
            let mut tramp = (!alone)
                .then(|| {
                    window(&recent, recent.len() - 1, &lands, code, ip0)
                        .or_else(|| window_after(&ins, &lands, code, ip0))
                })
                .flatten();
            if !emulates_fs() {
                // The syscall comes first: an fs: access left alone still works.
                while let Some(begin) = tramp.as_ref().map(|t| t.ip)
                    && out
                        .tramps
                        .last()
                        .is_some_and(|t| t.ret > begin && t.sys.code() != Code::Syscall)
                {
                    out.tramps.pop();
                    claimed = out.tramps.last().map_or(0, |t| t.ret);
                }
            }
            match tramp.take().filter(|t| t.ip >= claimed) {
                Some(t) => {
                    claimed = claimed.max(t.ret);
                    out.tramps.push(t);
                }
                None => out.traps.push(ins),
            }
        } else {
            let tramp = fs_tramp(&ins, &[], &lands, code, ip0)
                .or_else(|| {
                    let before = preceding(&recent, claimed)?;
                    fs_tramp(&ins, before, &lands, code, ip0)
                })
                .filter(|t| !alone || (t.ip, t.ret) == (ins.ip(), ins.next_ip()));
            match tramp {
                Some(t) => {
                    claimed = t.ret;
                    out.tramps.push(t);
                }
                None if emulates_fs() => out.traps.push(ins),
                None => {}
            }
        }
    }
    rest(code, ip0, &found, &mut out);
    out
}

/// Each time the bytes of a `syscall` are still in `code` after what `out` changes: a trampoline
/// for the instruction they are in, if it is proven to be one, and a suspect otherwise.
fn rest(code: &[u8], ip0: u64, found: &Reached, out: &mut Scan) {
    let tramps = out.tramps.iter().map(|t| (t.ip, t.ret));
    let traps = out.traps.iter().map(|i| (i.ip(), i.next_ip()));
    let mut taken: Vec<(u64, u64)> = tramps.chain(traps).collect();
    taken.sort_unstable();
    let mut end = ip0;
    let mut at = 0;
    while let Some(next) = reach::syscall_bytes(&code[at..]) {
        let here = at + next;
        at = here + 1;
        let ip = ip0 + here as u64;
        let k = taken.partition_point(|w| w.1 <= ip);
        let after = taken.get(k).map_or(u64::MAX, |w| w.0);
        // One of the two is among bytes that change.
        if end > ip || after <= ip + 1 {
            continue;
        }
        let free = (k.checked_sub(1).map_or(ip0, |k| taken[k].1).max(end), after);
        let lands = |w: &[Instruction]| {
            let (from, to) = (w[0].ip() + 1, w.last().expect("not empty").next_ip());
            (found.targets).any((from - ip0) as usize, (to - ip0) as usize)
        };
        let known = found.covered.has(here) && found.covered.has(here + 1);
        let windows = known.then(|| carry::windows(code, ip0, found, here, free));
        let made = (windows.into_iter().flatten())
            .filter(|w| !lands(w))
            .find_map(|w| carry::carrier(&w, code, ip0));
        match made {
            Some(t) => {
                end = t.ret;
                out.tramps.push(t);
            }
            None => out.suspects.push(here as u32),
        }
    }
}

/// Where the bytes of a `syscall` are in `code`, one of them at least in `from..to`.
fn pairs(code: &[u8], from: usize, to: usize) -> Vec<u32> {
    let mut at = from.saturating_sub(1);
    let end = code.len().min(to + 1);
    let mut out = Vec::new();
    while let Some(next) = reach::syscall_bytes(&code[at..end]) {
        out.push((at + next) as u32);
        at += next + 1;
    }
    out
}

/// The instruction at `at` and the few in a row that lead to it, in order.
fn leading(code: &[u8], ip0: u64, starts: &Bits, mut at: usize) -> Vec<Instruction> {
    let decode = |at: usize| {
        let bytes = &code[at..code.len().min(at + 15)];
        Decoder::with_ip(64, bytes, ip0 + at as u64, DecoderOptions::NONE).decode()
    };
    let mut out = vec![decode(at)];
    while out.len() < LOOK_BACK {
        let Some(from) = (at.saturating_sub(15)..at).rev().find(|&p| starts.has(p)) else {
            break;
        };
        let i = decode(from);
        if from + i.len() != at {
            break;
        }
        out.push(i);
        at = from;
    }
    out.reverse();
    out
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

/// The instructions of `code` in a row.
fn instructions(code: &[u8], ip0: u64) -> impl Iterator<Item = Instruction> {
    Decoder::with_ip(64, code, ip0, DecoderOptions::NONE).into_iter()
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
fn window(all: &[Instruction], k: usize, lands: Lands, code: &[u8], ip0: u64) -> Option<Tramp> {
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
    if lands(begin + 1, sys.ip()) {
        return None;
    }
    Some(sys_tramp(&sys, begin, ret, code, ip0))
}

/// The window of a syscall with no room before it, as in the `read` of glibc (`je; xor eax, eax;
/// syscall; cmp rax, -4096; ja`): it and the comparison of its result, done in the stub.
fn window_after(sys: &Instruction, lands: Lands, code: &[u8], ip0: u64) -> Option<Tramp> {
    let ret = tested(sys, code, ip0)?;
    // Whatever jumps to the comparison would land in the middle of the `jmp`.
    (!lands(sys.ip() + 1, ret - 1)).then(|| sys_tramp(sys, sys.ip(), ret, code, ip0))
}

/// Where the comparison of rax with a constant ends, if that is what follows `sys`. It only
/// changes the flags, and no signal or fault can be seen between the two.
fn tested(sys: &Instruction, code: &[u8], ip0: u64) -> Option<u64> {
    let next = instructions(&code[(sys.next_ip() - ip0) as usize..], sys.next_ip()).next()?;
    let fits = next.code() == Code::Cmp_RAX_imm32 && !carry::has(&next);
    fits.then(|| next.next_ip())
}

/// The trampoline of `sys` for the window `begin..ret`: what comes before it runs before the call
/// in the stub, and what comes after it, after.
fn sys_tramp(sys: &Instruction, begin: u64, ret: u64, code: &[u8], ip0: u64) -> Tramp {
    let part = |from: u64, to: u64| &code[(from - ip0) as usize..(to - ip0) as usize];
    let mut body = body_sys(part(begin, sys.ip()));
    body.extend_from_slice(part(sys.next_ip(), ret));
    Tramp {
        ip: begin,
        ret,
        body,
        relative: Vec::new(),
        sys: *sys,
        how: How::Site,
    }
}

/// Trampoline for an `fs:` access. Redoes the instruction with a free register as the base,
/// holding the fs base loaded from the TEB just before (plus the original base, if any). The
/// window starts at the first of `before`, instructions that move into the stub with it.
fn fs_tramp(
    ins: &Instruction,
    before: &[Instruction],
    lands: Lands,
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
    let mut after = instructions(&code[(ret - ip0) as usize..], ret);
    while ret - begin < JMP_LEN {
        let next = after.next().filter(copyable)?;
        ret = next.next_ip();
    }
    if lands(begin + 1, ret - 1) {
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
        how: How::Site,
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
    // mov rax, fast: turned over, and back by `not rax`, if it has the bytes of a `syscall`.
    let other = carry::holds(&fast.to_le_bytes());
    c.extend_from_slice(&[0x48, 0xB8]);
    c.extend_from_slice(&if other { !fast } else { fast }.to_le_bytes());
    if other {
        c.extend_from_slice(&[0x48, 0xF7, 0xD0]);
    }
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

/// Complete body: the body followed by `jmp ret`, if it goes back, for a stub at `at`.
#[cfg(test)]
fn finish(t: &Tramp, at: u64) -> Vec<u8> {
    let mut c = Vec::new();
    finish_in(t, at, &mut c);
    c
}

/// The same, in place of what `c` has.
fn finish_in(t: &Tramp, at: u64, c: &mut Vec<u8>) {
    c.clear();
    c.extend_from_slice(&t.body);
    for r in &t.relative {
        let rel = r.target.wrapping_sub(at + r.end as u64) as i64;
        let rel = i32::try_from(rel).expect("target out of range (checked earlier)");
        c[r.disp..r.disp + 4].copy_from_slice(&rel.to_le_bytes());
    }
    if !t.lead().back {
        return;
    }
    let ret = t.ret;
    let jmp_em = at + c.len() as u64;
    let rel = ret as i64 - (jmp_em as i64 + JMP_LEN as i64);
    c.push(0xE9);
    c.extend_from_slice(&(rel as i32).to_le_bytes());
}

/// The stub blocks there are.
pub fn blocks() -> Vec<(u64, u64)> {
    BLOCKS.read().map_or_else(|_| Vec::new(), |b| b.clone())
}

/// Rewrites the executable sections of an image loaded at `base`, read from `file`, and returns
/// the points.
pub fn rewrite(elf: &Elf, base: u64, file: &[u8]) -> Points {
    let read = |at: u64, out: &mut [u8]| {
        let bytes = usize::try_from(at)
            .ok()
            .and_then(|at| file.get(at..at.checked_add(out.len())?));
        bytes.map(|b| out.copy_from_slice(b)).is_some()
    };
    let code = crate::elf::code_ranges(read);
    let mut all = Points::default();
    for seg in elf.segments.iter().filter(|s| s.flags & PF_X != 0) {
        let at = base + seg.vaddr;
        let found = rewrite_code(at, seg.filesz, seg.offset, code.as_deref(), None, &read);
        all.sites.extend(found.sites);
        all.suspects.extend(found.suspects);
    }
    all
}

/// Rewrites the parts of `addr..addr+len` (RW memory already filled), which shows the file `read`
/// reads from `offset` on, that are in `code` (see [`crate::elf::code_ranges`]); all of it when the
/// file does not say.
pub fn rewrite_code(
    addr: u64,
    len: u64,
    offset: u64,
    code: Option<&[(u64, u64)]>,
    origin: Option<Origin>,
    read: FileRead,
) -> Points {
    let file = Source::new(read);
    let whole = [(offset, offset + len)];
    let code = code.unwrap_or(&whole);
    let mut all = Points::default();
    let alone = parts(code, offset, len).count() == 1;
    all.suspects = beyond(addr, len, offset, code);
    for (from, to) in parts(code, offset, len) {
        let skip = from - offset;
        let origin = origin.map(|[at, size]| [at + skip, size]);
        let found = rewrite_from(
            addr + skip,
            (to - from) as usize,
            origin,
            from,
            &file,
            alone,
        );
        all.sites.extend(found.sites);
        all.suspects.extend(found.suspects);
        all.read |= found.read;
    }
    all
}

/// The bytes of a `syscall` among the `len` at `addr`, which show the file from `offset` on, that
/// no part of `code` has: what the file does not say to be code may run all the same.
fn beyond(addr: u64, len: u64, offset: u64, code: &[(u64, u64)]) -> Vec<u64> {
    let (mut out, mut at) = (Vec::new(), offset);
    let end = (offset + len, offset + len);
    for (from, to) in parts(code, offset, len).chain([end]) {
        // One of the two may be in the code next to it.
        let (a, b) = (
            at.saturating_sub(1).max(offset),
            (from + 1).min(offset + len),
        );
        if at < from {
            // SAFETY: the caller guarantees the range is readable guest memory.
            let bytes = unsafe { mem::slice(addr + (a - offset), (b - a) as usize) };
            let found = pairs(bytes, 0, bytes.len());
            out.extend(found.iter().map(|&p| addr + (a - offset) + u64::from(p)));
        }
        at = at.max(to);
    }
    out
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
) -> Option<Points> {
    let code = code?;
    let mut parts = parts(code, offset, len);
    let (from, to) = parts.next().filter(|_| parts.next().is_none())?;
    let ([at, size], skip) = (origin?, from - offset);
    let key = ([at + skip, size], (to - from) as usize);
    let patched = known(key, env::var_os(VAR_WITHOUT_TRAMP).is_none())?;
    let mut points = patched.show(addr + skip, key)?;
    plain::whole(addr + skip, key.1, &patched);
    points.suspects.extend(beyond(addr, len, offset, code));
    Some(points)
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

/// Rewrites `addr..addr+len`, which shows `origin`.
/// `alone`: no other code of the mapping is patched.
fn rewrite_from(
    addr: u64,
    len: usize,
    origin: Option<Origin>,
    offset: u64,
    file: &Source,
    alone: bool,
) -> Points {
    // SAFETY: the caller guarantees the range is readable and writable guest memory.
    // Borrowed only while scanning: what follows writes over it.
    let code = unsafe { mem::slice(addr, len) };
    let name = origin.unwrap_or_else(|| scans::hash(code));
    let mut read = origin.is_none();
    let key = (name, len);
    let trampolines = env::var_os(VAR_WITHOUT_TRAMP).is_none();
    if let Some(p) = known(key, trampolines)
        && let Some(mut points) = p.apply(addr)
    {
        if alone && origin.is_some() {
            p.share(addr, key);
        }
        points.read = read;
        plain::whole(addr, len, &p);
        return points;
    }
    let (scan, all) = scan_at(code, addr, origin, offset, file);
    read |= all;
    let mut traps = scan.traps;
    let tramps = scan.tramps;
    let part = |from: u64, to: u64| (from - addr) as usize..(to - addr) as usize;
    let mut before = Vec::new();
    for t in &tramps {
        before.extend_from_slice(&code[part(t.ip, t.ret)]);
    }
    let block = (!tramps.is_empty() && trampolines)
        .then(|| install(&tramps, addr + len as u64, code))
        .flatten();
    // Those with no room near the code, or no place without the bytes of a `syscall` in the
    // distances: they go back to using int3, and what cannot has a gate.
    let placed = |k: usize| (block.as_ref()).is_some_and(|b: &Block| b.placed[k].is_some());
    let left: Vec<&Tramp> = (tramps.iter().enumerate())
        .filter(|&(k, _)| !placed(k))
        .map(|(_, t)| t)
        .collect();
    traps.extend(left.iter().filter(|t| needs_trap(t)).map(|t| t.sys));
    let mut trapped = Vec::new();
    for ins in &traps {
        // SAFETY: the same code, as the program has it there.
        let was = unsafe { mem::slice(ins.ip(), ins.len()) }.to_vec();
        if block.is_none() {
            plain::trapped(ins, was);
        } else {
            trapped.extend_from_slice(&was);
        }
        trap_in_place(ins.ip(), ins.len());
    }
    let mut suspects = scan.suspects;
    for t in left {
        // SAFETY: the same code, now changed.
        let code = unsafe { mem::slice(addr, len) };
        suspects.extend(pairs(code, (t.ip - addr) as usize, (t.ret - addr) as usize));
    }
    suspects.sort_unstable();
    suspects.dedup();
    if let Some(Block {
        pool,
        len: size,
        sites: nos_stubs,
        placed,
    }) = block
    {
        let windows = (tramps.iter().zip(&placed))
            .filter(|(_, at)| at.is_some())
            .map(|(t, _)| (t.ip, (t.ret - t.ip) as usize));
        let (mut was, mut from) = (Vec::new(), 0);
        for (t, at) in tramps.iter().zip(&placed) {
            let to = from + (t.ret - t.ip) as usize;
            if at.is_some() {
                was.extend_from_slice(&before[from..to]);
            }
            from = to;
        }
        was.append(&mut trapped);
        let points = traps.iter().map(|i| (i.ip(), i.len()));
        let (mut writes, mut bytes) = (Vec::new(), Vec::new());
        for (ip, n) in windows.chain(points) {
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
            was,
            sites: traps.clone(),
            suspects: suspects.clone(),
        });
        built::put(name, len, &patched);
        plain::whole(addr, len, &patched);
        keep(key, patched);
    }
    Points {
        sites: traps,
        suspects: suspects.iter().map(|&s| addr + u64::from(s)).collect(),
        read,
    }
}

fn keep(key: Key, patched: Arc<Patched>) {
    let mut kept = BUILT.lock().expect("patch cache");
    kept.retain(|(k, _)| *k != key);
    if kept.len() == BUILT_KEPT {
        kept.remove(0);
    }
    kept.push((key, patched));
}

/// Must this instruction trap where it has no trampoline?
fn needs_trap(t: &Tramp) -> bool {
    t.how == How::Site && (t.sys.code() == Code::Syscall || emulates_fs())
}

fn trap_in_place(ip: u64, len: usize) {
    // SAFETY: `ip..ip+len` is a decoded instruction of an executable segment
    // that is still RW (before `elf_image::protect`), so the write is valid.
    let dst = unsafe { slice::from_raw_parts_mut(ip as *mut u8, len) };
    dst[0] = INT3;
    dst[1..].fill(NOP);
}

/// The same for `ins` alone, proven only now, in `code`, which starts at `ip0`: writes its stub in
/// the `len` writable bytes at `pool`. Returns what to write over it, and where the stub ends.
pub fn carry_off(
    ins: &Instruction,
    code: &[u8],
    ip0: u64,
    pool: (u64, u64),
) -> Option<(Vec<u8>, u64)> {
    let t = carry::carrier(&[*ins], code, ip0)?;
    let near = (t.relative.iter()).all(|r| in_range(pool.0, &[r.target]));
    let at = near.then(|| place(std::slice::from_ref(&t), pool, ip0, code))?[0]?;
    Some((t.patch(at), at + t.size() as u64))
}

/// The stubs of some code.
struct Block {
    pool: u64,
    len: u64,
    /// The int3 points inside the stubs.
    sites: Vec<Instruction>,
    /// Where the stub of each trampoline is. `None`: it has none, and its window is as it was.
    placed: Vec<Option<u64>>,
}

/// Each stub is on such a boundary: packed, as a program has thousands, and every page is a fault.
const STUB_ALIGN: u64 = 16;

/// Writes the stubs in the `len` writable bytes at `pool`, for windows in `code`, which is as it
/// was, each where neither the stub nor what leads to it has the bytes of a `syscall`: all the
/// distances depend on it. One that gets them waits for the places after it.
fn place(tramps: &[Tramp], (pool, len): (u64, u64), addr: u64, code: &[u8]) -> Vec<Option<u64>> {
    let mut placed = vec![None; tramps.len()];
    let (mut body, mut patch) = (Vec::new(), Vec::new());
    // The place after the stub, if that one can be at `at`.
    let mut put = |k: usize, at: u64| {
        let t = &tramps[k];
        if at + t.size() as u64 > pool + len {
            return None;
        }
        finish_in(t, at, &mut body);
        t.patch_in(at, &mut patch);
        // What comes after the code is not at hand.
        patch.push(code.get((t.ret - addr) as usize).copied().unwrap_or(0x05));
        if carry::holds(&body) || carry::holds(&patch) {
            return None;
        }
        // SAFETY: inside the block, writable.
        unsafe { ptr::copy_nonoverlapping(body.as_ptr(), at as *mut u8, body.len()) };
        Some((at + body.len() as u64).next_multiple_of(STUB_ALIGN))
    };
    let mut at = pool;
    let mut waiting: Vec<usize> = Vec::new();
    let mut all = 0..tramps.len();
    loop {
        waiting.retain(|&k| {
            let next = put(k, at);
            placed[k] = next.map(|_| at);
            at = next.unwrap_or(at);
            next.is_none()
        });
        match all.next() {
            Some(k) => {
                let next = put(k, at);
                placed[k] = next.map(|_| at);
                at = next.unwrap_or(at);
                if next.is_none() {
                    waiting.push(k);
                }
            }
            // The rest of the block is theirs.
            None if waiting.is_empty() || at >= pool + len => return placed,
            None => at += STUB_ALIGN,
        }
    }
}

/// Builds the stubs in an RX block near `end` and replaces each window with what leads to its own.
/// None (without altering code) if there is no block within reach of all the points.
fn install(tramps: &[Tramp], end: u64, code: &[u8]) -> Option<Block> {
    if tramps.iter().any(|t| t.size() > STUB_MAX) {
        return None;
    }
    // The block must reach the code, and whatever the moved instructions refer to.
    let ips: Vec<u64> = tramps
        .iter()
        .flat_map(|t| std::iter::once(t.ip).chain(t.relative.iter().map(|r| r.target)))
        .collect();
    let size: u64 = (tramps.iter())
        .map(|t| (t.size() as u64).next_multiple_of(STUB_ALIGN))
        .sum();
    let len = size.next_multiple_of(GRAN);
    let pool = allocate_block(len, &ips, end)?;
    if let Ok(mut b) = BLOCKS.write() {
        b.push((pool, pool + len));
    }
    let mut nos_stubs = Vec::new();
    // The block is RW while the stubs are written; afterwards it becomes RX (W^X).
    let addr = end - code.len() as u64;
    let placed = place(tramps, (pool, len), addr, code);
    for (t, at) in tramps.iter().zip(&placed) {
        let Some(at) = *at else { continue };
        if t.how == How::Site && t.sys.code() == Code::Syscall {
            // Relocated instructions come before the call in the stub, and may come after it too.
            let reloc = t.sys.ip() - t.ip;
            let after = t.ret - t.sys.next_ip();
            let mut ins = t.sys;
            ins.set_ip(at + reloc + CLONE_INT3 as u64);
            nos_stubs.push(ins);
            // The delivery int3 is the last byte of the call; restarting means returning to this
            // point after the relocated instructions.
            let mut delivery = Instruction::with_branch(Code::Jmp_rel32_64, at + reloc)
                .expect("jmp with a 64-bit destination");
            delivery.set_ip(at + t.body.len() as u64 - after - 1);
            nos_stubs.push(delivery);
        }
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
    let mut patch = Vec::new();
    for (t, at) in tramps.iter().zip(&placed) {
        let Some(at) = *at else { continue };
        t.patch_in(at, &mut patch);
        // Not through `mem`, which looks the memory up each time, and there are thousands.
        // SAFETY: `t.ip..t.ret` is the window of decoded instructions, still RW.
        unsafe { ptr::copy_nonoverlapping(patch.as_ptr(), t.ip as *mut u8, patch.len()) };
    }
    Some(Block {
        pool,
        len,
        sites: nos_stubs,
        placed,
    })
}

/// Stub blocks: loader code outside any module.
static BLOCKS: std::sync::RwLock<Vec<(u64, u64)>> = std::sync::RwLock::new(Vec::new());

/// The stubs in `a..b` are gone: something else may be there next.
pub fn forget_blocks(a: u64, b: u64) {
    if let Ok(mut l) = BLOCKS.write() {
        l.retain(|&(begin, _)| !(a..b).contains(&begin));
    }
}

/// execve: the stubs of the old program are gone, except in these ranges.
pub fn keep_blocks(ranges: &[(u64, u64)]) {
    if let Ok(mut l) = BLOCKS.write() {
        l.retain(|&(at, _)| ranges.iter().any(|&(a, b)| (a..b).contains(&at)));
    }
}

/// Is `rip` in a trampoline, with the guest state half-way through?
pub fn em_stub(rip: u64) -> bool {
    BLOCKS
        .read()
        .is_ok_and(|b| b.iter().any(|&(begin, end)| (begin..end).contains(&rip)))
}

/// Where a window starts, the stack pointer there, and a register to put back with what was in it.
pub type Original = (u64, u64, Option<(Register, u64)>);

/// The place in the program's code of what faulted at `rip`, in a stub, with the stack pointer at
/// `rsp`: where the window starts, its stack pointer, and the register the stub had saved, if it had,
/// with what was in it. `None`: it is no stub that goes back to a window.
pub fn original(rip: u64, rsp: u64) -> Option<Original> {
    if !em_stub(rip) {
        return None;
    }
    // SAFETY: in the block, readable, which ends in the next stub or in zeros.
    let list = |from: u64, len: usize| instructions(unsafe { mem::slice(from, len) }, from);
    let most = (align_down(rip, GRAN) + GRAN - rip).min(STUB_MAX as u64) as usize;
    let back = (list(rip, most))
        .take_while(|i| !i.is_invalid())
        .find(|i| i.code() == Code::Jmp_rel32_64)?;
    let ret = back.near_branch_target();
    // The window ends there, and starts with the jump to the stub.
    let (ip, stub) = (ret - 32..=ret - JMP_LEN).rev().find_map(|ip| {
        // SAFETY: code of the program that leads here, or is before what does.
        let bytes = mm::readable(ip).then(|| unsafe { mem::slice(ip, JMP_LEN as usize) })?;
        let to = i32::from_le_bytes(bytes[1..].try_into().ok()?);
        let to = (ip + JMP_LEN).wrapping_add_signed(to.into());
        (bytes[0] == 0xE9 && to <= rip && rip - to < STUB_MAX as u64).then_some((ip, to))
    })?;
    let mut saved = None;
    let done: Vec<Instruction> = list(stub, (rip - stub) as usize).collect();
    for w in done.windows(2) {
        let moves = w[0].mnemonic() == Mnemonic::Lea && w[0].op0_register() == Register::RSP;
        if moves && w[1].code() == Code::Push_r64 {
            saved = Some(w[1].op0_register());
        }
    }
    let Some(r) = saved.filter(|&r| {
        let popped = |i: &Instruction| i.code() == Code::Pop_r64 && i.op0_register() == r;
        !done.iter().any(popped)
    }) else {
        return Some((ip, rsp, None));
    };
    // SAFETY: the stub pushed it there.
    let was = unsafe { mem::read(rsp, 8) };
    Some((ip, rsp + 128 + 8, Some((r, was))))
}

fn align_down(at: u64, to: u64) -> u64 {
    at & !(to - 1)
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
    // 2) ET_EXEC (outside the arena).
    allocate_outside(len, ips, end)
}

/// The same outside the arena: below the image, or well past it (the gap after the image belongs
/// to its other segments and to brk). Windows is asked for each side once, by its bounds.
pub fn allocate_outside(len: u64, ips: &[u64], end: u64) -> Option<u64> {
    const AWAY: u64 = 0x10_0000;
    const PAST: u64 = 0x1000_0000;
    let first = ips.iter().min().copied().unwrap_or(end);
    let last = ips.iter().max().copied().unwrap_or(end);
    let lowest = last.saturating_sub(REACH).next_multiple_of(GRAN).max(GRAN);
    let below = (lowest, first.saturating_sub(AWAY) & !(GRAN - 1), true);
    let above = (
        end.next_multiple_of(GRAN) + PAST,
        (first + REACH) & !(GRAN - 1),
        false,
    );
    [below, above].into_iter().find_map(|(from, to, top)| {
        let at = section::commit_within(len, from, to, top).filter(|&at| in_range(at, ips))?;
        elf_image::register_fixed(at);
        Some(at)
    })
}

/// JMP rel32 reaches -2 GB to +2 GB: every point must be within 2 GB of the block, with room for
/// its length.
pub const REACH: u64 = 0x7000_0000;

pub fn in_range(block: u64, ips: &[u64]) -> bool {
    ips.iter().all(|&ip| block.abs_diff(ip) < REACH)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_where_stubs_were_is_no_stub() {
        let (a, b) = (0x10_0000, 0x11_0000);
        BLOCKS.write().unwrap().push((a, b));
        assert!(em_stub(a) && em_stub(b - 1) && !em_stub(b));
        forget_blocks(b, b + GRAN);
        assert!(em_stub(a));
        forget_blocks(a, b);
        assert!(!em_stub(a));
    }

    /// The disassembly of `code`, whose first byte is known to be an instruction, as are the
    /// `functions`.
    fn scan_known(code: &[u8], ip0: u64, functions: &[(u64, u64)]) -> Scan {
        let mut entries = vec![0];
        entries.extend(functions.iter().map(|f| f.0));
        entries.dedup();
        let known = Known {
            memory: None,
            functions: functions.to_vec(),
            entries,
            objects: Vec::new(),
            holes: Vec::new(),
            bare: false,
            pointers: Vec::new(),
        };
        disassemble(code, ip0, &known)
    }

    /// The same of code that goes on with a `ret`. What the caches keep of it gives the same.
    fn scan(code: &[u8], ip0: u64) -> Scan {
        let mut code = code.to_vec();
        code.push(0xC3);
        let s = scan_known(&code, ip0, &[]);
        let again = restore(&code, ip0, &found_in(&s, ip0));
        let of = |s: &Scan| {
            let tramps = s.tramps.iter();
            (
                tramps
                    .map(|t| (t.ip, t.ret, t.body.clone()))
                    .collect::<Vec<_>>(),
                s.traps.clone(),
                s.suspects.clone(),
            )
        };
        assert_eq!(of(&s), of(&again));
        s
    }

    #[test]
    fn what_has_the_bytes_of_a_syscall_inside_moves_without_them() {
        // mov rax, 0x9090c3050f909090 ; ret
        let s = scan(
            &[0x48, 0xB8, 0x90, 0x90, 0x90, 0x0F, 0x05, 0xC3, 0x90, 0x90],
            0x1000,
        );
        assert_eq!((s.tramps.len(), s.suspects.len()), (1, 0));
        assert!(s.tramps[0].how != How::Site && !carry::holds(&s.tramps[0].body));
        // cmp dword [rdi+15], 5 ; je +0 ; mov eax, 1: jumped to in the middle of what it would take.
        let s = scan(&[0x83, 0x7F, 0x0F, 0x05, 0x74, 0, 0xB8, 1, 0, 0, 0], 0x1000);
        assert_eq!((s.tramps.len(), s.suspects), (0, vec![2]));
    }

    #[test]
    fn a_stub_waits_for_a_place_that_gives_it_other_distances() {
        let mut block = vec![0u8; 0x1000];
        let pool = block.as_mut_ptr() as u64;
        let addr = pool + 0x100_0000;
        // jmp [rip+n]: the stub has that distance too, and what leads to it another.
        let code = [0xFF, 0x25, 0x0F, 0x05, 0, 0, 0xC3];
        let i = Decoder::with_ip(64, &code, addr, DecoderOptions::NONE).decode();
        let mut t = carry::carrier(&[i], &code, addr).expect("a stub");
        // At the first place its own distance would be 0x50f.
        t.relative[0].target = pool + 6 + 0x50F;
        let at = place(&[t.clone(), t.clone()], (pool, 0x1000), addr, &code);
        assert_eq!(at, [Some(pool + 16), Some(pool + 32)]);
        assert_eq!(place(&[t], (pool, 8), addr, &code), [None]);
    }

    #[test]
    fn what_the_file_does_not_call_code_has_a_gate_too() {
        let mut bytes = [0u8; 64];
        for at in [3, 15, 20, 31, 40] {
            bytes[at..at + 2].copy_from_slice(&[0x0F, 0x05]);
        }
        let addr = bytes.as_ptr() as u64;
        let code = [(0x1010, 0x1020), (0x1030, 0x1040)];
        let of = |code: &[(u64, u64)]| -> Vec<u64> {
            (beyond(addr, 64, 0x1000, code).iter().map(|a| a - addr)).collect()
        };
        // Those half in it count.
        assert_eq!(of(&code), [3, 15, 31, 40]);
        assert_eq!(of(&[(0x1000, 0x1040)]), [0u64; 0]);
    }

    fn sites_in(code: &[u8], ip0: u64) -> Vec<Instruction> {
        scan(code, ip0).traps
    }

    #[test]
    fn isolated_syscall_becomes_site() {
        let sites = sites_in(&[0x0F, 0x05, 0xC3], 0x1000);
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].ip(), 0x1000);
        assert_eq!(sites[0].len(), 2);
    }

    #[test]
    fn what_nothing_says_is_code_is_left_alone() {
        // A function of one `ret`, then what reads as `mov eax, 1; syscall; ret`, then a function
        // that does the same.
        let call = [0xB8, 0x01, 0, 0, 0, 0x0F, 0x05, 0xC3];
        let mut code = vec![0xC3];
        code.extend(call);
        code.extend(call);
        let s = scan_known(&code, 0x1000, &[(0, 1), (9, 17)]);
        let at: Vec<u64> = s.tramps.iter().map(|t| t.ip).collect();
        assert_eq!(at, [0x1009]);
        assert!(s.traps.is_empty());
        // Whether that one is a `syscall` is for whoever gets there to say.
        assert_eq!(s.suspects, [6]);
    }

    #[test]
    fn a_table_before_a_function_does_not_move_its_fs_load() {
        // The end of a table, `sub rsp, 0x48` (which the table's last byte would swallow), then
        // `mov rax, fs:[0x28]`.
        let code = [
            0xC3, 0x0B, 0x48, 0x83, 0xEC, 0x48, 0x64, 0x48, 0x8B, 0x04, 0x25, 0x28, 0, 0, 0, 0xC3,
        ];
        let s = scan_known(&code, 0x1000, &[(0, 1), (2, 16)]);
        assert_eq!(s.tramps.len(), 1);
        assert_eq!(s.tramps[0].ip, 0x1006);
    }

    #[test]
    fn a_jump_to_a_place_not_known_leaves_no_window_in_its_function() {
        // mov eax, 1 ; syscall ; jmp [rsi+rax*8]: the jump may lead to the syscall.
        let code = [0xB8, 0x01, 0, 0, 0, 0x0F, 0x05, 0xFF, 0x24, 0xC6];
        let s = scan_known(&code, 0x1000, &[(0, 10)]);
        assert!(s.tramps.is_empty());
        assert_eq!(s.traps[0].ip(), 0x1005);
    }

    #[test]
    fn the_number_a_plt_entry_pushes_is_not_suspect() {
        // ret (start of the table) ; push 0x50F ; jmp to the start
        let code = [0xC3, 0x68, 0x0F, 0x05, 0, 0, 0xE9, 0xF5, 0xFF, 0xFF, 0xFF];
        assert!(scan_known(&code, 0x1000, &[(0, 1)]).suspects.is_empty());
        // The same with a jump elsewhere.
        let code = [0xC3, 0x68, 0x0F, 0x05, 0, 0, 0xE9, 0xF6, 0xFF, 0xFF, 0xFF];
        assert_eq!(scan_known(&code, 0x1000, &[(0, 1)]).suspects, [2]);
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
    fn absolute_fs_with_jump_target_inside_gets_no_window() {
        // je +1 (target = middle of the fs:) ; mov rax, fs:[0x28]
        let code = [
            0x74, 0x01, 0x64, 0x48, 0x8B, 0x04, 0x25, 0x28, 0, 0, 0, 0xC3,
        ];
        assert!(scan(&code, 0x2000).tramps.is_empty());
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

    /// je +12 (to the ret) ; xor eax, eax ; syscall ; cmp rax, -4096 ; ja +0 ; ret
    const READ: [u8; 15] = [
        0x74, 0x0C, 0x31, 0xC0, 0x0F, 0x05, 0x48, 0x3D, 0, 0xF0, 0xFF, 0xFF, 0x77, 0, 0xC3,
    ];

    #[test]
    fn a_syscall_with_no_room_before_it_takes_the_comparison_after_it() {
        let s = scan(&READ, 0x1000);
        assert!(s.traps.is_empty());
        let [t] = &s.tramps[..] else { panic!() };
        assert_eq!((t.ip, t.ret), (0x1004, 0x100C));
        assert!(t.body.ends_with(&READ[6..12]));
        assert_eq!(t.body[t.body.len() - 7], INT3);
        // What is kept of it gives the same one.
        let again = restore(&READ, 0x1000, &found_in(&s, 0x1000));
        assert_eq!((again.tramps[0].ip, again.tramps[0].ret), (t.ip, t.ret));
        assert_eq!(again.tramps[0].body, t.body);
    }

    #[test]
    fn a_comparison_something_jumps_to_stays_in_place() {
        let mut code = READ;
        code[1] = 4;
        let s = scan(&code, 0x1000);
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
            how: How::Site,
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
