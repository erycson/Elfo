//! Emulation of instructions with the `fs:` prefix. On Windows the FS base cannot be switched
//! in user mode. The Linux base lives in the current thread's TEB (`gs:[0x28]`, the
//! ArbitraryUserPointer field), so each thread has its own. Absolute `fs:[disp]` accesses are
//! rewritten to read that field (see rewrite.rs). The VEH only handles the forms that remain.
//! Emulated: mov, add, sub, and, or, xor, cmp and test (with flags). Anything else yields an explicit error.

use crate::alu::{self, Op};
use crate::mem;
use crate::regs;
use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use std::arch::asm;
use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT;

/// Offset, within the TEB (gs:), of the field that holds the Linux fs base.
pub const TEB_FS_OFF: u32 = 0x28;

/// Stores the current thread's fs base in the TEB.
pub fn set_base(addr: u64) {
    // SAFETY: gs points to the current thread's TEB; ArbitraryUserPointer is reserved for the user.
    unsafe { asm!("mov qword ptr gs:[0x28], {}", in(reg) addr, options(nostack, preserves_flags)) };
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

/// Executes `ins` (an instruction with an fs: operand) on the context.
pub fn emulate(c: &mut CONTEXT, ins: &Instruction) -> Result<(), String> {
    match ins.mnemonic() {
        Mnemonic::Mov => mov(c, ins),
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
