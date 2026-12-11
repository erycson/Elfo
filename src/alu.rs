//! Aritmética inteira com flags do x86 (EFLAGS), usada na emulação de instruções fs:.
//! Funções puras: cada operação recebe o tamanho em bytes e devolve o resultado e as flags.

pub const CF: u32 = 1 << 0;
pub const PF: u32 = 1 << 2;
pub const ZF: u32 = 1 << 6;
pub const SF: u32 = 1 << 7;
pub const OF: u32 = 1 << 11;
const FLAG_MASK: u32 = CF | PF | ZF | SF | OF;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Add,
    Sub,
    And,
    Or,
    Xor,
}

fn mask(size: usize) -> u64 {
    if size >= 8 {
        u64::MAX
    } else {
        (1u64 << (size * 8)) - 1
    }
}

/// Executa `a op b` em operandos de `size` bytes. Devolve (resultado, flags aritméticas).
pub fn apply(op: Op, a: u64, b: u64, size: usize) -> (u64, u32) {
    let m = mask(size);
    let (a, b) = (a & m, b & m);
    let sign = 1u64 << (size * 8 - 1);
    let (res, cf, of) = match op {
        Op::Add => {
            let r = a.wrapping_add(b) & m;
            (r, r < a, ((a ^ r) & (b ^ r) & sign) != 0)
        }
        Op::Sub => {
            let r = a.wrapping_sub(b) & m;
            (r, a < b, ((a ^ b) & (a ^ r) & sign) != 0)
        }
        Op::And => (a & b, false, false),
        Op::Or => (a | b, false, false),
        Op::Xor => (a ^ b, false, false),
    };
    let mut flags = 0;
    if cf {
        flags |= CF;
    }
    if of {
        flags |= OF;
    }
    if res == 0 {
        flags |= ZF;
    }
    if res & sign != 0 {
        flags |= SF;
    }
    if (res as u8).count_ones().is_multiple_of(2) {
        flags |= PF;
    }
    (res, flags)
}

/// Substitui as flags arit. de `eflags` pelas de `new`, preservando o resto.
pub fn merge_flags(eflags: u32, new: u32) -> u32 {
    (eflags & !FLAG_MASK) | new
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sub_igual_da_zero_e_marca_zf() {
        let (r, f) = apply(Op::Sub, 5, 5, 8);
        assert_eq!(r, 0);
        assert_eq!(f & ZF, ZF);
        assert_eq!(f & CF, 0);
    }

    #[test]
    fn sub_com_emprestimo_marca_cf_e_sf() {
        let (r, f) = apply(Op::Sub, 0, 1, 8);
        assert_eq!(r, u64::MAX);
        assert_eq!(f & CF, CF);
        assert_eq!(f & SF, SF);
    }

    #[test]
    fn add_estouro_de_64_bits_marca_cf() {
        let (r, f) = apply(Op::Add, u64::MAX, 1, 8);
        assert_eq!(r, 0);
        assert_eq!(f & CF, CF);
        assert_eq!(f & ZF, ZF);
    }

    #[test]
    fn add_32_bits_zera_o_resto_do_resultado() {
        let (r, _) = apply(Op::Add, 0xFFFF_FFFF, 1, 4);
        assert_eq!(r, 0);
    }

    #[test]
    fn overflow_com_sinal_marca_of() {
        // 0x7f + 1 em 8 bits: estoura o sinal
        let (_, f) = apply(Op::Add, 0x7F, 1, 1);
        assert_eq!(f & OF, OF);
    }

    #[test]
    fn logicas_limpam_cf_e_of() {
        let (r, f) = apply(Op::Xor, 0xF0, 0xFF, 1);
        assert_eq!(r, 0x0F);
        assert_eq!(f & (CF | OF), 0);
    }

    #[test]
    fn merge_preserva_bits_que_nao_sao_flags() {
        assert_eq!(merge_flags(0x202 | ZF, SF), 0x202 | SF);
    }
}
