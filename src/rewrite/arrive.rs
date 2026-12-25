//! Code proven when the processor gets to it, in a page with [`super::Points::suspects`].
//!
//! Such a page is mapped without execution. The fault taken on arriving says where an instruction
//! starts for sure, and what is reached from there inside the page, through direct jumps, are the
//! instructions that run: a `syscall` among them is one. One with those bytes inside it runs from
//! then on in a stub without them (see [`super::carry`]).
//! What follows a call is not taken for granted: the return is an arrival too.
//!
//! When suspects are left after that, the page stays as it is and what was reached runs in a copy
//! elsewhere, which jumps back to the page (and to the next arrival) where it leaves what is known.

use super::{carry, reach};
use iced_x86::{
    BlockEncoder, BlockEncoderOptions, Code, Decoder, DecoderOptions, FlowControl, Instruction,
    InstructionBlock, MemoryOperand, Mnemonic, OpKind, Register,
};
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::RwLock;

/// An instruction reached, and whether it is a rewritten site (its bytes are an int3).
#[derive(Clone, Copy)]
pub struct Step {
    pub ins: Instruction,
    pub site: bool,
}

/// The original instruction of the rewritten site at an address.
pub type SiteAt<'a> = &'a dyn Fn(u64) -> Option<Instruction>;

/// What runs from `rip` on inside `page`, by address. `code` holds the bytes from `at` on: the
/// page and what an instruction that crosses its bounds needs. Empty: there is no instruction at
/// `rip`.
pub fn reached(
    code: &[u8],
    at: u64,
    page: Range<u64>,
    rip: u64,
    site: SiteAt,
) -> BTreeMap<u64, Step> {
    let step = |ip: u64| {
        if let Some(ins) = site(ip) {
            return Some(Step { ins, site: true });
        }
        let bytes = code.get(ip.checked_sub(at)? as usize..)?;
        let ins = Decoder::with_ip(64, bytes, ip, DecoderOptions::NONE).decode();
        (!ins.is_invalid()).then_some(Step { ins, site: false })
    };
    let mut found = BTreeMap::new();
    let Some(first) = step(rip) else {
        return found;
    };
    found.insert(rip, first);
    let mut next = successors(&first);
    while let Some(start) = next.pop() {
        let mut run: Vec<(u64, Step)> = Vec::new();
        let mut leads = Vec::new();
        let mut ip = start;
        // A run that comes to bytes that are no instruction, or into another one, does not count.
        let whole = loop {
            if !page.contains(&ip) || found.contains_key(&ip) {
                break true;
            }
            let Some(s) = step(ip) else { break false };
            let before = found.range(..ip).next_back();
            let overlaps = before.is_some_and(|(_, b)| b.ins.next_ip() > ip)
                || found.range(ip..s.ins.next_ip()).next().is_some();
            if overlaps {
                break false;
            }
            run.push((ip, s));
            let mut to = successors(&s);
            let follows = to.last() == Some(&s.ins.next_ip());
            if follows {
                to.pop();
            }
            leads.extend(to);
            if !follows {
                break true;
            }
            ip = s.ins.next_ip();
        };
        if whole {
            found.extend(run);
            next.extend(leads);
        }
    }
    found
}

fn near(i: &Instruction) -> bool {
    matches!(
        i.op0_kind(),
        OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64
    )
}

/// Where the processor goes after `s`, as far as it says; what follows it comes last.
fn successors(s: &Step) -> Vec<u64> {
    let i = &s.ins;
    let target = || near(i).then(|| i.near_branch_target());
    match i.flow_control() {
        _ if s.site || i.code() == Code::Syscall => vec![i.next_ip()],
        FlowControl::Next if i.mnemonic() != Mnemonic::Hlt => vec![i.next_ip()],
        FlowControl::ConditionalBranch | FlowControl::XbeginXabortXend => {
            target().into_iter().chain([i.next_ip()]).collect()
        }
        FlowControl::UnconditionalBranch | FlowControl::Call => target().into_iter().collect(),
        _ => Vec::new(),
    }
}

/// Does the processor hold back, for one instruction after `i`, what stops it: a single step and
/// the debug registers?
pub fn blinds(i: &Instruction) -> bool {
    i.op_count() > 0 && i.op0_kind() == OpKind::Register && i.op0_register() == Register::SS
}

