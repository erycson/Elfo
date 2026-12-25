//! Instructions that carry the bytes of a `syscall` inside them: in a constant, a displacement or
//! the distance of a jump. Where they are, a jump into their middle would run that `syscall` with
//! nobody in between, so each one proven to be an instruction moves to a stub, written there without
//! those bytes, and a jump takes its place.
//!
//! A direct jump or call stays, and leads to a stub that jumps on: the distance is another one, and
//! a call still leaves its own return address, on the stack and in the processor.

use super::{
    How, LEA_RED_ZONE_LOW, LEA_RED_ZONE_TOP, Lead, Relative, SCRATCH, Tramp, bit, movable, reach,
    registers,
};
use iced_x86::{
    Code, Decoder, DecoderOptions, Encoder, FlowControl, Instruction, MemoryOperand, Mnemonic,
    OpKind, Register,
};

/// Are the bytes of a `syscall` in there?
pub fn holds(bytes: &[u8]) -> bool {
    reach::syscall_bytes(bytes).is_some()
}

/// Are they in `i`, wherever it is?
pub fn has(i: &Instruction) -> bool {
    Piece::of(i, i.ip()).is_none_or(|p| p.holds())
}

/// The bytes of an instruction, and where in them is a displacement that depends on where it is.
struct Piece {
    bytes: Vec<u8>,
    relative: Option<(usize, u64)>,
}

impl Piece {
    fn new(bytes: Vec<u8>, ip: u64) -> Piece {
        let mut decoder = Decoder::with_ip(64, &bytes, ip, DecoderOptions::NONE);
        let i = decoder.decode();
        let relative = (i.is_ip_rel_memory_operand()).then(|| {
            let offsets = decoder.get_constant_offsets(&i);
            (offsets.displacement_offset(), i.ip_rel_memory_address())
        });
        Piece { bytes, relative }
    }

    fn of(i: &Instruction, ip: u64) -> Option<Piece> {
        let mut encoder = Encoder::new(64);
        encoder.encode(i, ip).ok()?;
        Some(Piece::new(encoder.take_buffer(), ip))
    }

    /// Has it the bytes of a `syscall` wherever it is?
    fn holds(&self) -> bool {
        let Some((at, _)) = self.relative else {
            return holds(&self.bytes);
        };
        let mut bytes = self.bytes.clone();
        bytes[at..at + 4].fill(0);
        holds(&bytes)
    }
}

/// The trampoline that takes the place of the instructions `window`, in a row in `code`, which
/// starts at `ip0`. `None` if one cannot move, or cannot be written without those bytes.
pub(super) fn carrier(window: &[Instruction], code: &[u8], ip0: u64) -> Option<Tramp> {
    let (first, last) = (window.first()?, window.last()?);
    let of = |i: &Instruction| &code[(i.ip() - ip0) as usize..(i.next_ip() - ip0) as usize];
    if window.len() == 1 && first.flow_control() != FlowControl::Next {
        return through(first, of(first));
    }
    let (mut body, mut relative) = (Vec::new(), Vec::new());
    let mut add = |p: Piece| {
        if body.last() == Some(&0x0F) && p.bytes[0] == 0x05 {
            body.push(super::NOP);
        }
        let at = body.len();
        body.extend_from_slice(&p.bytes);
        relative.extend(p.relative.map(|(disp, target)| Relative {
            disp: at + disp,
            end: body.len(),
            target,
        }));
    };
    for i in window {
        if !movable(i) {
            return None;
        }
        let own = Piece::new(of(i).to_vec(), i.ip());
        if !own.holds() {
            add(own);
            continue;
        }
        for j in without(i)? {
            add(Piece::of(&j, i.ip())?);
        }
    }
    let lead = Lead {
        bytes: [0xE9, 0, 0, 0],
        len: 1,
        back: true,
    };
    (last.next_ip() - first.ip() >= super::JMP_LEN).then(|| Tramp {
        ip: first.ip(),
        ret: last.next_ip(),
        body,
        relative,
        sys: *first,
        how: How::Carrier(lead),
    })
}

