//! Instructions read ahead by several threads. Most of the time of a walk goes to decoding, which
//! depends on nothing but the bytes: all of the code is decoded in a row first, and the walk finds
//! there what it would have decoded. What it finds, and so what it does, is the same as without.

use super::*;
use std::sync::Mutex;

/// Less code than this is walked in less time than it takes to get threads to help.
const LEAST: usize = 4 << 20;
/// What one thread takes at a time.
const SHARE: usize = 1 << 20;
const THREADS: usize = 8;

/// The length of the instruction at each place, half a byte for each. Zero for one that does more
/// than go on with the next, or that was not come to.
pub struct Ahead(Vec<u8>);

impl Ahead {
    pub fn none() -> Ahead {
        Ahead(Vec::new())
    }

    /// Reads all of `code`, if it is worth it, there are processors for it and there is room.
    pub fn of(code: &[u8]) -> Ahead {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(THREADS));
        if code.len() < LEAST || threads < 3 {
            return Ahead::none();
        }
        let mut lengths = Vec::new();
        // Refused under a tight memory limit: the walk does without.
        if lengths.try_reserve_exact(code.len() / 2 + 1).is_err() {
            return Ahead::none();
        }
        lengths.resize(code.len() / 2 + 1, 0u8);
        let shares = Mutex::new(lengths.chunks_mut(SHARE / 2).enumerate());
        let work = || {
            loop {
                let share = shares.lock().map(|mut s| s.next());
                let Ok(Some((n, out))) = share else {
                    return;
                };
                read(code, n * SHARE, out);
            }
        };
        std::thread::scope(|s| {
            for _ in 1..threads {
                // Without one of them the others do its part.
                if (std::thread::Builder::new().spawn_scoped(s, work)).is_err() {
                    break;
                }
            }
            work();
        });
        Ahead(lengths)
    }

    /// The length of the instruction at `at`, if it was read and only goes on with the next.
    pub fn plain(&self, at: usize) -> Option<usize> {
        let pair = *self.0.get(at / 2)?;
        Some(usize::from(pair >> (at % 2 * 4) & 15)).filter(|&len| len != 0)
    }
}

/// Decodes what `out` is for, from `from` on. In the middle of an instruction it soon falls in with
/// the others.
fn read(code: &[u8], from: usize, out: &mut [u8]) {
    let mut decoder = Decoder::with_ip(64, code, 0, DecoderOptions::NONE);
    let mut i = Instruction::default();
    let end = code.len().min(from + out.len() * 2);
    let mut at = from;
    while at < end {
        decoder.set_position(at).expect("inside the code");
        decoder.decode_out(&mut i);
        if i.is_invalid() {
            at += 1;
            continue;
        }
        if Step::is_plain(&i) {
            out[(at - from) / 2] |= (i.len() as u8) << (at % 2 * 4);
        }
        at += i.len();
    }
}

/// What the walk has to know of an instruction.
pub struct Step {
    pub len: usize,
    pub flow: Flow,
    /// A `syscall`, or an access through `fs`.
    pub site: bool,
    /// Where a direct jump or call leads, if it is in the code, or what a `lea` takes the address of.
    pub to: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Flow {
    Next,
    /// `lea` of something in the code.
    Address,
    Branch,
    Jump,
    Call,
    CallThrough,
    /// A jump through a register or a table; or through a pointer at a fixed place.
    JumpThrough,
    JumpPointer,
    /// It does not go on.
    End,
}

impl Step {
    /// Does it only go on with the next one, with nothing to note of it?
    fn is_plain(i: &Instruction) -> bool {
        i.flow_control() == FlowControl::Next
            && i.mnemonic() != Mnemonic::Hlt
            && i.segment_prefix() != Register::FS
            && !(i.mnemonic() == Mnemonic::Lea && i.is_ip_rel_memory_operand())
    }

    /// Of the usual forms of a jump, a call and `ret`, which take no decoder.
    pub fn short(code: &[u8], at: usize) -> Option<Step> {
        let rest = &code[at..];
        let near = |len: usize| {
            let by = i32::from_le_bytes(*rest[len - 4..].first_chunk()?);
            Some((len, by as isize))
        };
        let (flow, (len, by)) = match *rest {
            [0x70..=0x7F, by, ..] => (Flow::Branch, (2, by as i8 as isize)),
            [0xEB, by, ..] => (Flow::Jump, (2, by as i8 as isize)),
            [0x0F, 0x80..=0x8F, ..] => (Flow::Branch, near(6)?),
            [0xE9, _, ..] => (Flow::Jump, near(5)?),
            [0xE8, _, ..] => (Flow::Call, near(5)?),
            [0xC3, ..] => {
                return Some(Step {
                    len: 1,
                    flow: Flow::End,
                    site: false,
                    to: None,
                });
            }
            _ => return None,
        };
        let to = (at + len).checked_add_signed(by);
        Some(Step {
            len,
            flow,
            site: false,
            to: to.filter(|&to| to < code.len()),
        })
    }

