//! Tabela dos pontos reescritos: endereço -> instrução original.
//! Fica ordenada por endereço, então a busca é binária e não usa hashing.

use iced_x86::Instruction;

#[derive(Debug, Default)]
pub struct Sites {
    entries: Vec<Instruction>,
}

impl Sites {
    pub fn from_instructions(mut entries: Vec<Instruction>) -> Self {
        entries.sort_unstable_by_key(Instruction::ip);
        Self { entries }
    }

    pub fn get(&self, ip: u64) -> Option<&Instruction> {
        self.entries
            .binary_search_by_key(&ip, Instruction::ip)
            .ok()
            .map(|i| &self.entries[i])
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
}
