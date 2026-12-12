//! Acesso a registradores de uso geral no CONTEXT do Windows, incluindo subregistradores.

use iced_x86::Register;
use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT;

/// Referência ao registrador de 64 bits que contém `r`.
pub fn full_mut(c: &mut CONTEXT, r: Register) -> Result<&mut u64, String> {
    Ok(match r.full_register() {
        Register::RAX => &mut c.Rax,
        Register::RCX => &mut c.Rcx,
        Register::RDX => &mut c.Rdx,
        Register::RBX => &mut c.Rbx,
        Register::RSP => &mut c.Rsp,
        Register::RBP => &mut c.Rbp,
        Register::RSI => &mut c.Rsi,
        Register::RDI => &mut c.Rdi,
        Register::R8 => &mut c.R8,
        Register::R9 => &mut c.R9,
        Register::R10 => &mut c.R10,
        Register::R11 => &mut c.R11,
        Register::R12 => &mut c.R12,
        Register::R13 => &mut c.R13,
        Register::R14 => &mut c.R14,
        Register::R15 => &mut c.R15,
        other => return Err(format!("registrador {other:?} nao suportado")),
    })
}

fn is_high8(r: Register) -> bool {
    matches!(r, Register::AH | Register::BH | Register::CH | Register::DH)
}

/// Lê `r` alinhado à direita (AH é lido como byte alto).
pub fn read(c: &mut CONTEXT, r: Register) -> Result<u64, String> {
    let v = *full_mut(c, r)?;
    Ok(if is_high8(r) { v >> 8 } else { v })
}

/// Escreve `v` em `r` com a semântica do x86: 32 bits zera a metade alta; 8/16 bits preservam o resto.
pub fn write(c: &mut CONTEXT, r: Register, v: u64) -> Result<(), String> {
    let high = is_high8(r);
    let slot = full_mut(c, r)?;
    match r.size() {
        8 => *slot = v,
        4 => *slot = v & 0xffff_ffff,
        2 => *slot = (*slot & !0xffff) | (v & 0xffff),
        1 if high => *slot = (*slot & !0xff00) | ((v & 0xff) << 8),
        1 => *slot = (*slot & !0xff) | (v & 0xff),
        n => return Err(format!("tamanho de registrador {n} invalido")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> CONTEXT {
        // SAFETY: CONTEXT é uma struct de campos inteiros; zero é um valor válido.
        unsafe { std::mem::zeroed() }
    }

    #[test]
    fn write_32_bit_zeroes_the_high_half() {
        let mut c = ctx();
        c.Rax = u64::MAX;
        write(&mut c, Register::EAX, 0x1234_5678).unwrap();
        assert_eq!(c.Rax, 0x1234_5678);
    }

    #[test]
    fn write_8_bit_preserves_the_rest() {
        let mut c = ctx();
        c.Rbx = 0xAABB_CCDD_EEFF_1122;
        write(&mut c, Register::BL, 0x99).unwrap();
        assert_eq!(c.Rbx, 0xAABB_CCDD_EEFF_1199);
    }

    #[test]
    fn ah_reads_and_writes_the_high_byte() {
        let mut c = ctx();
        c.Rax = 0x0000_0000_0000_AB00;
        assert_eq!(read(&mut c, Register::AH).unwrap(), 0xAB);
        write(&mut c, Register::AH, 0x12).unwrap();
        assert_eq!(c.Rax, 0x1200);
    }
}
