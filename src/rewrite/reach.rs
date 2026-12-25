//! Which bytes of an executable section are instructions, and where each one starts: what is
//! reached from the places the file says are code (see [`crate::elf::layout`]), following every
//! direct jump and call. Constants kept among the code are not reached, whatever they read as.
//!
//! A run of instructions counts only once it is seen to end where one can: at a jump, a return, or
//! in code already known. One that comes to bytes that are no instruction, to the middle of
//! another one or to what a symbol says is data was not code, back to the last call: that one did
//! not return.

mod ahead;
mod islands;

use ahead::{Ahead, Flow, Step};
use iced_x86::{
    Code, Decoder, DecoderOptions, FlowControl, Instruction, InstructionInfoFactory, Mnemonic,
    OpAccess, OpKind, Register,
};

/// What a signal handler returns to: `mov rax, 15; syscall`. Only the kernel gets there, from an
/// address given to it, and unwinders and debuggers know it by these very bytes. C libraries
/// describe it in no table.
const SIGRETURN: [u8; 9] = [0x48, 0xC7, 0xC0, 0x0F, 0, 0, 0, 0x0F, 0x05];

/// Reads the file where it is loaded: fills the buffer with what is at an address.
pub type Read<'a> = &'a dyn Fn(u64, &mut [u8]) -> bool;

/// What is known of the code before reading it, as offsets into it, each list sorted.
#[derive(Default)]
pub struct Known<'a> {
    /// Where the file is loaded, as it says itself, and how to read it there: for the tables of
    /// jumps, which are not in the code.
    pub memory: Option<(u64, Read<'a>)>,
    /// Functions: where each starts and ends.
    pub functions: Vec<(u64, u64)>,
    /// Other places where an instruction starts.
    pub entries: Vec<u64>,
    /// Data.
    pub objects: Vec<(u64, u64)>,
    /// What is between two sections: neither code nor data of the program.
    pub holes: Vec<(u64, u64)>,
    /// Does the file say where few of its functions end? Then one that nothing names is as good as
    /// any other. In a file with an unwind table it is not.
    pub bare: bool,
    /// Where pointers in the data of a `bare` file lead.
    pub pointers: Vec<u64>,
}

/// One bit for each byte of the code.
pub struct Bits(Vec<u64>);

impl Bits {
    fn new(len: usize) -> Bits {
        // Room for an instruction that ends past the last byte.
        Bits(vec![0; len / 64 + 2])
    }

    pub fn has(&self, at: usize) -> bool {
        self.0[at / 64] >> (at % 64) & 1 != 0
    }

    fn set(&mut self, at: usize) {
        self.0[at / 64] |= 1 << (at % 64);
    }

    /// The bits of `from..from + len`, `len` up to 63, the first one lowest.
    fn some(&self, from: usize, len: usize) -> u64 {
        let (word, shift) = (from / 64, from % 64);
        let low = self.0[word] >> shift;
        let high = if shift == 0 {
            0
        } else {
            self.0[word + 1] << (64 - shift)
        };
        (low | high) & ((1 << len) - 1)
    }

    /// Clears `len` bits, up to 63.
    fn clear_run(&mut self, from: usize, len: usize) {
        let (word, bits) = (from / 64, ((1u128 << len) - 1) << (from % 64));
        self.0[word] &= !(bits as u64);
        self.0[word + 1] &= !((bits >> 64) as u64);
    }

    /// Sets `len` bits, up to 63.
    fn set_run(&mut self, from: usize, len: usize) {
        let (word, bits) = (from / 64, ((1u128 << len) - 1) << (from % 64));
        self.0[word] |= bits as u64;
        self.0[word + 1] |= (bits >> 64) as u64;
    }

    /// Sets the bits of `from..to`, any number of them.
    fn set_range(&mut self, from: usize, to: usize) {
        if from >= to {
            return;
        }
        let (first, last) = (from / 64, (to - 1) / 64);
        let (low, high) = (u64::MAX << (from % 64), u64::MAX >> (63 - (to - 1) % 64));
        if first == last {
            self.0[first] |= low & high;
            return;
        }
        self.0[first] |= low;
        self.0[first + 1..last].fill(u64::MAX);
        self.0[last] |= high;
    }

    /// The first bit from `at` on, before `end`, that is `set` or is not.
    fn first(&self, at: usize, end: usize, set: bool) -> Option<usize> {
        let flip = if set { 0 } else { u64::MAX };
        let mut from = at;
        while from < end {
            let word = (self.0[from / 64] ^ flip) >> (from % 64);
            if word != 0 {
                let found = from + word.trailing_zeros() as usize;
                return (found < end).then_some(found);
            }
            from = (from / 64 + 1) * 64;
        }
        None
    }

    /// The last bit set before `at`, from `start` on.
    fn last(&self, start: usize, at: usize) -> Option<usize> {
        let mut end = at;
        while end > start {
            let word = self.0[(end - 1) / 64] << (63 - (end - 1) % 64);
            if word != 0 {
                let found = end - 1 - word.leading_zeros() as usize;
                return (found >= start).then_some(found);
            }
            end = (end - 1) / 64 * 64;
        }
        None
    }

    pub fn any(&self, from: usize, to: usize) -> bool {
        (from..to).any(|at| self.has(at))
    }
}