/// The same for one that goes elsewhere: what is left in its place leads to a jump that goes there.
fn through(i: &Instruction, bytes: &[u8]) -> Option<Tramp> {
    let mut lead = Lead {
        bytes: [0; 4],
        len: 0,
        back: false,
    };
    let (jump, target): (&[u8], u64) = if i.is_ip_rel_memory_operand() {
        let last = match i.code() {
            Code::Jmp_rm64 => 0xE9,
            Code::Call_rm64 => 0xE8,
            _ => return None,
        };
        if i.segment_prefix() == Register::FS {
            return None;
        }
        // The return address stays what it was: prefixes that say nothing make up the length.
        let fill = if last == 0xE8 { bytes.len() - 5 } else { 0 };
        lead.bytes.get_mut(..fill)?.fill(0x67);
        *lead.bytes.get_mut(fill)? = last;
        lead.len = fill as u8 + 1;
        (&[0xFF, 0x25], i.ip_rel_memory_address())
    } else {
        let near = i.op_count() == 1 && i.op0_kind() == OpKind::NearBranch64;
        let known = matches!(i.code(), Code::Call_rel32_64 | Code::Jmp_rel32_64)
            || i.flow_control() == FlowControl::ConditionalBranch && i.is_jcc_near();
        let opcode = bytes.len().checked_sub(4).filter(|_| near && known)?;
        lead.bytes
            .get_mut(..opcode)?
            .copy_from_slice(&bytes[..opcode]);
        lead.len = opcode as u8;
        (&[0xE9], i.near_branch_target())
    };
    let mut body = jump.to_vec();
    body.extend([0; 4]);
    let relative = Relative {
        disp: jump.len(),
        end: body.len(),
        target,
    };
    Some(Tramp {
        ip: i.ip(),
        ret: i.next_ip(),
        body,
        relative: vec![relative],
        sys: *i,
        how: How::Carrier(lead),
    })
}

/// Instructions that do what `i` does, flags included, none of them with the bytes of a `syscall`.
pub fn without(i: &Instruction) -> Option<Vec<Instruction>> {
    let good = |list: Vec<Instruction>| {
        let clean = (list.iter()).all(|j| Piece::of(j, i.ip()).is_some_and(|p| !p.holds()));
        clean.then_some(list)
    };
    again(i)
        .into_iter()
        .map(|j| vec![j])
        .find_map(good)
        .or_else(|| pushed(i).and_then(good))
        .or_else(|| loaded(i).into_iter().find_map(good))
        .or_else(|| parts(i).into_iter().find_map(good))
}

/// `i` in the other forms the processor has for it.
fn again(i: &Instruction) -> Vec<Instruction> {
    let mut out = Vec::new();
    if i.memory_base() == Register::None || i.is_ip_rel_memory_operand() {
        return out;
    }
    let (base, index) = (i.memory_base(), i.memory_index());
    let swaps = i.memory_index_scale() == 1 && base.is_gpr64() && index.is_gpr64();
    for swap in [false, true] {
        let mut j = *i;
        if swap {
            if !swaps || base == Register::RSP {
                break;
            }
            j.set_memory_base(index);
            j.set_memory_index(base);
        }
        for size in [1, 8] {
            j.set_memory_displ_size(size);
            out.push(j);
        }
    }
    out
}

/// `push imm32`: another number, one byte of which is then set right.
fn pushed(i: &Instruction) -> Option<Vec<Instruction>> {
    if i.code() != Code::Pushq_imm32 {
        return None;
    }
    let number = i.immediate(0) as u32;
    let at = reach::syscall_bytes(&number.to_le_bytes())?;
    let push = Instruction::with1(Code::Pushq_imm32, (number ^ 0xF0 << (8 * at)) as i32).ok()?;
    let byte = MemoryOperand::with_base_displ(Register::RSP, at as i64);
    let right = Instruction::with2(Code::Mov_rm8_imm8, byte, 0x0F).ok()?;
    Some(vec![push, right])
}

/// What to take from a number to add it later.
const APART: [i32; 5] = [0x11, 0x1111, 0x11_1111, 0x1111_1111, 1];

