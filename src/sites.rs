//! Tabela dos pontos reescritos: endereço -> instrução original.
//! Fica ordenada por endereço, então a busca é binária e não usa hashing.
//! Cresce quando uma região executável é mapeada (mmap/mprotect com PROT_EXEC).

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

    /// Acrescenta pontos novos (de outra região) mantendo a ordenação.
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

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn get(&self, ip: u64) -> Option<&Instruction> {
        self.entries
            .binary_search_by_key(&ip, Instruction::ip)
            .ok()
            .map(|i| &self.entries[i])
    }
}