pub struct Reached {
    /// Where instructions start.
    pub starts: Bits,
    /// The bytes of instructions.
    pub covered: Bits,
    /// The bytes of what is an instruction if anything there runs (see [`Walk::islands`]).
    pub inside: Bits,
    /// Where a jump, a call or a pointer may lead.
    pub targets: Bits,
    /// The `syscall` instructions and the `fs:` accesses, sorted.
    pub sites: Vec<u32>,
    /// The jumps to places not known that may be in the same function, sorted.
    pub indirect: Vec<u32>,
    /// Functions: where each starts and ends, as the file says.
    functions: Vec<(u64, u64)>,
    /// Where else a function starts.
    begins: Bits,
}

impl Reached {
    /// Does the function of the instruction at `at` have a jump to a place not known?
    pub fn wanders(&self, at: u32) -> bool {
        if self.indirect.is_empty() {
            return false;
        }
        let place = u64::from(at);
        let next = self.functions.partition_point(|f| f.0 <= place);
        let named = (next.checked_sub(1).map(|k| self.functions[k])).filter(|f| f.1 > place);
        let (from, to) = named.unwrap_or_else(|| {
            let end = self.begins.0.len() * 64;
            let from = self.begins.last(0, at as usize + 1).unwrap_or(0);
            let to = self.begins.first(at as usize + 1, end, true);
            (from as u64, to.map_or(u64::MAX, |to| to as u64))
        });
        let first = self.indirect.partition_point(|&i| u64::from(i) < from);
        self.indirect.get(first).is_some_and(|&i| u64::from(i) < to)
    }
}

/// Follows `code`, loaded at `ip0`, from what is `known`.
pub fn reach(code: &[u8], ip0: u64, known: &Known) -> Reached {
    walk(code, ip0, known, Ahead::of(code))
}

fn walk(code: &[u8], ip0: u64, known: &Known, ahead: Ahead) -> Reached {
    let mut walk = Walk::new(code, ip0, known, ahead);
    for &(from, _) in &known.functions {
        walk.from(from as usize);
    }
    for &at in &known.entries {
        walk.from(at as usize);
    }
    if let Some(memory) = known.memory {
        walk.tables(memory, 0);
    }
    walk.retried();
    if let Some(memory) = known.memory {
        walk.tables(memory, 0);
    }
    walk.gaps(known.bare, known.memory);
    walk.islands();
    walk.done(known)
}

struct Walk<'a> {
    code: &'a [u8],
    /// See [`Known::bare`].
    bare: bool,
    ip0: u64,
    decoder: Decoder<'a>,
    ahead: Ahead,
    out: Reached,
    /// The places known beforehand, and where functions end.
    roots: Bits,
    ends: Bits,
    /// Where a direct call of code already known leads.
    called: Bits,
    /// Bytes of data.
    data: Bits,
    /// Bytes between two sections, which are in `data` too.
    holes: Bits,
    /// Where to go on from.
    next: Vec<u32>,
    /// The run at hand, not yet known to be code.
    run: Vec<(u32, u8, bool)>,
    run_targets: Vec<u32>,
    run_leads: Vec<u32>,
    /// Where the call at its end leads.
    run_call: Option<usize>,
    /// Inside a gap (see [`Walk::gaps`]): what was found there.
    attempt: Option<Attempt>,
    /// The instructions of functions that only have their address taken (see [`Walk::gaps`]).
    trusted: Vec<(u32, u8)>,
    /// Where their direct calls lead.
    trusted_calls: Vec<u32>,
    /// Was something in a gap taken for code since this was last cleared?
    grew: bool,
}

/// The code found from one place of a gap.
#[derive(Default)]
struct Attempt {
    /// The gap.
    from: usize,
    to: usize,
    found: Vec<(u32, u8)>,
    /// Did it come to something that is not code?
    failed: bool,
    /// Does it call, or jump to, a function known before?
    linked: bool,
    /// Where its direct calls lead.
    calls: Vec<u32>,
    /// Where it leads outside the gap.
    leads: Vec<u32>,
    /// Is it one function, without those it calls?
    alone: bool,
    /// Jumps that led to where an instruction was already found.
    agree: usize,
}

/// What reads as code in a gap but does not count as such yet. It would if a place it leads to
/// turned out to be a function or, while the file is trusted, if code took the address of its start.
#[derive(Default)]
struct Later {
    starts: Vec<u32>,
    leads: Vec<u32>,
}