/// A copy of code, to run at `at`.
pub struct Moved {
    pub code: Vec<u8>,
    /// The `int3` sites in it.
    pub sites: Vec<Instruction>,
    /// Where `rip` ended up.
    pub entry: u64,
    origins: Vec<Origin>,
}

/// Where the instruction at `at`, in a copy, is in the program's code. `pushed`: the return address
/// of the call it stands for is already on the stack.
#[derive(Clone, Copy)]
struct Origin {
    at: u64,
    of: u64,
    pushed: bool,
}

/// How many times a copy is made again to take the bytes of a `syscall` out of it.
const MOST_TURNS: usize = 32;

/// Makes the copy of `found`, entered at `rip`. `None` if some instruction cannot be moved.
pub fn moved(found: &BTreeMap<u64, Step>, rip: u64, at: u64) -> Option<Moved> {
    let mut list: Vec<Instruction> = Vec::with_capacity(found.len() + 8);
    // For each of `list`: the instruction it is of, whether the return address is pushed.
    let mut of: Vec<(u64, bool)> = Vec::with_capacity(found.len() + 8);
    let mut traps: Vec<(usize, Instruction)> = Vec::new();
    let mut steps = found.values().peekable();
    while let Some(s) = steps.next() {
        let ip = s.ins.ip();
        let mut add = |mut i: Instruction, ip: u64, pushed: bool| {
            i.set_ip(ip);
            list.push(i);
            of.push((s.ins.ip(), pushed));
        };
        if s.site {
            add(Instruction::with(Code::Int3), ip, false);
            for _ in 1..s.ins.len() {
                add(Instruction::with(Code::Nopd), 0, false);
            }
            // The first of these: `add` borrows the list until its last use above.
            traps.push((of.len() - s.ins.len(), s.ins));
        } else if matches!(
            s.ins.flow_control(),
            FlowControl::Call | FlowControl::IndirectCall
        ) {
            // The return address is that of the program's code, as unwinders and what reads
            // through it need.
            let back = s.ins.next_ip();
            let low = Instruction::with1(Code::Pushq_imm32, back as u32 as i32).ok()?;
            let slot = MemoryOperand::with_base_displ_size(Register::RSP, 4, 1);
            let high = Instruction::with2(Code::Mov_rm32_imm32, slot, (back >> 32) as u32).ok()?;
            add(low, ip, false);
            add(high, 0, true);
            add(jump_of(&s.ins)?, 0, true);
        } else {
            add(s.ins, ip, false);
        }
        // What comes next is not next here.
        let follows = successors(s).last() == Some(&s.ins.next_ip());
        let next = steps.peek().map(|n| n.ins.ip());
        if follows && next != Some(s.ins.next_ip()) {
            let jump = Instruction::with_branch(Code::Jmp_rel32_64, s.ins.next_ip()).ok()?;
            list.push(jump);
            of.push((s.ins.next_ip(), false));
        }
    }
    let options = BlockEncoderOptions::RETURN_NEW_INSTRUCTION_OFFSETS;
    // A copy runs with nobody watching it: the bytes of a `syscall` must be nowhere in it.
    let mut turns = 0;
    let made = loop {
        let made = BlockEncoder::encode(64, InstructionBlock::new(&list, at), options).ok()?;
        let Some(pair) = reach::syscall_bytes(&made.code_buffer) else {
            break made;
        };
        turns += 1;
        if turns > MOST_TURNS {
            return None;
        }
        // Some have no offset of their own.
        let k = (made.new_instruction_offsets.iter())
            .rposition(|&o| o != u32::MAX && o as usize <= pair)?;
        let (old, (ip, pushed)) = (list[k], of[k]);
        let new = if old.flow_control() == FlowControl::Next && carry::has(&old) {
            let mut new = carry::without(&old)?;
            // What it keeps on the stack meanwhile could not be told from here.
            if new[0].mnemonic() == Mnemonic::Lea && new[0].op0_register() == Register::RSP {
                return None;
            }
            new[0].set_ip(old.ip());
            new
        } else {
            // It is a distance, or two instructions: they move.
            let nop = Instruction::with(Code::Nopd);
            let mut first = nop;
            first.set_ip(old.ip());
            let mut old = old;
            old.set_ip(0);
            vec![first, old, nop]
        };
        let push = new[0].code() == Code::Pushq_imm32;
        for t in traps.iter_mut().filter(|t| t.0 >= k) {
            t.0 += if t.0 > k { new.len() - 1 } else { 1 };
        }
        of.splice(k..=k, (0..new.len()).map(|n| (ip, pushed || push && n > 0)));
        list.splice(k..=k, new);
    };
    let place = |k: usize| {
        let offset = made.new_instruction_offsets[k];
        (offset != u32::MAX).then(|| at + u64::from(offset))
    };
    let sites: Option<Vec<Instruction>> = traps
        .iter()
        .map(|&(k, mut ins)| {
            ins.set_ip(place(k)?);
            Some(ins)
        })
        .collect();
    let origins: Vec<Origin> = (of.iter().enumerate())
        .filter_map(|(k, &(of, pushed))| {
            Some(Origin {
                at: place(k)?,
                of,
                pushed,
            })
        })
        .collect();
    let entry = list.iter().position(|i| i.ip() == rip).and_then(place)?;
    Some(Moved {
        code: made.code_buffer,
        sites: sites?,
        entry,
        origins,
    })
}

