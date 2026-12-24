//! The Linux FS base. Each thread keeps its own in the TEB (`gs:[0x28]`, the
//! ArbitraryUserPointer field).
//!
//! With the FSGSBASE instructions (every x86-64 processor since 2012, enabled by Windows 10 and
//! later) the base also goes into the FS register itself and guest code runs untouched. Windows
//! zeroes the register when it switches threads: the next `fs:` access then faults, because
//! nothing is mapped near address 0, and the VEH puts the base back and repeats the instruction.
//!
//! Without them, `fs:` accesses are rewritten to read the TEB field (see rewrite.rs) and the VEH
//! emulates the forms that remain: mov, add, sub, and, or, xor, cmp and test (with flags), and
//! the SSE moves. Anything else yields an explicit error.

use crate::alu::{self, Op};
use crate::mem;
use crate::regs;
use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};
use std::arch::asm;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT;
use windows_sys::Win32::System::Threading::IsProcessorFeaturePresent;

/// Offset, within the TEB (gs:), of the field that holds the Linux fs base.
pub const TEB_FS_OFF: u32 = 0x28;

/// `PF_RDWRFSGSBASE_AVAILABLE`.
const PF_FSGSBASE: u32 = 22;

/// Can this thread load the FS register itself? `ELFO_NO_FSGSBASE` forces the emulation.
pub fn native() -> bool {
    static NATIVE: AtomicU8 = AtomicU8::new(0);
    match NATIVE.load(Relaxed) {
        0 => {
            // SAFETY: only queries the processor.
            let yes = unsafe { IsProcessorFeaturePresent(PF_FSGSBASE) } != 0
                && std::env::var_os("ELFO_NO_FSGSBASE").is_none();
            NATIVE.store(1 + u8::from(yes), Relaxed);
            yes
        }
        known => known == 2,
    }
}

/// After a fault: puts the base back if Windows dropped it. True means the instruction is to be
/// repeated, since it may have faulted only for that.
pub fn restore_base() -> bool {
    if !native() {
        return false;
    }
    let want = base();
    let has: u64;
    // SAFETY: `native` says the instruction is available.
    unsafe { asm!("rdfsbase {}", out(reg) has, options(nostack, preserves_flags, nomem)) };
    if has == want {
        return false;
    }
    load(want);
    true
}

fn load(addr: u64) {
    // SAFETY: only called when `native`; the FS register is the guest's, Windows x64 ignores it.
    // A non-canonical address is rejected by `arch_prctl` before it gets here.
    unsafe { asm!("wrfsbase {}", in(reg) addr, options(nostack, preserves_flags, nomem)) };
}

/// Stores the current thread's fs base in the TEB (and in the FS register when possible).
pub fn set_base(addr: u64) {
    // SAFETY: gs points to the current thread's TEB; ArbitraryUserPointer is reserved for the user.
    unsafe { asm!("mov qword ptr gs:[0x28], {}", in(reg) addr, options(nostack, preserves_flags)) };
    if native() {
        load(addr);
    }
}

/// The current thread's fs base (read from the TEB).
pub fn base() -> u64 {
    let v: u64;
    // SAFETY: reads the same TEB field that `set_base` writes.
    unsafe {
        asm!("mov {}, qword ptr gs:[0x28]", out(reg) v, options(nostack, preserves_flags, readonly))
    };
    v
}

/// A fault at `addr`. When FS cannot be loaded, is it of an `fs:` access, which then read its
/// address without the base? Runs it. `None`: it is not, or the program has nothing there.
pub fn access(c: &mut CONTEXT, addr: u64) -> Option<Result<(), String>> {
    if native() {
        return None;
    }
    let mut bytes = [0u8; 15];
    let next = (c.Rip | 0xFFF) + 1;
    let len = if crate::mm::readable(next) {
        15
    } else {
        (next - c.Rip).min(15) as usize
    };
    // SAFETY: the instruction was being executed, and the next page is only read when it is there.
    bytes[..len].copy_from_slice(unsafe { mem::slice(c.Rip, len) });
    let ins = Decoder::with_ip(64, &bytes[..len], c.Rip, DecoderOptions::NONE).decode();
    if ins.is_invalid() || ins.segment_prefix() != Register::FS {
        return None;
    }
    let meant = effective_address(c, &ins).ok()?;
    if meant.wrapping_sub(base()).abs_diff(addr) >= 64 || !crate::mm::mapped(meant) {
        return None;
    }
    let done = emulate(c, &ins);
    if done.is_ok() {
        c.Rip = ins.next_ip();
    }
    Some(done)
}

