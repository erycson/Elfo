//! Emulação de instruções com prefixo `fs:`. No Windows não dá para trocar a base de FS
//! em modo usuário, então a base do Linux fica aqui e o acesso é refeito pelo VEH.
//! Emulados: mov, add, sub, and, or, xor, cmp e test (com flags). O resto gera erro explícito.

use crate::alu::{self, Op};
use crate::mem;
use crate::regs;
use iced_x86::{Instruction, Mnemonic, OpKind, Register};
use std::sync::atomic::{AtomicU64, Ordering};
use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT;

/// Base fs emulada. Um thread só nesta etapa; threads virão com estado por thread.
static FS_BASE: AtomicU64 = AtomicU64::new(0);

pub fn set_base(addr: u64) {
    FS_BASE.store(addr, Ordering::Relaxed);
}

pub fn base() -> u64 {
    FS_BASE.load(Ordering::Relaxed)
}

/// Executa `ins` (uma instrução com operando fs:) sobre o contexto.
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
            "instrucao com prefixo fs: ainda nao emulada: {other:?}"
        )),
    }
}

fn mov(c: &mut CONTEXT, ins: &Instruction) -> Result<(), String> {
    if ins.op_count() != 2 {
        return Err(format!(
            "mov fs: com {} operandos nao suportado",
            ins.op_count()
        ));
    }
    let size = operand_size(ins);
    let v = read_operand(c, ins, 1, size)?;
    write_operand(c, ins, 0, size, v)
}

/// Operação aritmética/lógica: dst = dst op src. `write` falso para cmp/test (só flags).
fn alu_op(c: &mut CONTEXT, ins: &Instruction, op: Op, write: bool) -> Result<(), String> {
    if ins.op_count() != 2 {
        return Err(format!(
            "{:?} com {} operandos nao suportado",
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

/// Tamanho em bytes do operando: o do registrador de destino, ou o da memória.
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
            // SAFETY: endereço a partir da base fs emulada; o convidado deve apontar para memória válida.
            Ok(unsafe { mem::read(addr, size) })
        }
        k if is_imm(k) => Ok(ins.immediate(idx)),
        k => Err(format!("operando {k:?} nao suportado no acesso fs:")),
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
            // SAFETY: mesmo critério da leitura acima.
            unsafe { mem::write(addr, size, v) };
            Ok(())
        }
        k => Err(format!("destino {k:?} nao suportado no acesso fs:")),
    }
}

/// Endereço efetivo com a base fs emulada no lugar do segmento real.
fn effective_address(c: &mut CONTEXT, ins: &Instruction) -> Result<u64, String> {
    if ins.memory_base() == Register::RIP {
        return Err("acesso fs: relativo a RIP nao suportado".into());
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