/// The jump a call becomes once its return address is on the stack.
fn jump_of(call: &Instruction) -> Option<Instruction> {
    if near(call) {
        return Instruction::with_branch(Code::Jmp_rel32_64, call.near_branch_target()).ok();
    }
    if call.code() != Code::Call_rm64
        || (call.op0_kind() == OpKind::Register && call.op0_register() == Register::RSP)
    {
        return None;
    }
    let mut jump = *call;
    jump.set_code(Code::Jmp_rm64);
    if call.op0_kind() == OpKind::Memory && call.memory_base() == Register::RSP {
        jump.set_memory_displacement64(call.memory_displacement64().wrapping_add(8));
        jump.set_memory_displ_size(8);
    }
    Some(jump)
}

/// The copies, by where they start.
static COPIES: RwLock<BTreeMap<u64, Vec<Origin>>> = RwLock::new(BTreeMap::new());

/// A copy is in place.
pub fn made(copy: Moved) {
    let Some(first) = copy.origins.first() else {
        return;
    };
    let mut all = COPIES.write().expect("copies poisoned");
    all.insert(first.at, copy.origins);
}

/// The copy that starts at `at` is not to be entered again.
pub fn gone(at: u64) {
    let mut all = COPIES.write().expect("copies poisoned");
    for o in all.remove(&at).into_iter().flatten() {
        crate::veh::remove_site(o.at);
    }
}

/// execve: none is left.
pub fn forget() {
    COPIES.write().expect("copies poisoned").clear();
}

