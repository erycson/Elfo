//! What is left of the bytes of a `syscall` once the code that is known was followed: code that
//! nothing in the file names, in a gap that also has data. One shape of it proves itself.

use super::*;

impl Walk<'_> {
    /// Takes as code each `syscall` made again when a signal cut it short, and what it leads to.
    pub fn retried(&mut self) {
        let mut at = 0;
        while let Some(site) = self.suspect(at, self.code.len()) {
            at = site + 1;
            if let Some(from) = self.retries(site) {
                // Nothing tells where its function starts, nor what else leads into it.
                self.out.indirect.push(from as u32);
                self.from(from);
            }
        }
    }

    /// `again: ...; syscall; ...; cmp rax, -EINTR; je again`: the start of it, if `site` is the
    /// `syscall`. The comparison and the jump back are six bytes that constants do not hold right
    /// there, and the jump has to lead to where the instructions fall in with the `syscall`.
    fn retries(&self, site: usize) -> Option<usize> {
        const COMPARE: [u8; 4] = [0x48, 0x83, 0xF8, 0xFC];
        const BETWEEN: usize = 4;
        const FAR: usize = 48;
        let mut at = site + 2;
        for _ in 0..BETWEEN {
            if self.code.get(at..at + 6)?.starts_with(&COMPARE) {
                break;
            }
            let i = self.decode(at);
            if i.is_invalid() || i.flow_control() != FlowControl::Next || writes(&i, Register::RAX)
            {
                return None;
            }
            at += i.len();
        }
        let compare = self.code.get(at..at + 6)?;
        if !compare.starts_with(&COMPARE) || compare[4] != 0x74 {
            return None;
        }
        let from = (at + 6).checked_add_signed((compare[5] as i8).into())?;
        let mut p = from;
        while p < site {
            let i = self.decode(p);
            if site - from > FAR || i.is_invalid() || i.flow_control() != FlowControl::Next {
                return None;
            }
            p += i.len();
        }
        (p == site).then_some(from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ret`, padding, and at 16 a function that nothing leads to, in a file that says where its
    /// functions are.
    fn alone(body: &[u8]) -> Reached {
        let mut code = vec![0xCC; 16];
        code[0] = 0xC3;
        code.extend(body);
        // Data, which reads as no instruction: the gap as a whole is not code.
        code.extend([0x06; 16]);
        let known = Known {
            functions: vec![(0, 1)],
            ..Known::default()
        };
        reach(&code, 0x1000, &known)
    }

    #[test]
    fn a_syscall_made_again_after_a_signal_is_one() {
        // mov rax, rbx; syscall; mov ecx, 33; cmp rax, -4; je back; ret
        let mut body = vec![0x48, 0x89, 0xD8, 0x0F, 0x05, 0xB9, 33, 0, 0, 0];
        body.extend([0x48, 0x83, 0xF8, 0xFC, 0x74, 0xF0, 0xC3]);
        let r = alone(&body);
        assert_eq!(r.sites, [19]);
        // Nothing says who else jumps there: no window around it.
        assert!(r.wanders(19));
        // The same, but the jump goes back to the middle of an instruction.
        body[15] = 0xF2;
        assert!(alone(&body).sites.is_empty());
        // What was returned is not what is compared.
        let mut other = vec![0x48, 0x89, 0xD8, 0x0F, 0x05, 0x31, 0xC0];
        other.extend([0x48, 0x83, 0xF8, 0xFC, 0x74, 0xF3, 0xC3]);
        assert!(alone(&other).sites.is_empty());
    }
}
