//! `struct termios` and its bits, as on Linux x86-64.

use crate::shape::shared;

pub const ISTRIP: u32 = 0o40;
pub const INLCR: u32 = 0o100;
pub const IGNCR: u32 = 0o200;
pub const ICRNL: u32 = 0o400;
pub const PARMRK: u32 = 0o10;
pub const IUCLC: u32 = 0o1000;
pub const IXON: u32 = 0o2000;
pub const IXANY: u32 = 0o4000;
pub const IUTF8: u32 = 0o40000;

pub const OPOST: u32 = 0o1;
pub const OLCUC: u32 = 0o2;
pub const ONLCR: u32 = 0o4;
pub const OCRNL: u32 = 0o10;
pub const ONOCR: u32 = 0o20;
pub const ONLRET: u32 = 0o40;
pub const TABDLY: u32 = 0o14000;
pub const XTABS: u32 = 0o14000;

pub const ISIG: u32 = 0o1;
pub const ICANON: u32 = 0o2;
pub const ECHO: u32 = 0o10;
pub const ECHOE: u32 = 0o20;
pub const ECHOK: u32 = 0o40;
pub const ECHONL: u32 = 0o100;
pub const NOFLSH: u32 = 0o200;
pub const TOSTOP: u32 = 0o400;
pub const ECHOCTL: u32 = 0o1000;
pub const ECHOPRT: u32 = 0o2000;
pub const ECHOKE: u32 = 0o4000;
pub const IEXTEN: u32 = 0o100000;
pub const EXTPROC: u32 = 0o200000;

pub const VINTR: usize = 0;
pub const VQUIT: usize = 1;
pub const VERASE: usize = 2;
pub const VKILL: usize = 3;
pub const VEOF: usize = 4;
pub const VTIME: usize = 5;
pub const VMIN: usize = 6;
pub const VSTART: usize = 8;
pub const VSTOP: usize = 9;
pub const VSUSP: usize = 10;
pub const VEOL: usize = 11;
pub const VREPRINT: usize = 12;
pub const VWERASE: usize = 14;
pub const VLNEXT: usize = 15;
pub const VEOL2: usize = 16;

/// What `TCGETS` returns: 36 bytes.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Term {
    pub i: u32,
    pub o: u32,
    pub c: u32,
    pub l: u32,
    pub line: u8,
    pub cc: [u8; 19],
}
shared!(Term {
    i,
    o,
    c,
    l,
    line,
    cc
});

/// What a Linux terminal starts with (`stty sane`).
pub const SANE: Term = Term {
    i: ICRNL | IXON,
    o: OPOST | ONLCR,
    c: 0o277,
    l: ISIG | ICANON | ECHO | ECHOE | ECHOK | ECHOCTL | ECHOKE | IEXTEN,
    line: 0,
    cc: [
        3, 28, 127, 21, 4, 0, 1, 0, 17, 19, 26, 0, 18, 15, 23, 22, 0, 0, 0,
    ],
};

/// `CBAUD` and the speeds its values name, from 0 and from `CBAUDEX`.
const CBAUD: u32 = 0o10017;
const SLOW: [u32; 16] = [
    0, 50, 75, 110, 134, 150, 200, 300, 600, 1200, 1800, 2400, 4800, 9600, 19200, 38400,
];
const FAST: [u32; 15] = [
    57600, 115_200, 230_400, 460_800, 500_000, 576_000, 921_600, 1_000_000, 1_152_000, 1_500_000,
    2_000_000, 2_500_000, 3_000_000, 3_500_000, 4_000_000,
];

impl Term {
    /// The speed that `c_cflag` names; None for one given in numbers (`BOTHER`).
    pub fn speed(&self) -> Option<u32> {
        let bits = (self.c & CBAUD) as usize;
        match bits & 0o10000 {
            0 => Some(SLOW[bits]),
            _ => FAST.get((bits & 0o17).wrapping_sub(1)).copied(),
        }
    }

    pub fn to_bytes(self) -> [u8; 36] {
        let mut b = [0u8; 36];
        for (n, v) in [self.i, self.o, self.c, self.l].iter().enumerate() {
            b[n * 4..n * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        b[16] = self.line;
        b[17..].copy_from_slice(&self.cc);
        b
    }

    pub fn from_bytes(b: &[u8; 36]) -> Term {
        let w = |n: usize| u32::from_le_bytes([b[n], b[n + 1], b[n + 2], b[n + 3]]);
        let mut cc = [0u8; 19];
        cc.copy_from_slice(&b[17..36]);
        Term {
            i: w(0),
            o: w(4),
            c: w(8),
            l: w(12),
            line: b[16],
            cc,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn termios_round_trips_through_its_kernel_layout() {
        assert_eq!(Term::from_bytes(&SANE.to_bytes()), SANE);
        assert_eq!((SANE.i, SANE.o, SANE.l), (0o2400, 0o5, 0o105073));
        assert_eq!(SANE.speed(), Some(38400));
    }
}
