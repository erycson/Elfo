//! x86 integer arithmetic with flags (EFLAGS), used to emulate fs: instructions.
//! Pure functions: each operation takes the size in bytes and returns the result and the flags.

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

/// Executes `a op b` on operands of `size` bytes. Returns (result, arithmetic flags).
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

/// Replaces the arithmetic flags of `eflags` with those of `new`, preserving the rest.
pub fn merge_flags(eflags: u32, new: u32) -> u32 {
    (eflags & !FLAG_MASK) | new
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sub_equal_gives_zero_and_sets_zf() {
        let (r, f) = apply(Op::Sub, 5, 5, 8);
        assert_eq!(r, 0);
        assert_eq!(f & ZF, ZF);
        assert_eq!(f & CF, 0);
    }

    #[test]
    fn sub_with_borrow_sets_cf_and_sf() {
        let (r, f) = apply(Op::Sub, 0, 1, 8);
        assert_eq!(r, u64::MAX);
        assert_eq!(f & CF, CF);
        assert_eq!(f & SF, SF);
    }

    #[test]
    fn add_64_bit_overflow_sets_cf() {
        let (r, f) = apply(Op::Add, u64::MAX, 1, 8);
        assert_eq!(r, 0);
        assert_eq!(f & CF, CF);
        assert_eq!(f & ZF, ZF);
    }

    #[test]
    fn add_32_bits_zeroes_the_rest_of_the_result() {
        let (r, _) = apply(Op::Add, 0xFFFF_FFFF, 1, 4);
        assert_eq!(r, 0);
    }

    #[test]
    fn signed_overflow_sets_of() {
        // 0x7f + 1 in 8 bits: sign overflow
        let (_, f) = apply(Op::Add, 0x7F, 1, 1);
        assert_eq!(f & OF, OF);
    }

    #[test]
    fn logic_ops_clear_cf_and_of() {
        let (r, f) = apply(Op::Xor, 0xF0, 0xFF, 1);
        assert_eq!(r, 0x0F);
        assert_eq!(f & (CF | OF), 0);
    }

    #[test]
    fn merge_preserves_non_flag_bits() {
        assert_eq!(merge_flags(0x202 | ZF, SF), 0x202 | SF);
    }
}
