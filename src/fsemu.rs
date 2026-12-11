//! Emulação de instruções com prefixo `fs:`. No Windows não dá para trocar a base de FS
//! em modo usuário, então a base do Linux é guardada aqui e o acesso é refeito pelo VEH.
//! Só `mov` é emulado por enquanto; as outras formas geram erro explícito.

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

/// Executa `ins` (um mov com operando fs:) sobre o contexto.
pub fn emulate(c: &mut CONTEXT, ins: &Instruction) -> Result<(), String> {
    if ins.mnemonic() != Mnemonic::Mov || ins.op_count() != 2 {
        return Err(format!(
            "instrucao com prefixo fs: ainda nao emulada: {:?}",
            ins.code()
        ));
    }
    let size = ins.memory_size().size();
    match (ins.op0_kind(), ins.op1_kind()) {
        (OpKind::Register, OpKind::Memory) => {
            let addr = effective_address(c, ins)?;
            // SAFETY: endereço calculado a partir da base fs emulada; o convidado deve apontar para memória válida.
            let v = unsafe { mem::read(addr, size) };
            regs::write(c, ins.op0_register(), v)
        }
        (OpKind::Memory, OpKind::Register) => {
            let v = regs::read(c, ins.op1_register())?;
            let addr = effective_address(c, ins)?;
            // SAFETY: mesmo critério da leitura acima.
            unsafe { mem::write(addr, size, v) };
            Ok(())
        }
        (OpKind::Memory, k) if is_imm(k) => {
            let addr = effective_address(c, ins)?;
            // SAFETY: mesmo critério da leitura acima.
            unsafe { mem::write(addr, size, ins.immediate(1)) };
            Ok(())
        }
        _ => Err(format!(
            "forma de instrucao fs: nao suportada: {:?}",
            ins.code()
        )),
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
