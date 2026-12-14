//! The Wayland wire format: `object, size << 16 | opcode, arguments`, in 32-bit words.

/// Arguments of one request. Reading past the end gives zeros: the caller checks `bad`.
pub struct Args<'a> {
    data: &'a [u8],
    at: usize,
    pub bad: bool,
}

impl<'a> Args<'a> {
    pub fn new(data: &'a [u8]) -> Args<'a> {
        Args {
            data,
            at: 0,
            bad: false,
        }
    }

    pub fn u32(&mut self) -> u32 {
        let Some(b) = self.data.get(self.at..self.at + 4) else {
            self.bad = true;
            return 0;
        };
        self.at += 4;
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }

    pub fn i32(&mut self) -> i32 {
        self.u32() as i32
    }

    /// A string: length with the NUL, bytes, padding.
    pub fn string(&mut self) -> &'a str {
        let n = self.u32() as usize;
        let padded = n.saturating_add(3) & !3;
        let Some(b) = self.data.get(self.at..self.at.saturating_add(padded)) else {
            self.bad = true;
            return "";
        };
        self.at += padded;
        std::str::from_utf8(&b[..n.saturating_sub(1)]).unwrap_or("")
    }
}

/// One event being written.
pub struct Event<'a> {
    out: &'a mut Vec<u8>,
    start: usize,
}

impl<'a> Event<'a> {
    pub fn new(out: &'a mut Vec<u8>, object: u32, opcode: u16) -> Event<'a> {
        let start = out.len();
        out.extend_from_slice(&object.to_le_bytes());
        out.extend_from_slice(&u32::from(opcode).to_le_bytes());
        Event { out, start }
    }

    pub fn u32(self, v: u32) -> Self {
        self.out.extend_from_slice(&v.to_le_bytes());
        self
    }

    pub fn i32(self, v: i32) -> Self {
        self.u32(v as u32)
    }

    /// Fixed point 24.8.
    pub fn fixed(self, v: i32) -> Self {
        self.i32(v.saturating_mul(256))
    }

    pub fn string(self, s: &str) -> Self {
        let n = s.len() + 1;
        self.out.extend_from_slice(&(n as u32).to_le_bytes());
        self.out.extend_from_slice(s.as_bytes());
        self.out
            .resize(self.out.len() + (n.div_ceil(4) * 4 - s.len()), 0);
        self
    }

    pub fn array(self, words: &[u32]) -> Self {
        let mut e = self.u32(words.len() as u32 * 4);
        for &w in words {
            e = e.u32(w);
        }
        e
    }
}

impl Drop for Event<'_> {
    fn drop(&mut self) {
        let size = (self.out.len() - self.start) as u32;
        let at = self.start + 4;
        let opcode = u32::from(self.out[at]) | u32::from(self.out[at + 1]) << 8;
        self.out[at..at + 4].copy_from_slice(&(size << 16 | opcode).to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_and_arguments_agree() {
        let mut out = Vec::new();
        drop(
            Event::new(&mut out, 7, 3)
                .u32(1)
                .string("wl_shm")
                .i32(-2)
                .array(&[9]),
        );
        assert_eq!(out.len(), 8 + 4 + 4 + 8 + 4 + 8);
        assert_eq!(&out[..4], &7u32.to_le_bytes());
        let head = u32::from_le_bytes(out[4..8].try_into().unwrap());
        assert_eq!((head >> 16, head & 0xffff), (out.len() as u32, 3));
        let mut a = Args::new(&out[8..]);
        assert_eq!(
            (a.u32(), a.string(), a.i32(), a.u32()),
            (1, "wl_shm", -2, 4)
        );
        assert!(!a.bad);
    }

    #[test]
    fn short_messages_are_noticed() {
        let mut a = Args::new(&[200, 0, 0, 0]);
        a.string();
        assert!(a.bad);
    }
}
