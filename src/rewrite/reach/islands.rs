//! What is left of the bytes of a `syscall` once the code that is known was followed: code that
//! nothing in the file names, in a gap that also has data. Two things can still be said of one.

use super::*;

/// How far back a function may start, and how many places to try. What the code between them says
/// is little, or it is known already.
const BACK: usize = 1 << 15;
const TRIES: usize = 48;
/// What it takes for a reading to count: that many instructions, jumps that land where another one
/// already did, and that many of the instructions before the bytes at hand. A reading that starts
/// inside an instruction falls in with the true one after a few.
const LONG: usize = 48;
const AGREE: usize = 6;
const SETTLED: usize = 16;
/// Of a longer one, of which there is more to go by, one such jump is enough: loops of assembly.
const LONGER: usize = 96;
/// As many jumps into known code, or into each other, and all that is between two pieces of known
/// code reads as code: where exceptions land, what comes after a call that does not return.
pub const LEADS: usize = 2;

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

    /// Settles the bytes that are inside an instruction of code that agrees with itself. Nothing is
    /// patched by this: were such code data, its bytes would never run, and none is changed.
    ///
    /// What there is to fear is a real `syscall` that the reading does not see, because it started
    /// in the middle of an instruction, or in data that code follows. The first goes away within a
    /// few instructions, which are not counted ([`SETTLED`]); as to the second, a reading never goes
    /// past what does not go on (`jmp`, `ret`), so there would have to be such data where a function
    /// seems to start, and jumps in it that agree with each other.
    pub fn islands(&mut self) {
        let mut at = 0;
        while let Some(place) = self.suspect(at, self.code.len()) {
            at = place + 1;
            if self.out.inside.has(place) && self.out.inside.has(place + 1) {
                continue;
            }
            if self.dispatches(place) {
                self.out.inside.set_run(place, 2);
                continue;
            }
            // Something of the right alignment, as functions have it.
            if place.is_multiple_of(16) || self.out.targets.has(place) {
                continue;
            }
            let low = self
                .out
                .covered
                .last(place.saturating_sub(BACK), place)
                .map_or(place.saturating_sub(BACK), |p| p + 1);
            let mut tries = 0;
            let mut start = place;
            while start > low && tries < TRIES {
                start -= 1;
                if self.begins(start, low) {
                    tries += 1;
                    if self.island(start, place) {
                        break;
                    }
                }
            }
        }
    }

    /// May a function start at `at`? What comes before it is padding, or known code.
    fn begins(&self, at: usize, low: usize) -> bool {
        if matches!(self.code[at], 0x90 | 0xCC | 0x00) {
            return false;
        }
        at == low && at != 0 && self.out.covered.has(at - 1)
            || at.is_multiple_of(16)
                && at > 0
                && (matches!(self.code[at - 1], 0x90 | 0xCC | 0xC3)
                    || self.code[at.saturating_sub(16)..at]
                        .windows(2)
                        .any(|w| w == [0x0F, 0x1F]))
    }

    /// Reads from `start` on, inside one function. Does it settle `place`?
    fn island(&mut self, start: usize, place: usize) -> bool {
        let before = (self.out.sites.len(), self.out.indirect.len());
        self.attempt = Some(Attempt {
            to: self.code.len(),
            alone: true,
            ..Attempt::default()
        });
        self.from(start);
        let attempt = self.attempt.take().expect("put there above");
        let starts = &self.out.starts;
        let mut early: Vec<u32> = attempt.found.iter().map(|f| f.0).collect();
        early.sort_unstable();
        let settled = early.iter().filter(|&&at| (at as usize) < place).count() > SETTLED;
        let (found, agree) = (attempt.found.len(), attempt.agree);
        let good = !attempt.failed
            && settled
            && (found >= LONG && agree >= AGREE || found >= LONGER && agree > 0)
            && self.out.covered.has(place)
            && self.out.covered.has(place + 1)
            && !starts.has(place);
        if good {
            self.settle(&attempt.found);
        }
        self.forget(&attempt.found, before);
        good
    }

    /// The bytes of the instructions `found` are inside them.
    pub fn settle(&mut self, found: &[(u32, u8)]) {
        for &(at, len) in found {
            // A `syscall` seen this way is not proven to be one. It ends in its two bytes.
            let end = at as usize + usize::from(len);
            if !self.code[..end].ends_with(&[0x0F, 0x05])
                || self.decode(at as usize).code() != Code::Syscall
            {
                self.out.inside.set_run(at as usize, len.into());
            }
        }
    }

    /// Is `place` in the distance of the first instruction of `mov rax, [rip+d]; mov r11, fs:[rax];
    /// jmp [r11+n]`? A table of those is what libraries of OpenGL call through, and only pointers
    /// lead there.
    fn dispatches(&self, place: usize) -> bool {
        const REST: [u8; 7] = [0x64, 0x4C, 0x8B, 0x18, 0x41, 0xFF, 0xA3];
        (place.saturating_sub(5)..place.saturating_sub(2)).any(|at| {
            self.code[at..].starts_with(&[0x48, 0x8B, 0x05])
                && self.code[at + 7..].starts_with(&REST)
        })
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

    /// `times` over: `again: call next; next: test eax, eax; je again`.
    fn tests(times: usize) -> Vec<u8> {
        [0xE8, 0, 0, 0, 0, 0x85, 0xC0, 0x74, 0xF7].repeat(times)
    }

    fn settled(r: &Reached, at: usize) -> bool {
        r.inside.has(at) && r.inside.has(at + 1)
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

    #[test]
    fn code_that_agrees_with_itself_settles_what_is_inside_its_instructions() {
        // ... ; mov ecx, 0x50F; ret
        let mut body = tests(20);
        let at = 16 + body.len() + 1;
        body.extend([0xB9, 0x0F, 0x05, 0, 0, 0xC3]);
        let r = alone(&body);
        assert!(settled(&r, at));
        // It is taken for code in nothing else.
        assert!(!r.covered.has(at) && !r.starts.has(at - 1));
        // Too little to go by.
        let mut body = tests(4);
        let at = 16 + body.len() + 1;
        body.extend([0xB9, 0x0F, 0x05, 0, 0, 0xC3]);
        assert!(!settled(&alone(&body), at));
    }

    #[test]
    fn a_syscall_in_such_code_stays_suspect() {
        // ... ; mov eax, 39; syscall; ret
        let mut body = tests(20);
        let at = 16 + body.len() + 5;
        body.extend([0xB8, 39, 0, 0, 0, 0x0F, 0x05, 0xC3]);
        let r = alone(&body);
        assert!(!settled(&r, at) && r.sites.is_empty());
        // After a `jmp` nothing is read: the B9 before this one may be data.
        let mut body = tests(20);
        let at = 16 + body.len() + 3;
        body.extend([0xEB, 0x01, 0xB9, 0x0F, 0x05, 0, 0, 0xC3]);
        assert!(!settled(&alone(&body), at));
    }

    #[test]
    fn the_distance_in_an_entry_of_a_dispatch_table_is_no_syscall() {
        // mov rax, [rip+0x50F99]; mov r11, fs:[rax]; jmp [r11+8]
        let mut body = vec![0x48, 0x8B, 0x05, 0x99, 0x0F, 0x05, 0x00];
        body.extend([0x64, 0x4C, 0x8B, 0x18, 0x41, 0xFF, 0xA3, 8, 0, 0, 0]);
        assert!(settled(&alone(&body), 20));
        body[7] = 0x65;
        assert!(!settled(&alone(&body), 20));
    }
}