/// The place in the program's code of the instruction at `rip` of a copy, and the stack pointer
/// there, when `rsp` is that of the copy.
pub fn original(rip: u64, rsp: u64) -> Option<(u64, u64)> {
    let all = COPIES.read().ok()?;
    let (_, list) = all.range(..=rip).next_back()?;
    let k = list.binary_search_by_key(&rip, |o| o.at).ok()?;
    let o = list[k];
    Some((o.of, if o.pushed { rsp + 8 } else { rsp }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: u64 = 0x7000_1000;

    fn from(code: &[u8], rip: u64) -> BTreeMap<u64, Step> {
        reached(code, AT, AT..AT + 0x1000, rip, &|_| None)
    }

    #[test]
    fn a_syscall_is_proven_by_what_leads_to_it() {
        // jmp +2 ; <0F 05> ; mov eax, 39 ; syscall ; ret
        let code = [0xEB, 2, 0x0F, 0x05, 0xB8, 39, 0, 0, 0, 0x0F, 0x05, 0xC3];
        let found = from(&code, AT);
        let at: Vec<u64> = found.keys().map(|k| k - AT).collect();
        assert_eq!(at, [0, 4, 9, 11]);
    }

    #[test]
    fn what_follows_a_call_is_not_taken_for_granted() {
        // call +2 ; <0F 05> ; pop rsi ; ret
        let code = [0xE8, 2, 0, 0, 0, 0x0F, 0x05, 0x5E, 0xC3];
        let at: Vec<u64> = from(&code, AT).keys().map(|k| k - AT).collect();
        assert_eq!(at, [0, 7, 8]);
    }

    #[test]
    fn a_run_into_bytes_that_are_no_instruction_does_not_count() {
        // je +2 ; <syscall ; 06, no instruction> after it
        let code = [0x74, 1, 0xC3, 0x0F, 0x05, 0x06];
        let at: Vec<u64> = from(&code, AT).keys().map(|k| k - AT).collect();
        assert_eq!(at, [0, 2]);
        assert!(from(&[0x06], AT).is_empty());
    }

    #[test]
    fn a_copy_leaves_for_the_original_and_calls_with_its_return_address() {
        // nop ; call [rsp+8]
        let code = [0x90, 0xFF, 0x54, 0x24, 0x08];
        let found = from(&code, AT);
        let copy = moved(&found, AT, AT + 0x10_0000).expect("movable");
        assert_eq!(copy.entry, AT + 0x10_0000);
        // push AT+5 ; mov dword [rsp+4], 0 ; jmp [rsp+16]
        assert_eq!(copy.code[1..6], [0x68, 0x05, 0x10, 0x00, 0x70]);
        assert_eq!(copy.code[6..14], [0xC7, 0x44, 0x24, 0x04, 0, 0, 0, 0]);
        assert_eq!(copy.code[14..18], [0xFF, 0xA4, 0x24, 0x10]);
        let jump = copy.origins[3];
        made(copy);
        assert_eq!(original(jump.at, 100), Some((AT + 1, 108)));
        assert_eq!(original(AT + 0x10_0000, 100), Some((AT, 100)));
        assert_eq!(original(jump.at + 1, 100), None);
    }

    #[test]
    fn a_copy_goes_back_where_what_is_known_ends() {
        // mov eax, [rip+0x100] ; <site> ; je far
        let code = [
            0x8B, 0x05, 0x00, 0x01, 0, 0, 0xCC, 0x05, 0x0F, 0x84, 0x00, 0x20, 0, 0,
        ];
        let sys = Decoder::with_ip(64, &[0x0F, 0x05], AT + 6, DecoderOptions::NONE).decode();
        let site = |ip: u64| (ip == AT + 6).then_some(sys);
        let found = reached(&code, AT, AT..AT + 14, AT, &site);
        assert_eq!(found.len(), 3);
        let to = AT + 0x20_0000;
        let copy = moved(&found, AT, to).expect("movable");
        let list: Vec<Instruction> = Decoder::with_ip(64, &copy.code, to, DecoderOptions::NONE)
            .into_iter()
            .collect();
        assert_eq!(list[0].ip_rel_memory_address(), AT + 0x106);
        assert_eq!(copy.sites[0].ip(), list[1].ip());
        assert_eq!(list[1].mnemonic(), Mnemonic::Int3);
        assert_eq!(list[3].near_branch_target(), AT + 0x200E);
        assert_eq!(list[4].near_branch_target(), AT + 14);
    }

    #[test]
    fn a_copy_has_no_bytes_of_a_syscall() {
        // mov rax, 0x9090c3050f909090 ; cmp dword [rdi+15], 5 ; push 0x50f ; mov eax, 0x0f000000 ;
        // add eax, 0xc3 ; jmp [rip+0x50f]
        let code = [
            &[0x48u8, 0xB8, 0x90, 0x90, 0x90, 0x0F, 0x05, 0xC3, 0x90, 0x90][..],
            &[0x83, 0x7F, 0x0F, 0x05, 0x68, 0x0F, 0x05, 0, 0],
            &[0xB8, 0, 0, 0, 0x0F, 0x05, 0xC3, 0, 0, 0],
            &[0xFF, 0x25, 0x0F, 0x05, 0, 0],
        ]
        .concat();
        let found = from(&code, AT);
        assert_eq!(found.len(), 6);
        // One of these has the distance of the last one be those bytes again.
        for to in (0..64).map(|k| AT + 0x1000 + k * 0x1000) {
            let copy = moved(&found, AT, to).expect("movable");
            assert!(!carry::holds(&copy.code), "{:02x?}", copy.code);
            assert_eq!(copy.entry, to);
            // The push, and what sets its byte right with the number on the stack.
            let of: Vec<_> = (copy.origins.iter()).filter(|o| o.of == AT + 14).collect();
            assert!(!of[0].pushed && of[1].pushed);
        }
    }
}