/// Executes `ins` (an instruction with an fs: operand) on the context.
pub fn emulate(c: &mut CONTEXT, ins: &Instruction) -> Result<(), String> {
    match ins.mnemonic() {
        Mnemonic::Mov => mov(c, ins),
        Mnemonic::Movups
        | Mnemonic::Movaps
        | Mnemonic::Movupd
        | Mnemonic::Movapd
        | Mnemonic::Movdqu
        | Mnemonic::Movdqa
        | Mnemonic::Movq
        | Mnemonic::Movd
        | Mnemonic::Movss
        | Mnemonic::Movsd => vector(c, ins),
        Mnemonic::Inc => step(c, ins, Op::Add),
        Mnemonic::Dec => step(c, ins, Op::Sub),
        Mnemonic::Movzx => extend(c, ins, false),
        Mnemonic::Movsx | Mnemonic::Movsxd => extend(c, ins, true),
        Mnemonic::Add => alu_op(c, ins, Op::Add, true),
        Mnemonic::Sub => alu_op(c, ins, Op::Sub, true),
        Mnemonic::And => alu_op(c, ins, Op::And, true),
        Mnemonic::Or => alu_op(c, ins, Op::Or, true),
        Mnemonic::Xor => alu_op(c, ins, Op::Xor, true),
        Mnemonic::Cmp => alu_op(c, ins, Op::Sub, false),
        Mnemonic::Test => alu_op(c, ins, Op::And, false),
        other => Err(format!(
            "instruction with fs: prefix not emulated yet: {other:?}"
        )),
    }
}

fn mov(c: &mut CONTEXT, ins: &Instruction) -> Result<(), String> {
    if ins.op_count() != 2 {
        return Err(format!(
            "mov fs: with {} operands is not supported",
            ins.op_count()
        ));
    }
    let size = operand_size(ins);
    let v = read_operand(c, ins, 1, size)?;
    write_operand(c, ins, 0, size, v)
}

/// An SSE move between an XMM register and memory (4, 8 or 16 bytes; a narrow load clears the
/// rest of the register).
fn vector(c: &mut CONTEXT, ins: &Instruction) -> Result<(), String> {
    let size = ins.memory_size().size();
    let load = ins.op0_kind() == OpKind::Register;
    let register = ins.op_register(if load { 0 } else { 1 });
    // `movd`/`movq` with a general register.
    if !register.is_xmm() {
        return mov(c, ins);
    }
    let addr = effective_address(c, ins)?;
    // SAFETY: the XMM area of the exception's context, saved and restored by Windows.
    let xmm = unsafe { &mut c.Anonymous.FltSave.XmmRegisters[register.number()] };
    let slot = (&raw mut *xmm).cast::<u8>();
    // SAFETY: at most the 16 bytes of the register; the guest must point to valid memory.
    unsafe {
        if load {
            std::ptr::write_bytes(slot, 0, 16);
            std::ptr::copy_nonoverlapping(addr as *const u8, slot, size);
        } else {
            std::ptr::copy_nonoverlapping(slot, addr as *mut u8, size);
        }
    }
    Ok(())
}

/// inc/dec: add or subtract one, leaving the carry flag alone.
fn step(c: &mut CONTEXT, ins: &Instruction, op: Op) -> Result<(), String> {
    let size = operand_size(ins);
    let a = read_operand(c, ins, 0, size)?;
    let (res, flags) = alu::apply(op, a, 1, size);
    let carry = c.EFlags & alu::CF;
    c.EFlags = alu::merge_flags(c.EFlags, flags & !alu::CF | carry);
    write_operand(c, ins, 0, size, res)
}

/// movzx/movsx/movsxd: a narrow memory operand widened into a register.
fn extend(c: &mut CONTEXT, ins: &Instruction, signed: bool) -> Result<(), String> {
    let from = ins.memory_size().size();
    let v = read_operand(c, ins, 1, from)?;
    let v = if signed { sign_extend(v, from) } else { v };
    write_operand(c, ins, 0, operand_size(ins), v)
}

/// The low `size` bytes of `v` as a signed number.
fn sign_extend(v: u64, size: usize) -> u64 {
    let shift = 64 - 8 * size as u32;
    (((v << shift) as i64) >> shift) as u64
}

/// Arithmetic/logic operation: dst = dst op src. `write` is false for cmp/test (flags only).
fn alu_op(c: &mut CONTEXT, ins: &Instruction, op: Op, write: bool) -> Result<(), String> {
    if ins.op_count() != 2 {
        return Err(format!(
            "{:?} with {} operands is not supported",
            ins.mnemonic(),
            ins.op_count()
        ));
    }
    let size = operand_size(ins);
    let a = read_operand(c, ins, 0, size)?;
    let b = read_operand(c, ins, 1, size)?;
    let (res, flags) = alu::apply(op, a, b, size);
    c.EFlags = alu::merge_flags(c.EFlags, flags);
    if write {
        write_operand(c, ins, 0, size, res)?;
    }
    Ok(())
}