fn lea(to: Register, from: Register, distance: i64) -> Instruction {
    let from = MemoryOperand::with_base_displ(from, distance);
    Instruction::with2(Code::Lea_r64_m, to, from).expect("lea of a 64-bit register")
}

/// Ways of leaving the 64 bits of `number` in `r`.
fn number(r: Register, number: u64) -> Vec<Vec<Instruction>> {
    let mov = |n: u64| Instruction::with2(Code::Mov_r64_imm64, r, n).expect("mov of a number");
    let turn = Instruction::with1(Code::Bswap_r64, r).expect("bswap of a 64-bit register");
    let mut out = vec![vec![mov(number.swap_bytes()), turn]];
    for apart in APART {
        let less = number.wrapping_sub(apart as u64);
        out.push(vec![mov(less), lea(r, r, apart.into())]);
        out.push(vec![mov(less.swap_bytes()), turn, lea(r, r, apart.into())]);
    }
    out
}

/// `mov` of a number to a register: the number comes otherwise. Of any other use of a number: it
/// comes in a register.
fn loaded(i: &Instruction) -> Vec<Vec<Instruction>> {
    if i.op_count() < 2 || i.is_ip_rel_memory_operand() && i.op1_kind() == OpKind::Memory {
        return Vec::new();
    }
    let to = i.op0_register();
    if i.mnemonic() == Mnemonic::Mov
        && i.op0_kind() == OpKind::Register
        && (to.is_gpr64() || to.is_gpr32())
        && is_number(i.op1_kind())
    {
        let wide = if to.is_gpr64() {
            i.immediate(1)
        } else {
            u64::from(i.immediate(1) as u32)
        };
        return number(to.full_register(), wide);
    }
    let last = i.op_count() - 1;
    let Some(plain) = with_register(i).filter(|_| is_number(i.op_kind(last))) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for r in spare(i) {
        for mut list in number(r, i.immediate(last)) {
            if i.mnemonic() == Mnemonic::Imul {
                // imul r, x, n: imul s, x; mov r, s.
                let (size, mov) = if to.is_gpr64() {
                    (Code::Imul_r64_rm64, Code::Mov_r64_rm64)
                } else {
                    (Code::Imul_r32_rm32, Code::Mov_r32_rm32)
                };
                let s = if to.is_gpr64() {
                    r
                } else {
                    r.full_register32()
                };
                let mut times = *i;
                times.set_code(size);
                times.set_op0_register(s);
                list.push(times);
                list.extend(Instruction::with2(mov, to, s));
            } else {
                let mut op = *i;
                op.set_code(plain);
                op.set_op1_kind(OpKind::Register);
                op.set_op1_register(match i.op_kind(last) {
                    OpKind::Immediate16 => sized(r, Register::AX),
                    OpKind::Immediate32 => sized(r, Register::EAX),
                    _ => r,
                });
                list.push(op);
            }
            out.extend(aside(r, list));
        }
    }
    out
}

/// `r` in the size of `like`, the first register of that size.
fn sized(r: Register, like: Register) -> Register {
    like + r.number() as u32
}

fn is_number(kind: OpKind) -> bool {
    matches!(
        kind,
        OpKind::Immediate16 | OpKind::Immediate32 | OpKind::Immediate64 | OpKind::Immediate32to64
    )
}

