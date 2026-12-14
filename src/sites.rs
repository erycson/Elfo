//! Table of rewritten sites: address -> original instruction.
//! It stays sorted by address, so lookup is a binary search and needs no hashing.
//! It grows when an executable region is mapped (mmap/mprotect with PROT_EXEC).

use iced_x86::Instruction;

#[derive(Debug, Default)]
pub struct Sites {
    entries: Vec<Instruction>,
}

impl Sites {
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Adds new sites (from another region) while keeping the ordering.
    pub fn extend(&mut self, more: Vec<Instruction>) {
        if more.is_empty() {
            return;
        }
        self.entries.extend(more);
        self.entries.sort_unstable_by_key(Instruction::ip);
    }

    pub fn remove(&mut self, ip: u64) {
        if let Ok(i) = self.entries.binary_search_by_key(&ip, Instruction::ip) {
            self.entries.remove(i);
        }
    }

    /// Keeps only the sites inside one of the ranges `[start, end)`.
    pub fn keep(&mut self, ranges: &[(u64, u64)]) {
        self.entries
            .retain(|i| ranges.iter().any(|&(a, b)| (a..b).contains(&i.ip())));
    }

    pub fn get(&self, ip: u64) -> Option<&Instruction> {
        self.entries
            .binary_search_by_key(&ip, Instruction::ip)
            .ok()
            .map(|i| &self.entries[i])
    }
}