/// Operand size in bytes: that of the destination register, or of the memory operand.
fn operand_size(ins: &Instruction) -> usize {
    if ins.op0_kind() == OpKind::Register {
        ins.op0_register().size()
    } else {
        ins.memory_size().size()
    }
}

fn read_operand(c: &mut CONTEXT, ins: &Instruction, idx: u32, size: usize) -> Result<u64, String> {
    match ins.op_kind(idx) {
        OpKind::Register => regs::read(c, ins.op_register(idx)),
        OpKind::Memory => {
            let addr = effective_address(c, ins)?;
            // SAFETY: address derived from the emulated fs base; the guest must point to valid memory.
            Ok(unsafe { mem::read(addr, size) })
        }
        k if is_imm(k) => Ok(ins.immediate(idx)),
        k => Err(format!("operand {k:?} is not supported in an fs: access")),
    }
}

fn write_operand(
    c: &mut CONTEXT,
    ins: &Instruction,
    idx: u32,
    size: usize,
    v: u64,
) -> Result<(), String> {
    match ins.op_kind(idx) {
        OpKind::Register => regs::write(c, ins.op_register(idx), v),
        OpKind::Memory => {
            let addr = effective_address(c, ins)?;
            // SAFETY: same criterion as the read above.
            unsafe { mem::write(addr, size, v) };
            Ok(())
        }
        k => Err(format!(
            "destination {k:?} is not supported in an fs: access"
        )),
    }
}

/// Effective address with the emulated fs base in place of the real segment.
fn effective_address(c: &mut CONTEXT, ins: &Instruction) -> Result<u64, String> {
    if ins.memory_base() == Register::RIP {
        return Err("RIP-relative fs: access is not supported".into());
    }
    let mut a = base();
    if ins.memory_base() != Register::None {
        a = a.wrapping_add(regs::read(c, ins.memory_base())?);
    }
    if ins.memory_index() != Register::None {
        let idx = regs::read(c, ins.memory_index())?;
        a = a.wrapping_add(idx.wrapping_mul(u64::from(ins.memory_index_scale())));
    }
    Ok(a.wrapping_add(ins.memory_displacement64()))
}

fn is_imm(k: OpKind) -> bool {
    matches!(
        k,
        OpKind::Immediate8
            | OpKind::Immediate8to16
            | OpKind::Immediate8to32
            | OpKind::Immediate8to64
            | OpKind::Immediate16
            | OpKind::Immediate32
            | OpKind::Immediate32to64
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs one `fs:` instruction with `memory` as the thread's fs base.
    fn run(c: &mut CONTEXT, code: &[u8], memory: &mut u64) {
        let ins = iced_x86::Decoder::new(64, code, iced_x86::DecoderOptions::NONE).decode();
        let before = base();
        set_base(memory as *mut u64 as u64);
        let r = emulate(c, &ins);
        set_base(before);
        r.unwrap();
    }

    #[test]
    fn inc_keeps_the_carry_and_movzx_widens() {
        // SAFETY: CONTEXT is a struct of integer fields; zero is a valid value.
        let mut c: CONTEXT = unsafe { std::mem::zeroed() };
        c.EFlags = alu::CF;
        let mut memory = 0xFF;
        // inc dword ptr fs:[0]
        run(&mut c, &[0x64, 0xFF, 0x04, 0x25, 0, 0, 0, 0], &mut memory);
        assert_eq!((memory, c.EFlags & alu::CF), (0x100, alu::CF));
        // movzx eax, byte ptr fs:[1]
        run(
            &mut c,
            &[0x64, 0x0F, 0xB6, 0x04, 0x25, 1, 0, 0, 0],
            &mut memory,
        );
        assert_eq!(c.Rax, 1);
    }

    #[test]
    fn sse_moves_go_through_the_fs_base() {
        // SAFETY: as above.
        let mut c: CONTEXT = unsafe { std::mem::zeroed() };
        let mut memory = [0x1111u64, 0x2222];
        // movups xmm3, fs:[0]
        run(
            &mut c,
            &[0x64, 0x0F, 0x10, 0x1C, 0x25, 0, 0, 0, 0],
            &mut memory[0],
        );
        // movq fs:[8], xmm3
        run(
            &mut c,
            &[0x64, 0x66, 0x0F, 0xD6, 0x1C, 0x25, 8, 0, 0, 0],
            &mut memory[0],
        );
        assert_eq!(memory, [0x1111, 0x1111]);
    }

    #[test]
    fn narrow_operands_keep_their_sign() {
        assert_eq!(sign_extend(0x80, 1), 0xFFFF_FFFF_FFFF_FF80);
        assert_eq!(sign_extend(0x1_7F, 1), 0x7F);
        assert_eq!(sign_extend(0x8000_0000, 4), 0xFFFF_FFFF_8000_0000);
    }
}