/// The form of `i` that takes its number from a register.
fn with_register(i: &Instruction) -> Option<Code> {
    use Mnemonic::{Adc, Add, And, Cmp, Imul, Mov, Or, Sbb, Sub, Test, Xor};
    let all = match i.mnemonic() {
        Add => [Code::Add_rm16_r16, Code::Add_rm32_r32, Code::Add_rm64_r64],
        Or => [Code::Or_rm16_r16, Code::Or_rm32_r32, Code::Or_rm64_r64],
        Adc => [Code::Adc_rm16_r16, Code::Adc_rm32_r32, Code::Adc_rm64_r64],
        Sbb => [Code::Sbb_rm16_r16, Code::Sbb_rm32_r32, Code::Sbb_rm64_r64],
        And => [Code::And_rm16_r16, Code::And_rm32_r32, Code::And_rm64_r64],
        Sub => [Code::Sub_rm16_r16, Code::Sub_rm32_r32, Code::Sub_rm64_r64],
        Xor => [Code::Xor_rm16_r16, Code::Xor_rm32_r32, Code::Xor_rm64_r64],
        Cmp => [Code::Cmp_rm16_r16, Code::Cmp_rm32_r32, Code::Cmp_rm64_r64],
        Mov => [Code::Mov_rm16_r16, Code::Mov_rm32_r32, Code::Mov_rm64_r64],
        Test => [
            Code::Test_rm16_r16,
            Code::Test_rm32_r32,
            Code::Test_rm64_r64,
        ],
        Imul if i.op_count() == 3 && !i.op0_register().is_gpr16() => [
            Code::Imul_r32_rm32,
            Code::Imul_r32_rm32,
            Code::Imul_r64_rm64,
        ],
        _ => return None,
    };
    match i.op_kind(i.op_count() - 1) {
        OpKind::Immediate16 => Some(all[0]),
        OpKind::Immediate32 => Some(all[1]),
        OpKind::Immediate32to64 => Some(all[2]),
        _ => None,
    }
}

/// `i` with its address made in two steps.
fn parts(i: &Instruction) -> Vec<Vec<Instruction>> {
    let (base, index) = (i.memory_base(), i.memory_index());
    let memory = (0..i.op_count()).any(|k| i.op_kind(k) == OpKind::Memory);
    let far = i.is_ip_rel_memory_operand();
    if !memory || !far && !(base.is_gpr64() || base == Register::None && index.is_gpr64()) {
        return Vec::new();
    }
    if index.is_gpr32() {
        return Vec::new();
    }
    let whole = i.memory_displacement64();
    let mut out = Vec::new();
    for r in into(i).into_iter().chain(spare(i)) {
        let own = into(i) == Some(r);
        let ways: &[i32] = if far { &[0] } else { &APART };
        for &apart in ways {
            let distance = whole.wrapping_sub(apart as u64) as i64;
            let first = if far {
                let there = MemoryOperand::with_base_displ(Register::RIP, whole as i64);
                Instruction::with2(Code::Lea_r64_m, r, there).ok()
            } else if i32::try_from(distance).is_err() {
                None
            } else if base == Register::None {
                Instruction::with2(Code::Mov_rm64_imm32, r, distance as i32).ok()
            } else {
                Some(lea(r, base, distance))
            };
            let Some(first) = first else { continue };
            let mut then = *i;
            then.set_memory_base(r);
            then.set_memory_displacement64(apart as u64);
            then.set_memory_displ_size(u32::from(apart != 0) * 8);
            let list = vec![first, then];
            if own {
                out.push(list);
            } else {
                out.extend(aside(r, list));
            }
        }
    }
    out
}

/// A register that `i` only writes, all of it: a load, or the making of an address.
fn into(i: &Instruction) -> Option<Register> {
    let to = i.op0_register();
    let writes = matches!(
        i.mnemonic(),
        Mnemonic::Mov | Mnemonic::Lea | Mnemonic::Movzx | Mnemonic::Movsx | Mnemonic::Movsxd
    );
    (writes && i.op0_kind() == OpKind::Register && (to.is_gpr64() || to.is_gpr32()))
        .then(|| to.full_register())
        .filter(|&r| r != i.memory_index() && r != Register::RSP)
}

/// Registers `i` has nothing to do with. None if the stack pointer is one it works on: it is moved
/// to save one of them.
fn spare(i: &Instruction) -> Vec<Register> {
    let stack = i.is_stack_instruction()
        || (0..i.op_count()).any(|k| {
            i.op_kind(k) == OpKind::Register && i.op_register(k).full_register() == Register::RSP
        });
    let used = registers(i);
    (SCRATCH.iter().copied())
        .filter(|&r| !stack && used & bit(r) == 0)
        .collect()
}