    /// Of `i`, decoded in code that starts at `ip0` and has `size` bytes.
    pub fn of(i: &Instruction, ip0: u64, size: usize) -> Step {
        let inside = |address: u64| {
            let at = address.wrapping_sub(ip0);
            (at < size as u64).then_some(at as usize)
        };
        let near = matches!(
            i.op0_kind(),
            OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64
        );
        let mut to = near.then(|| i.near_branch_target()).and_then(inside);
        let flow = match i.flow_control() {
            FlowControl::Next if i.mnemonic() == Mnemonic::Hlt => Flow::End,
            FlowControl::Next => {
                if i.mnemonic() == Mnemonic::Lea && i.is_ip_rel_memory_operand() {
                    to = inside(i.ip_rel_memory_address());
                }
                if to.is_some() {
                    Flow::Address
                } else {
                    Flow::Next
                }
            }
            FlowControl::UnconditionalBranch => Flow::Jump,
            FlowControl::ConditionalBranch | FlowControl::XbeginXabortXend => Flow::Branch,
            FlowControl::Call => Flow::Call,
            FlowControl::IndirectCall => Flow::CallThrough,
            // One through a pointer at a fixed place, as those of the PLT, leads elsewhere.
            FlowControl::IndirectBranch
                if i.op0_kind() == OpKind::Register || i.memory_index() != Register::None =>
            {
                Flow::JumpThrough
            }
            FlowControl::IndirectBranch => Flow::JumpPointer,
            FlowControl::Return | FlowControl::Exception => Flow::End,
            FlowControl::Interrupt if i.mnemonic() == Mnemonic::Int3 => Flow::End,
            FlowControl::Interrupt => Flow::Next,
        };
        Step {
            len: i.len(),
            flow,
            site: i.code() == Code::Syscall || i.segment_prefix() == Register::FS,
            to,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes with no order to them, the same each time, and those of every usual jump among them.
    fn mixed(len: usize) -> Vec<u8> {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        (0..len)
            .map(|_| match next() >> 56 {
                n @ 0..=47 => {
                    b"\xE8\xE9\xEB\xC3\x0F\x05\x74\x80\x00\x00\xFF\xFF\x48\x8D\x05\x64"
                        [n as usize % 16]
                }
                _ => (next() >> 32) as u8,
            })
            .collect()
    }

    #[test]
    fn what_was_read_ahead_is_what_the_decoder_says() {
        let code = mixed(3 * SHARE + 77);
        let decode = |at: usize| {
            let bytes = &code[at..code.len().min(at + 15)];
            Decoder::with_ip(64, bytes, 0x1000 + at as u64, DecoderOptions::NONE).decode()
        };
        let mut lengths = vec![0; code.len() / 2 + 1];
        for (n, out) in lengths.chunks_mut(SHARE / 2).enumerate() {
            read(&code, n * SHARE, out);
        }
        let ahead = Ahead(lengths);
        let (mut plain, mut short) = (0, 0);
        for at in 0..code.len() {
            if let Some(len) = ahead.plain(at) {
                let i = decode(at);
                let step = Step::of(&i, 0x1000, code.len());
                assert_eq!((step.len, step.flow, step.site), (len, Flow::Next, false));
                plain += 1;
            }
            if let Some(step) = Step::short(&code, at) {
                let whole = Step::of(&decode(at), 0x1000, code.len());
                assert_eq!(
                    (step.len, step.flow, step.site, step.to),
                    (whole.len, whole.flow, whole.site, whole.to),
                    "at {at}"
                );
                short += 1;
            }
        }
        assert!(plain > SHARE / 4 && short > 1000);
    }

    #[test]
    fn a_walk_finds_the_same_with_and_without() {
        let code = mixed(LEAST + 5000);
        let known = Known {
            functions: (0..200).map(|n| (n * 20_000, n * 20_000 + 9000)).collect(),
            ..Known::default()
        };
        let found = |ahead: Ahead| {
            let r = walk(&code, 0x1000, &known, ahead);
            (r.starts.0, r.covered.0, r.inside.0, r.targets.0, r.sites)
        };
        assert!(found(Ahead::of(&code)) == found(Ahead::none()));
    }
}