impl<'a> Walk<'a> {
    fn new(code: &'a [u8], ip0: u64, known: &Known, ahead: Ahead) -> Walk<'a> {
        let bits = || Bits::new(code.len());
        let mut walk = Walk {
            code,
            bare: known.bare,
            ip0,
            decoder: Decoder::with_ip(64, code, ip0, DecoderOptions::NONE),
            ahead,
            out: Reached {
                starts: bits(),
                covered: bits(),
                inside: bits(),
                targets: bits(),
                sites: Vec::new(),
                indirect: Vec::new(),
                functions: Vec::new(),
                begins: bits(),
            },
            roots: bits(),
            ends: bits(),
            data: bits(),
            holes: bits(),
            called: bits(),
            next: Vec::new(),
            run: Vec::new(),
            run_targets: Vec::new(),
            run_leads: Vec::new(),
            run_call: None,
            attempt: None,
            trusted: Vec::new(),
            trusted_calls: Vec::new(),
            grew: false,
        };
        let len = code.len() as u64;
        for &(from, to) in &known.functions {
            walk.out.targets.set(from.min(len) as usize);
            walk.roots.set(from.min(len) as usize);
            walk.ends.set(to.min(len) as usize);
        }
        for &at in &known.entries {
            walk.out.targets.set(at.min(len) as usize);
            walk.roots.set(at.min(len) as usize);
        }
        for &at in &known.pointers {
            walk.out.targets.set(at.min(len) as usize);
        }
        for &(from, to) in &known.objects {
            (walk.data).set_range(from.min(len) as usize, to.min(len) as usize);
        }
        for &(from, to) in &known.holes {
            let (from, to) = (from.min(len) as usize, to.min(len) as usize);
            walk.data.set_range(from, to);
            walk.holes.set_range(from, to);
        }
        walk
    }

    fn done(mut self, known: &Known) -> Reached {
        // Where functions start: what the file says, and in one that says little, what is called.
        // What its data points to may be a place inside a function.
        let own = if known.bare {
            &self.called.0
        } else {
            &self.roots.0
        };
        for ((begins, root), own) in (self.out.begins.0.iter_mut()).zip(&self.roots.0).zip(own) {
            *begins = if known.bare { *begins } else { 0 } | root | own;
        }
        self.out.functions = known.functions.clone();
        self.out.sites.sort_unstable();
        self.out.indirect.sort_unstable();
        self.out
    }

    /// Goes on from where the tables of jumps found so far lead, until no more is found.
    /// The first `seen` jumps are left as they are.
    fn tables(&mut self, memory: (u64, Read), mut seen: usize) {
        while seen < self.out.indirect.len() {
            let jumps = self.out.indirect.split_off(seen);
            for at in jumps {
                match self.table(at as usize, memory) {
                    Some(targets) => {
                        for at in targets {
                            self.out.targets.set(at as usize);
                            self.from(at as usize);
                        }
                    }
                    // Kept, as one with targets not known.
                    None if self.selects(at as usize) => {
                        self.out.indirect.insert(seen, at);
                        seen += 1;
                    }
                    None => {}
                }
            }
        }
    }

    /// Looks at what is left between the code found, where it has the bytes of a `syscall`: the
    /// functions of a file without an unwind table that are only called through a pointer.
    ///
    /// Such a gap is code only if all of it is: instructions, from its first byte to its last,
    /// with padding between functions, and every jump leading to one of them or to code already
    /// known. Of its functions, those with a direct call or jump to a function known before count:
    /// the 32-bit distance from that very instruction to one of a few thousand places is not
    /// something constants hold. So does one that starts as [`SIGRETURN`]. The others count if code
    /// takes their address, but only when `bare` (nothing says where functions are) and nothing at
    /// all in the section fails to read as code: a file that keeps constants there is not trusted
    /// with this.
    ///
    /// What keeps this sound, that is, no place taken for an instruction that is not one:
    /// - Padding and what is between two sections ([`Known::holes`]) prove nothing and disprove
    ///   nothing. The linker makes the latter: it is no byte of the program, whatever it reads as,
    ///   and no code may run into it.
    /// - A pointer in the data ([`Known::pointers`]) proves nothing by itself, as a number may look
    ///   like one. It only takes the place of the `lea` in code that is trusted for the rest.
    /// - One failure anywhere takes back all that was taken on trust. This includes what was found
    ///   through the tables of jumps of those functions.
    /// - The bytes of a `syscall` that are in no instruction found stay suspects, in the holes too:
    ///   their page has a gate.
    fn gaps(&mut self, bare: bool, memory: Option<(u64, Read)>) {
        let mut trusted = bare;
        // Where to look, and what must be known to look again: not where there is only padding,
        // nor where nothing found since says more of the code (see [`Later`]).
        let mut places = vec![(0, self.code.len(), None)];
        loop {
            self.grew = false;
            let (mut left, mut again) = (Vec::new(), false);
            for (start, end, later) in std::mem::take(&mut places) {
                let same = (later.as_ref()).is_some_and(|l: &Later| !self.changed(l, trusted));
                if same && self.gap_after(start, end, bare) == Some((start, end)) {
                    left.push((start, end, later));
                    continue;
                }
                let mut at = start;
                while let Some((from, to)) = self.gap_after(at, end, bare) {
                    at = to;
                    let later = self.gap(from, to, trusted, memory);
                    let whole = later.is_some();
                    if later.as_ref().is_none_or(|l| !l.starts.is_empty()) {
                        left.push((from, to, later));
                    }
                    if trusted && !whole {
                        // What was taken on trust so far goes, and is looked at again without.
                        trusted = false;
                        let gone = std::mem::take(&mut self.trusted);
                        self.trusted_calls.clear();
                        self.forget(&gone, (0, 0));
                        left.clear();
                        left.push((0, to, None));
                        again = true;
                    }
                }
            }
            if !again && !self.grew {
                break;
            }
            places = left;
        }
        for at in std::mem::take(&mut self.trusted_calls) {
            self.out.begins.set(at as usize);
        }
    }

    /// The next gap from `at` on, before `end`: any one, or one with the bytes of a `syscall`.
    fn gap_after(&self, at: usize, end: usize, any: bool) -> Option<(usize, usize)> {
        let covered = &self.out.covered;
        let inside = if any {
            covered.first(at, end, false)?
        } else {
            self.suspect(at, end)?
        };
        let from = covered.last(at, inside).map_or(at, |p| p + 1);
        Some((from, covered.first(inside, end, true).unwrap_or(end)))
    }

    /// The next bytes of a `syscall` from `at` on, starting before `end`, that no instruction found
    /// covers.
    fn suspect(&self, mut at: usize, end: usize) -> Option<usize> {
        loop {
            at += syscall_bytes(self.code.get(at..self.code.len().min(end + 1))?)?;
            if !self.out.covered.has(at) && !self.out.covered.has(at + 1) {
                return Some(at);
            }
            at += 1;
        }
    }

    /// Is `at` the start of a function of code already known?
    fn function(&self, at: usize) -> bool {
        self.roots.has(at) || self.called.has(at)
    }

    /// Would what was left of a gap count now?
    fn changed(&self, left: &Later, trusted: bool) -> bool {
        left.leads.iter().any(|&at| self.function(at as usize))
            || trusted && (left.starts.iter()).any(|&at| self.out.targets.has(at as usize))
    }

    /// Looks at one gap. `None` if not all of it reads as code.
    fn gap(
        &mut self,
        from: usize,
        to: usize,
        trust: bool,
        memory: Option<(u64, Read)>,
    ) -> Option<Later> {
        let (mut at, mut all) = (from, Vec::new());
        let before = (self.out.sites.len(), self.out.indirect.len());
        let whole = loop {
            let Some(next) = self.out.covered.first(at, to, false) else {
                break true;
            };
            at = next;
            if matches!(self.code[at], 0x90 | 0xCC) || self.holes.has(at) {
                at += 1;
                continue;
            }
            let i = self.decode(at);
            if matches!(i.mnemonic(), Mnemonic::Nop | Mnemonic::Int3) || padding(&i) {
                at += i.len();
                continue;
            }
            self.attempt = Some(Attempt {
                from,
                to,
                ..Attempt::default()
            });
            let taken = self.out.targets.has(at);
            let jumps = self.out.indirect.len();
            self.from(at);
            if let Some(memory) = memory {
                self.tables(memory, jumps);
            }
            let attempt = self.attempt.take().expect("put there above");
            let failed = attempt.failed || !self.out.covered.has(at);
            all.push((attempt, taken));
            if failed {
                break false;
            }
        };
        // All of it reads as code, whatever leads there: see [`Walk::islands`].
        let agree: usize = all.iter().map(|a| a.0.agree).sum();
        let seen = whole && agree >= islands::LEADS;
        let mut later = Later::default();
        for (attempt, taken) in all {
            let known = attempt.linked
                || (attempt.found.first())
                    .is_some_and(|&(at, _)| self.code[at as usize..].starts_with(&SIGRETURN));
            let counts = whole && (known || trust && taken);
            self.grew |= counts;
            if whole && known {
                self.called.set(attempt.found[0].0 as usize);
                for at in attempt.calls {
                    self.out.begins.set(at as usize);
                }
            } else if counts {
                self.trusted.extend(attempt.found);
                self.trusted_calls.extend(attempt.calls);
            } else {
                (later.starts).extend(attempt.found.first().map(|&(at, _)| at));
                later.leads.extend(attempt.leads);
                if seen {
                    self.settle(&attempt.found);
                }
                self.forget(&attempt.found, before);
            }
        }
        whole.then_some(later)
    }

    /// Takes back the instructions `found`. Their sites and jumps are among those from `since` on.
    fn forget(&mut self, found: &[(u32, u8)], since: (usize, usize)) {
        for &(at, len) in found {
            self.out.starts.clear_run(at as usize, 1);
            self.out.covered.clear_run(at as usize, len.into());
        }
        let starts = &self.out.starts;
        let kept = |list: &mut Vec<u32>, since: usize| {
            let tail = list.split_off(since.min(list.len()));
            list.extend(tail.into_iter().filter(|&at| starts.has(at as usize)));
        };
        kept(&mut self.out.sites, since.0);
        kept(&mut self.out.indirect, since.1);
    }

    /// Where the jump at `at` leads, if it is what compilers make of a `switch`: an index is
    /// compared with the last one, then used in a table of addresses, or of distances from it.
    fn table(&self, at: usize, (address, read): (u64, Read)) -> Option<Vec<u32>> {
        let back = self.before(at);
        let jump = back.first()?;
        let mut rest = back[1..].iter();
        let near = |r: Register| r.full_register();
        // The load from the table, and the register with its address.
        let (base, index, wide, fixed) = if jump.op0_kind() == OpKind::Register {
            let to = near(jump.op0_register());
            let add = rest.find(|i| writes(i, to))?;
            if add.mnemonic() != Mnemonic::Add || add.op1_kind() != OpKind::Register {
                return None;
            }
            let other = near(add.op1_register());
            let load = rest.find(|i| writes(i, to) || writes(i, other))?;
            let base = near(load.memory_base());
            let sum = [to, other].contains(&base) || near(load.op0_register()) != base;
            if load.mnemonic() != Mnemonic::Movsxd
                || load.op1_kind() != OpKind::Memory
                || load.memory_index_scale() != 4
                || !sum
                || ![to, other].contains(&base)
            {
                return None;
            }
            (base, load.memory_index(), false, None)
        } else if jump.memory_index_scale() == 8 {
            let index = jump.memory_index();
            match near(jump.memory_base()) {
                Register::None => {
                    let at = jump.memory_displacement64();
                    (Register::None, index, true, Some(at))
                }
                r if jump.memory_displacement64() == 0 => (r, index, true, None),
                _ => return None,
            }
        } else {
            return None;
        };
        let table = match fixed {
            Some(at) => at,
            None => self
                .pointer(at, &back, base)?
                .wrapping_sub(self.ip0)
                .wrapping_add(address),
        };
        let count = bound(rest.as_slice(), index)?;
        let size = if wide { 8 } else { 4 };
        let mut entries = vec![0; count * size];
        if !read(table, &mut entries) {
            return None;
        }
        let targets = entries.chunks_exact(size).map(|e| {
            let to = match *e {
                [a, b, c, d] => table.wrapping_add_signed(i32::from_le_bytes([a, b, c, d]).into()),
                _ => u64::from_le_bytes(e.try_into().ok()?),
            };
            let at = to.wrapping_sub(address);
            (at < self.code.len() as u64).then_some(at as u32)
        });
        targets.collect()
    }

    /// May the jump at `at` choose one of several places of its own function? One through a
    /// pointer that is just read from somewhere is a call at the end of a function.
    fn selects(&self, at: usize) -> bool {
        let back = self.before(at);
        let indexed = |i: &Instruction| i.memory_index() != Register::None;
        if back[0].op0_kind() != OpKind::Register {
            return indexed(&back[0]);
        }
        let to = back[0].op0_register().full_register();
        let from = back[1..].iter().find(|i| writes(i, to));
        from.is_none_or(|i| !matches!(i.mnemonic(), Mnemonic::Mov | Mnemonic::Pop) || indexed(i))
    }

    /// The instruction at `at` and those right before it, going back.
    fn before(&self, at: usize) -> Vec<Instruction> {
        const MOST: usize = 24;
        let mut out = vec![self.decode(at)];
        let mut at = at;
        while out.len() < MOST {
            let Some(start) = self.out.starts.last(at.saturating_sub(15), at) else {
                break;
            };
            let i = self.decode(start);
            if start + i.len() != at {
                break;
            }
            out.push(i);
            at = start;
        }
        out
    }

    fn decode(&self, at: usize) -> Instruction {
        let end = (at + 15).min(self.code.len());
        let ip = self.ip0 + at as u64;
        Decoder::with_ip(64, &self.code[at..end], ip, DecoderOptions::NONE).decode()
    }

    /// The address `register` has at `at`: taken by a `lea` right before it (`back`), or by the
    /// only one of the function into that register.
    fn pointer(&self, at: usize, back: &[Instruction], register: Register) -> Option<u64> {
        let taken = |i: &Instruction| {
            (i.mnemonic() == Mnemonic::Lea
                && i.is_ip_rel_memory_operand()
                && i.op0_register() == register)
                .then(|| i.ip_rel_memory_address())
        };
        if let Some(i) = back[1..]
            .iter()
            .find(|i| writes(i, register) && i.mnemonic() != Mnemonic::Add)
            && let Some(at) = taken(i)
        {
            return Some(at);
        }
        // The function: up to the places known on each side. In a file that names few, up to what
        // code calls: that may be too much, and never too little.
        const FAR: usize = 1 << 16;
        let (start, end) = (at.saturating_sub(FAR), (at + FAR).min(self.code.len()));
        let (from, to) = if self.bare {
            let known = [&self.roots, &self.called];
            let from = known.iter().filter_map(|b| b.last(start, at + 1)).max()?;
            let to = known.iter().filter_map(|b| b.first(at + 1, end, true));
            (from, to.min().unwrap_or(end))
        } else {
            let from = self.roots.last(start, at + 1)?;
            (from, self.roots.first(at + 1, end, true)?)
        };
        let mut found = None;
        for p in (from..to).filter(|&p| self.out.starts.has(p)) {
            // `lea r64, [rip+disp32]`.
            if self.code[p] & 0xF8 != 0x48 || self.code[p + 1] != 0x8D {
                continue;
            }
            if let Some(at) = taken(&self.decode(p))
                && found.replace(at).is_some_and(|other| other != at)
            {
                return None;
            }
        }
        found
    }

    /// Follows the code from `at` and from everywhere it leads to.
    fn from(&mut self, at: usize) {
        self.next.push(at as u32);
        while let Some(at) = self.next.pop() {
            self.follow(at as usize);
        }
    }

    fn follow(&mut self, mut at: usize) {
        if at >= self.code.len() || self.out.starts.has(at) {
            return;
        }
        self.drop_run();
        loop {
            if at >= self.code.len() {
                // The code goes on where it cannot be seen.
                return self.keep_run();
            }
            if self.out.starts.has(at) {
                return self.keep_run();
            }
            let step = self.step(at);
            let Some(step) = step.filter(|s| self.fits(at, s.len)) else {
                if let Some(attempt) = &mut self.attempt {
                    attempt.failed = true;
                }
                return self.drop_run();
            };
            self.run.push((at as u32, step.len as u8, step.site));
            let end = at + step.len;
            match step.flow {
                Flow::Next => {}
                Flow::Address => self.run_leads.extend(step.to.map(|to| to as u32)),
                Flow::Jump => {
                    self.run_targets.extend(step.to.map(|to| to as u32));
                    return self.keep_run();
                }
                Flow::Branch => self.run_targets.extend(step.to.map(|to| to as u32)),
                Flow::Call => {
                    // One that takes its return address starts no function.
                    let takes_return = step.to.is_some_and(|to| self.takes_return(to, end));
                    if !self.attempt.as_ref().is_some_and(|a| a.alone) {
                        self.run_targets.extend(step.to.map(|to| to as u32));
                        self.run_call = step.to.filter(|_| !takes_return);
                    }
                    self.keep_run();
                    if self.ends.has(end) || takes_return {
                        return;
                    }
                }
                Flow::CallThrough => {
                    self.keep_run();
                    if self.ends.has(end) {
                        return;
                    }
                }
                Flow::JumpThrough => {
                    self.keep_run();
                    self.out.indirect.push(at as u32);
                    return;
                }
                Flow::JumpPointer | Flow::End => return self.keep_run(),
            }
            at = end;
        }
    }

    /// The instruction at `at`, or `None` if there is none.
    fn step(&mut self, at: usize) -> Option<Step> {
        if let Some(len) = self.ahead.plain(at) {
            return Some(Step {
                len,
                flow: Flow::Next,
                site: false,
                to: None,
            });
        }
        if let Some(step) = Step::short(self.code, at) {
            return Some(step);
        }
        self.decoder.set_position(at).expect("inside the code");
        self.decoder.set_ip(self.ip0 + at as u64);
        let i = self.decoder.decode();
        (!i.is_invalid()).then(|| Step::of(&i, self.ip0, self.code.len()))
    }

    /// Does a call to `at`, followed by `next`, lead to a `pop`? What follows it is then what the
    /// function takes the address of, constants as a rule, and not where it returns.
    fn takes_return(&self, at: usize, next: usize) -> bool {
        // `pop r64`, for r8 to r15 too, and to memory.
        let pops = match self.code[at..] {
            [0x40..=0x4F, 0x58..=0x5F | 0x8F, ..] => true,
            [first, ..] => matches!(first, 0x58..=0x5F | 0x8F),
            [] => false,
        };
        pops && at != next
    }

    /// Is an instruction of `len` bytes at `at`, where none starts, free of others and of data?
    fn fits(&self, at: usize, len: usize) -> bool {
        if self.data.some(at, len) != 0 {
            return false;
        }
        if self.out.covered.some(at, len) | self.roots.some(at + 1, len - 1) == 0 {
            return true;
        }
        let prefixes = |mut from: usize, to: usize| {
            while from < to && prefix(self.code[from]) {
                from += 1;
            }
            from == to
        };
        // A jump past the `lock` of an instruction leads to the same instruction.
        if self.out.covered.has(at) {
            let Some(from) = (at.saturating_sub(4)..at)
                .rev()
                .find(|&p| self.out.starts.has(p))
            else {
                return false;
            };
            return prefixes(from, at);
        }
        let inside = self.roots.some(at + 1, len - 1) | self.out.starts.some(at + 1, len - 1);
        if inside != 0 {
            let first = at + 1 + inside.trailing_zeros() as usize;
            return prefixes(at, first);
        }
        // An instruction that starts before the end of this one covers bytes after its start.
        self.out.covered.some(at + 1, len - 1) == 0
    }

    fn keep_run(&mut self) {
        let known = |at: usize| self.roots.has(at) || self.called.has(at);
        if let Some(attempt) = &mut self.attempt {
            attempt
                .found
                .extend(self.run.iter().map(|&(at, len, _)| (at, len)));
            for &at in &self.run_targets {
                if !(attempt.from..attempt.to).contains(&(at as usize)) {
                    attempt.linked |= known(at as usize);
                    attempt.leads.push(at);
                }
            }
            attempt.calls.extend(self.run_call.map(|at| at as u32));
            let starts = &self.out.starts;
            let found = |&&at: &&u32| starts.has(at as usize);
            attempt.agree += self.run_targets.iter().filter(found).count();
        } else if let Some(at) = self.run_call {
            self.called.set(at);
        }
        // They are in a row.
        if let (Some(first), Some(last)) = (self.run.first(), self.run.last()) {
            let to = last.0 as usize + usize::from(last.1);
            self.out.covered.set_range(first.0 as usize, to);
        }
        for &(at, _, site) in &self.run {
            self.out.starts.set(at as usize);
            if site {
                self.out.sites.push(at);
            }
        }
        for &at in &self.run_targets {
            self.out.targets.set(at as usize);
            if !self.out.starts.has(at as usize) {
                self.next.push(at);
            }
        }
        for &at in &self.run_leads {
            self.out.targets.set(at as usize);
        }
        self.drop_run();
    }

    fn drop_run(&mut self) {
        self.run.clear();
        self.run_targets.clear();
        self.run_leads.clear();
        self.run_call = None;
    }
}

/// Is `register` what `i` writes?
fn writes(i: &Instruction, register: Register) -> bool {
    i.op_count() > 0
        && i.op0_kind() == OpKind::Register
        && i.op0_register().full_register() == register
        && !matches!(
            i.mnemonic(),
            Mnemonic::Cmp | Mnemonic::Test | Mnemonic::Push
        )
}

/// How many entries of a table the instructions before its use (`back`, the last one first) let
/// through when `index` chooses one: those up to the constant that a jump `above` it leaves out,
/// less what is taken from the index after it. `None` if `index` is not seen to be what was
/// compared: past its end there may be another table, of distances from another place.
fn bound(back: &[Instruction], index: Register) -> Option<usize> {
    const MOST: u64 = 1 << 14;
    let at = back
        .iter()
        .position(|i| matches!(i.mnemonic(), Mnemonic::Ja | Mnemonic::Jae))?;
    let skip = (back[at + 1..].iter()).position(|i| i.mnemonic() == Mnemonic::Cmp)?;
    let compare = &back[at + 1 + skip];
    let last = match compare.op1_kind() {
        OpKind::Register | OpKind::Memory => return None,
        _ => compare.immediate(1),
    };
    // The registers with what was compared, and what was taken from it in each.
    let mut held: Vec<(Register, u64)> = Vec::new();
    let place = |i: &Instruction, operand: u32| {
        (i.op_kind(operand) == OpKind::Memory).then(|| {
            let index = (i.memory_index(), i.memory_index_scale());
            (i.memory_base(), index, i.memory_displacement64())
        })
    };
    let compared = place(compare, 0);
    if compared.is_none() {
        held.push((compare.op0_register().full_register(), 0));
    }
    let mut info = InstructionInfoFactory::new();
    for i in back[..at + 1 + skip].iter().rev() {
        if matches!(
            i.flow_control(),
            FlowControl::Call | FlowControl::IndirectCall
        ) {
            held.clear();
        }
        // Written besides the first operand, as `xchg` and `mul` do.
        for used in info.info(i).used_registers() {
            let other = i.op0_kind() != OpKind::Register
                || used.register().full_register() != i.op0_register().full_register();
            if other && !matches!(used.access(), OpAccess::Read | OpAccess::CondRead) {
                held.retain(|h| h.0 != used.register().full_register());
            }
        }
        if i.op0_kind() != OpKind::Register {
            continue;
        }
        let to = i.op0_register().full_register();
        let of = |r: Register| {
            let found = held.iter().find(|h| h.0 == r.full_register());
            found.map(|h| h.1)
        };
        let constant = || {
            let any = !matches!(i.op1_kind(), OpKind::Register | OpKind::Memory);
            any.then(|| i.immediate(1))
        };
        let now = match i.mnemonic() {
            Mnemonic::Mov | Mnemonic::Movzx | Mnemonic::Movsx | Mnemonic::Movsxd => {
                match i.op1_kind() {
                    OpKind::Register => of(i.op1_register()),
                    OpKind::Memory if compared.is_some() && place(i, 1) == compared => Some(0),
                    _ => None,
                }
            }
            Mnemonic::Lea if i.memory_index() == Register::None => {
                of(i.memory_base()).map(|less| less.wrapping_sub(i.memory_displacement64()))
            }
            Mnemonic::Sub => of(to).zip(constant()).map(|(a, b)| a.wrapping_add(b)),
            Mnemonic::Add => of(to).zip(constant()).map(|(a, b)| a.wrapping_sub(b)),
            Mnemonic::Dec => of(to).map(|a| a.wrapping_add(1)),
            _ if writes(i, to) => None,
            _ => continue,
        };
        held.retain(|h| h.0 != to);
        held.extend(now.map(|less| (to, less)));
    }
    let less = held.iter().find(|h| h.0 == index.full_register())?.1;
    let count = last
        .checked_add(u64::from(back[at].mnemonic() == Mnemonic::Ja))?
        .checked_sub(less)?;
    (count <= MOST).then_some(count as usize)
}

/// Is `i` one of the forms of nothing that assemblers fill with?
fn padding(i: &Instruction) -> bool {
    // `xchg ax, ax` and `lea rsi, [rsi+0]`.
    i.op_count() == 2
        && i.op0_kind() == OpKind::Register
        && match i.op1_kind() {
            OpKind::Register => {
                i.mnemonic() == Mnemonic::Xchg && i.op0_register() == i.op1_register()
            }
            OpKind::Memory => {
                i.mnemonic() == Mnemonic::Lea
                    && i.memory_base() == i.op0_register()
                    && i.memory_index() == Register::None
                    && i.memory_displacement64() == 0
            }
            _ => false,
        }
}

/// Where the bytes of a `syscall` are in `code`.
pub fn syscall_bytes(code: &[u8]) -> Option<usize> {
    const ONES: u64 = u64::MAX / 0xFF;
    let word = |at: usize| Some(u64::from_le_bytes(*code[at..].first_chunk()?));
    // The top bit of each byte that is zero, and maybe of some after it.
    let zeros = |v: u64| v.wrapping_sub(ONES) & !v & (ONES << 7);
    let mut at = 0;
    // Eight places at a time.
    while at < code.len()
        && let (Some(first), Some(second)) = (word(at), word(at + 1))
    {
        if zeros(first ^ (ONES * 0x0F)) & zeros(second ^ (ONES * 0x05)) != 0
            && let Some(k) = code[at..at + 9].windows(2).position(|w| w == [0x0F, 0x05])
        {
            return Some(at + k);
        }
        at += 8;
    }
    let left = code[at..].windows(2).position(|w| w == [0x0F, 0x05])?;
    Some(at + left)
}

/// Any byte that may come before the opcode, REX included.
pub fn any_prefix(byte: u8) -> bool {
    prefix(byte) || matches!(byte, 0x40..=0x4F)
}

fn prefix(byte: u8) -> bool {
    matches!(
        byte,
        0x26 | 0x2E | 0x36 | 0x3E | 0x64..=0x67 | 0xF0 | 0xF2 | 0xF3
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two sections: a `ret`, what the linker left, then at 16 a `ret` and at 17 a `syscall` in a
    /// function that nothing calls.
    fn two_sections(known: &Known, tail: &[u8]) -> Vec<u32> {
        let mut code = vec![0u8; 16];
        code[0] = 0xC3;
        code.extend([0xC3, 0x0F, 0x05, 0xC3]);
        code.extend(tail);
        reach(&code, 0x1000, known).sites
    }

    #[test]
    fn a_function_only_data_points_to_is_code_in_a_file_that_reads_as_code() {
        let known = |bare, holes: &[(u64, u64)], pointers: &[u64]| Known {
            entries: vec![0, 16],
            bare,
            holes: holes.to_vec(),
            pointers: pointers.to_vec(),
            ..Known::default()
        };
        let hole = [(1, 16)];
        assert_eq!(two_sections(&known(true, &hole, &[17]), &[]), [17]);
        // The zeros between the sections run into the second one.
        assert!(two_sections(&known(true, &[], &[17]), &[]).is_empty());
        assert!(two_sections(&known(true, &hole, &[]), &[]).is_empty());
        assert!(two_sections(&known(false, &hole, &[17]), &[]).is_empty());
        // `06` is no instruction: the file keeps data in its code. It comes after.
        assert!(two_sections(&known(true, &hole, &[17]), &[0x06]).is_empty());
    }

    #[test]
    fn what_a_signal_handler_returns_to_needs_no_table() {
        let known = Known {
            entries: vec![0],
            ..Known::default()
        };
        // ret ; int3 ; nop ; mov rax, 15 ; syscall ; int3
        let code = |nr| {
            let mut code = vec![0xC3, 0xCC, 0x90, 0x48, 0xC7, 0xC0, nr, 0, 0, 0];
            code.extend([0x0F, 0x05, 0xCC]);
            code
        };
        assert_eq!(reach(&code(15), 0x1000, &known).sites, [10]);
        // Another number, or among bytes that do not read as code.
        assert!(reach(&code(39), 0x1000, &known).sites.is_empty());
        let mixed = [&code(15)[..], &[0x06]].concat();
        assert!(reach(&mixed, 0x1000, &known).sites.is_empty());
    }

    #[test]
    fn an_address_taken_by_code_found_later_counts() {
        // 1: `syscall; ret`, whose address only the function after it takes, which only data
        // points to.
        let code = [
            0xC3, 0x0F, 0x05, 0xC3, 0x48, 0x8D, 0x05, 0xF6, 0xFF, 0xFF, 0xFF, 0xC3,
        ];
        let known = Known {
            entries: vec![0],
            bare: true,
            pointers: vec![4],
            ..Known::default()
        };
        assert_eq!(reach(&code, 0x1000, &known).sites, [1]);
    }

    /// The instructions of `code`, the last one first.
    fn back(code: &[u8]) -> Vec<Instruction> {
        let mut all: Vec<_> = Decoder::with_ip(64, code, 0, DecoderOptions::NONE)
            .into_iter()
            .collect();
        assert!(all.iter().all(|i| !i.is_invalid()));
        all.reverse();
        all
    }

    #[test]
    fn the_end_of_a_table_is_that_of_the_register_that_chooses() {
        // `cmp edi, 9; ja`.
        const CHECK: [u8; 5] = [0x83, 0xFF, 0x09, 0x77, 0x40];
        let of = |rest: &[u8], index| bound(&back(&[&CHECK, rest].concat()), index);
        assert_eq!(of(&[], Register::RDI), Some(10));
        assert_eq!(of(&[], Register::RAX), None);
        // `mov eax, edi`.
        assert_eq!(of(&[0x89, 0xF8], Register::RAX), Some(10));
        // `cmp edi, 4; jbe; sub edi, 5`: the table is only for 5 to 9.
        let rebased = [0x83, 0xFF, 0x04, 0x76, 0x40, 0x83, 0xEF, 0x05];
        assert_eq!(of(&rebased, Register::RDI), Some(5));
        // `lea eax, [rdi-5]`.
        assert_eq!(of(&[0x8D, 0x47, 0xFB], Register::RAX), Some(5));
        // `mov edi, [rsi]`, `shl edi, 1` and `xchg eax, edi`: something else.
        assert_eq!(of(&[0x8B, 0x3E], Register::RDI), None);
        assert_eq!(of(&[0xD1, 0xE7], Register::RDI), None);
        assert_eq!(of(&[0x97], Register::RDI), None);
        // `cmp dword [rsp+8], 9; ja; mov eax, [rsp+8]`, then from another place.
        let spilled = |from| {
            let load = [0x8B, 0x44, 0x24, from];
            back(&[&[0x83, 0x7C, 0x24, 0x08, 0x09, 0x77, 0x40][..], &load].concat())
        };
        assert_eq!(bound(&spilled(8), Register::RAX), Some(10));
        assert_eq!(bound(&spilled(16), Register::RAX), None);
    }

    #[test]
    fn the_bytes_of_a_syscall_are_found_at_every_place() {
        for len in 0..40 {
            // Halves of one, and a byte that borrows from the next in the search.
            let filler: Vec<u8> = (0..len).map(|k| [0x0F, 0x0E, 0x05][k % 3]).collect();
            assert_eq!(syscall_bytes(&filler), None);
            for at in 0..len.saturating_sub(1) {
                let mut code = filler.clone();
                code[at..at + 2].copy_from_slice(&[0x0F, 0x05]);
                assert_eq!(syscall_bytes(&code), Some(at), "{len} {at}");
            }
        }
    }

    #[test]
    fn runs_of_bits_across_words() {
        let mut bits = Bits::new(200);
        bits.set_run(60, 10);
        assert_eq!(bits.first(0, 200, true), Some(60));
        assert_eq!(bits.first(60, 200, false), Some(70));
        assert_eq!(bits.first(0, 60, true), None);
        assert_eq!(bits.last(0, 200), Some(69));
        assert_eq!(bits.last(0, 64), Some(63));
        assert_eq!(bits.last(70, 200), None);
        bits.clear_run(61, 8);
        for (from, to) in [
            (3, 3),
            (3, 9),
            (0, 64),
            (63, 65),
            (5, 192),
            (64, 128),
            (10, 199),
        ] {
            let (mut one, mut all) = (Bits::new(200), Bits::new(200));
            one.set_range(from, to);
            (from..to).for_each(|at| all.set(at));
            assert!(one.0 == all.0, "{from}..{to}");
        }
        assert_eq!(bits.first(61, 200, true), Some(69));
        assert_eq!(bits.last(0, 69), Some(60));
    }
}