/// `list` with `r` saved around it, past what the program keeps below its stack pointer.
fn aside(r: Register, mut list: Vec<Instruction>) -> Option<Vec<Instruction>> {
    const MOVED: u64 = 128 + 8;
    for i in &mut list {
        if i.memory_base() == Register::RSP {
            i.set_memory_displacement64(i.memory_displacement64().wrapping_add(MOVED));
            i.set_memory_displ_size(8);
        }
    }
    let one = |bytes: &[u8]| Decoder::new(64, bytes, DecoderOptions::NONE).decode();
    let mut out = vec![
        one(&LEA_RED_ZONE_LOW),
        Instruction::with1(Code::Push_r64, r).ok()?,
    ];
    out.append(&mut list);
    out.push(Instruction::with1(Code::Pop_r64, r).ok()?);
    out.push(one(&LEA_RED_ZONE_TOP));
    Some(out)
}

/// The windows that would take the bytes at `at`, an offset in `code`, out of it: the best first.
/// `free` is what no other window has.
pub fn windows(
    code: &[u8],
    ip0: u64,
    found: &reach::Reached,
    at: usize,
    free: (u64, u64),
) -> Vec<Vec<Instruction>> {
    let start = |p: usize| {
        (p.saturating_sub(14)..=p)
            .rev()
            .find(|&q| found.starts.has(q))
    };
    let decode = |p: usize| {
        let bytes = &code[p..code.len().min(p + 15)];
        Decoder::with_ip(64, bytes, ip0 + p as u64, DecoderOptions::NONE).decode()
    };
    let (Some(a), Some(b)) = (start(at), start(at + 1)) else {
        return Vec::new();
    };
    let long = |i: &Instruction| i.len() as u64 >= super::JMP_LEN;
    let within = |w: &Vec<Instruction>| {
        free.0 <= w[0].ip() && w.last().expect("not empty").next_ip() <= free.1
    };
    let mut own = vec![decode(a)];
    if b != a {
        own.push(decode(b));
    }
    let mut out: Vec<Vec<Instruction>> = (own.iter().rev())
        .filter(|i| long(i))
        .map(|&i| vec![i])
        .collect();
    // Neighbours come along only where every jump is known.
    if !found.wanders(at as u32) {
        let end = |w: &[Instruction]| w.last().expect("not empty").next_ip();
        let mut after = own.clone();
        while end(&after) - after[0].ip() < super::JMP_LEN {
            let next = (end(&after) - ip0) as usize;
            if next >= code.len() || !found.starts.has(next) {
                break;
            }
            let i = decode(next);
            if !movable(&i) {
                break;
            }
            after.push(i);
        }
        let mut before = own;
        while end(&before) - before[0].ip() < super::JMP_LEN {
            let first = (before[0].ip() - ip0) as usize;
            let Some(p) = first.checked_sub(1).and_then(start) else {
                break;
            };
            let i = decode(p);
            // Padding may sit just before the entry of a function called through a pointer.
            if i.next_ip() != before[0].ip()
                || !movable(&i)
                || matches!(i.mnemonic(), Mnemonic::Nop | Mnemonic::Int3)
            {
                break;
            }
            before.insert(0, i);
        }
        for w in [after, before] {
            if w.len() > 1 && end(&w) - w[0].ip() >= super::JMP_LEN {
                out.push(w);
            }
        }
    }
    out.retain(within);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc,
    };

    /// Where things are in the block of [`Bench`]: what sets the registers, the code, the data, the
    /// stubs and the stack pointer.
    const START: u64 = 0;
    const CODE: u64 = 0x1000;
    const DATA: u64 = 0x2000;
    const STUBS: u64 = 0x4000;
    const STACK: u64 = 0x7000;
    const SIZE: u64 = 0x8000;
    /// What the code comes to if it goes on, and the function or the place its distances lead to.
    const END: u64 = 0xF00;
    const REACHED: u64 = 0xF80;

    /// Runs code with every register known, and says what it leaves.
    struct Bench(u64);

    /// The registers in the order of their numbers, the flags, and what is in memory.
    #[derive(PartialEq, Debug)]
    struct Left {
        registers: Vec<u64>,
        data: Vec<u8>,
        stack: Vec<u8>,
    }

    impl Bench {
        fn new() -> Bench {
            // SAFETY: a new block, where the system wants it.
            let at = unsafe {
                VirtualAlloc(
                    std::ptr::null(),
                    SIZE as usize,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_EXECUTE_READWRITE,
                )
            };
            assert!(!at.is_null());
            Bench(at as u64)
        }

        fn bytes(&self, at: u64, len: u64) -> &'static mut [u8] {
            // SAFETY: inside the block, which is never freed and which one test alone uses.
            unsafe { mem::slice_mut(self.0 + at, len as usize) }
        }

        fn write(&self, at: u64, bytes: &[u8]) {
            self.bytes(at, bytes.len() as u64).copy_from_slice(bytes);
        }

        /// Runs what is at [`CODE`] with these flags.
        fn run(&self, flags: u64) -> Left {
            for (k, b) in self.bytes(DATA, STUBS - DATA).iter_mut().enumerate() {
                *b = (k * 7 + k / 256) as u8;
            }
            for (k, b) in self.bytes(STACK - 0x1000, 0x2000).iter_mut().enumerate() {
                *b = (k * 5 + k / 256) as u8;
            }
            // rax to r15, the flags, and the stack pointer of the caller.
            let mut state: [u64; 18] = std::array::from_fn(|k| 0x1234_5678_9ABC * (k as u64 + 3));
            (state[4], state[6], state[7], state[16]) =
                (self.0 + STACK, self.0 + DATA, 24, flags | 0x202);
            let at = state.as_mut_ptr() as u64;
            let mut c = Vec::new();
            for r in [0x53, 0x55, 0x56, 0x57] {
                c.push(r); // push rbx, rbp, rsi, rdi
            }
            for r in 0x54..=0x57 {
                c.extend([0x41, r]); // push r12..r15
            }
            // mov r, [rax+8k] or the other way.
            let each = |c: &mut Vec<u8>, op: u8, k: u8| {
                c.extend([0x48 | (k >> 3) << 2, op, 0x40 | (k & 7) << 3, 8 * k]);
            };
            c.extend([0x48, 0xB8]); // mov rax, state
            c.extend(at.to_le_bytes());
            c.extend([0x48, 0x89, 0xA0, 136, 0, 0, 0]); // mov [rax+136], rsp
            c.extend([0xFF, 0xB0, 128, 0, 0, 0, 0x9D]); // push [rax+128] ; popfq
            for k in 1..16 {
                each(&mut c, 0x8B, k);
            }
            c.extend([0x48, 0xA1]); // mov rax, [state]
            c.extend(at.to_le_bytes());
            c.push(0xE9);
            let end = START + c.len() as u64 + 4;
            c.extend(((CODE - end) as u32).to_le_bytes());
            self.write(START, &c);
            c.clear();
            c.extend([0x48, 0xA3]); // mov [state], rax
            c.extend(at.to_le_bytes());
            c.extend([0x48, 0xB8]);
            c.extend(at.to_le_bytes());
            for k in 1..16 {
                each(&mut c, 0x89, k);
            }
            c.extend([0x48, 0x8B, 0xA0, 136, 0, 0, 0]); // mov rsp, [rax+136]
            c.extend([0x9C, 0x8F, 0x80, 128, 0, 0, 0]); // pushfq ; pop [rax+128]
            for r in (0x5C..=0x5F).rev() {
                c.extend([0x41, r]);
            }
            c.extend([0x5F, 0x5E, 0x5D, 0x5B, 0xFC, 0xC3]); // pop ... ; cld ; ret
            assert!(c.len() as u64 <= REACHED - END);
            self.write(CODE + END, &c);
            // SAFETY: the code just written, which keeps what the caller needs kept.
            unsafe {
                let run: extern "system" fn() = std::mem::transmute(self.0 + START);
                run();
            }
            // The number of the stack pointer of the caller is of no interest.
            let registers = std::hint::black_box(&mut state)[..17].to_vec();
            // What the program keeps below its stack pointer is its own; past it nothing is.
            let own = registers[4] - 128 - self.0;
            Left {
                registers,
                data: self.bytes(DATA, STUBS - DATA).to_vec(),
                stack: self.bytes(own, STACK + 0x1000 - own).to_vec(),
            }
        }
    }

    /// Runs `code` as it is, and with a stub in its place.
    fn same(bench: &Bench, code: &[u8]) {
        assert!(holds(code), "{code:02x?}");
        let ip = bench.0 + CODE;
        let list: Vec<Instruction> = Decoder::with_ip(64, code, ip, DecoderOptions::NONE)
            .into_iter()
            .collect();
        let t = carrier(&list, code, ip).unwrap_or_else(|| panic!("no stub for {code:02x?}"));
        let stubs = (bench.0 + STUBS, 0x1000);
        for flags in [0, 0x8D5] {
            let fill = |first: &[u8]| {
                bench.bytes(CODE, 0x1000).fill(0xCC);
                bench.write(CODE, first);
                let end = code.len() as u64;
                let jump = |from: u64, to: u64| {
                    let mut c = vec![0xE9];
                    c.extend(((to - from - 5) as u32).to_le_bytes());
                    bench.write(CODE + from, &c);
                };
                jump(end, END);
                // Where a distance of 0x50F leads: a pointer to a function, or the function.
                let there = end + 0x50F;
                match (code[0], code[1]) {
                    (0xFF, 0x15) => {
                        let at = bench.0 + CODE + there + 8;
                        bench.write(CODE + there, &at.to_le_bytes());
                        bench.write(CODE + there + 8, &[0x48, 0xFF, 0xC2, 0xC3]);
                    }
                    (0xFF, 0x25) => {
                        let at = bench.0 + CODE + there + 8;
                        bench.write(CODE + there, &at.to_le_bytes());
                        bench.write(CODE + there + 8, &[0x48, 0xFF, 0xC2]);
                        jump(there + 11, END);
                    }
                    (0xE8, _) => bench.write(CODE + there, &[0x48, 0xFF, 0xC2, 0xC3]),
                    _ => {
                        bench.write(CODE + there, &[0x48, 0xFF, 0xC2]);
                        jump(there + 3, END);
                    }
                }
            };
            fill(code);
            let own = bench.run(flags);
            bench.bytes(STUBS, 0x1000).fill(0xCC);
            fill(code);
            let at = super::super::place(std::slice::from_ref(&t), stubs, ip, code)[0]
                .expect("room for a stub");
            let patch = t.patch(at);
            assert_eq!(patch.len(), code.len());
            fill(&patch);
            assert!(
                !holds(&patch) && !holds(bench.bytes(STUBS, 0x1000)),
                "{code:02x?}"
            );
            assert_eq!(bench.run(flags), own, "{code:02x?} as {:02x?}", t.body);
        }
    }

    #[test]
    fn a_stub_does_what_the_instruction_does() {
        let bench = Bench::new();
        let codes: &[&[u8]] = &[
            // mov rax, 0x9090c3050f909090 ; mov r9, the same ; mov edi, 0x50f
            &[0x48, 0xB8, 0x90, 0x90, 0x90, 0x0F, 0x05, 0xC3, 0x90, 0x90],
            &[0x49, 0xB9, 0x90, 0x90, 0x90, 0x0F, 0x05, 0xC3, 0x90, 0x90],
            &[0xBF, 0x0F, 0x05, 0, 0],
            // mov dword [rsi], n ; mov qword [rsi+8], n ; mov word [rsi], n
            &[0xC7, 0x06, 0x0F, 0x05, 0x11, 0x22],
            &[0x48, 0xC7, 0x46, 0x08, 0x0F, 0x05, 0, 0xF0],
            &[0x66, 0xC7, 0x06, 0x0F, 0x05],
            // add r9d, n ; adc rdx, n ; sbb [rsi], n ; cmp qword [rsp+16], n
            &[0x41, 0x81, 0xC1, 0x0F, 0x05, 0, 0],
            &[0x48, 0x81, 0xD2, 0x0F, 0x05, 0, 0x80],
            &[0x81, 0x1E, 0x0F, 0x05, 0, 0],
            &[0x48, 0x81, 0x7C, 0x24, 0x10, 0x0F, 0x05, 0, 0],
            // and word [rsi], n ; test eax, n ; sub rax, n ; cmp eax, n ; test dword [rsi], n
            &[0x66, 0x81, 0x26, 0x0F, 0x05],
            &[0xA9, 0x0F, 0x05, 0, 0],
            &[0x48, 0x2D, 0x0F, 0x05, 0, 0],
            &[0x3D, 0x0F, 0x05, 0, 0],
            &[0xF7, 0x06, 0x0F, 0x05, 0, 0],
            // imul rax, rdi, n ; imul r9d, [rsi], n
            &[0x48, 0x69, 0xC7, 0x0F, 0x05, 0, 0],
            &[0x44, 0x69, 0x0E, 0x0F, 0x05, 0, 0],
            // push n
            &[0x68, 0x0F, 0x05, 0, 0],
            &[0x68, 0, 0x0F, 0x05, 0x80],
            // mov rax, [rsi+0x50f] ; mov rsi, [rsi+0x50f] ; mov [rsi+0x50f], rdi
            &[0x48, 0x8B, 0x86, 0x0F, 0x05, 0, 0],
            &[0x48, 0x8B, 0xB6, 0x0F, 0x05, 0, 0],
            &[0x48, 0x89, 0xBE, 0x0F, 0x05, 0, 0],
            // lea rdx, [rsi+rdi*4+0x50f] ; add [rsp+0x50f], rax ; inc byte [rsi+rdi+0x50f]
            &[0x48, 0x8D, 0x94, 0xBE, 0x0F, 0x05, 0, 0],
            &[0x48, 0x01, 0x84, 0x24, 0x0F, 0x05, 0, 0],
            &[0xFE, 0x84, 0x3E, 0x0F, 0x05, 0, 0],
            // movups xmm0, [rsi+0x50f] ; movups [rsi+0x50f], xmm0 ; movzx eax, byte [rdi+rsi+n]
            &[0x0F, 0x10, 0x86, 0x0F, 0x05, 0, 0],
            &[0x0F, 0x11, 0x86, 0x0F, 0x05, 0, 0],
            &[0x0F, 0xB6, 0x84, 0x37, 0x0F, 0x05, 0, 0],
            // add dword [rsi+15], 5 ; mov edi, edi
            &[0x83, 0x46, 0x0F, 0x05, 0x89, 0xFF],
            // mov eax, 0x0f000000 ; add eax, 0xc3
            &[0xB8, 0, 0, 0, 0x0F, 0x05, 0xC3, 0, 0, 0],
            // mov eax, [rip+0x50f] ; mov [rip+0x50f], eax ; lea rax, [rip+0x50f] ; add [rip+n], edx
            &[0x8B, 0x05, 0x0F, 0x05, 0, 0],
            &[0x89, 0x05, 0x0F, 0x05, 0, 0],
            &[0x48, 0x8D, 0x05, 0x0F, 0x05, 0, 0],
            &[0x01, 0x15, 0x0F, 0x05, 0, 0],
            // call, jmp, jz, jo, call [rip+n], jmp [rip+n]
            &[0xE8, 0x0F, 0x05, 0, 0],
            &[0xE9, 0x0F, 0x05, 0, 0],
            &[0x0F, 0x84, 0x0F, 0x05, 0, 0],
            &[0x0F, 0x80, 0x0F, 0x05, 0, 0],
            &[0xFF, 0x15, 0x0F, 0x05, 0, 0],
            &[0xFF, 0x25, 0x0F, 0x05, 0, 0],
        ];
        for code in codes {
            same(&bench, code);
        }
    }

    #[test]
    fn what_cannot_be_written_otherwise_is_not_moved() {
        let one = |code: &[u8]| {
            let i = Decoder::with_ip(64, code, 0x1000, DecoderOptions::NONE).decode();
            carrier(&[i], code, 0x1000).is_some()
        };
        // Too short for a jump; an access through `fs:`.
        assert!(!one(&[0x83, 0x46, 0x0F, 0x05]));
        assert!(!one(&[0x64, 0x48, 0x8B, 0x04, 0x25, 0x0F, 0x05, 0, 0]));
    }
}
