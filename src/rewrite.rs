//! Desmonta as seções executáveis (varredura linear com iced-x86) e troca:
//!   - `syscall` (0F 05)            -> int3 + nop   (2 bytes, mesmo tamanho)
//!   - instruções com prefixo `fs:` -> int3 + nops  (o VEH emula o acesso)
//! Só são tocados bytes em fronteira de instrução, então 0F 05 dentro de
//! imediatos ou deslocamentos não é confundido com syscall.

use crate::elf::{Elf, PF_X};
use iced_x86::{Code, Decoder, DecoderOptions, Instruction, Register};
use std::collections::HashMap;

pub fn rewrite(elf: &Elf) -> Result<HashMap<u64, Instruction>, String> {
    let mut sites = HashMap::new();
    for s in elf.segments.iter().filter(|s| s.flags & PF_X != 0) {
        // Cópia dos bytes do arquivo: decodificamos a cópia e escrevemos na imagem.
        let code: Vec<u8> =
            unsafe { std::slice::from_raw_parts(s.vaddr as *const u8, s.filesz as usize) }.to_vec();
        let mut dec = Decoder::with_ip(64, &code, s.vaddr, DecoderOptions::NONE);
        let mut ins = Instruction::default();
        while dec.can_decode() {
            dec.decode_out(&mut ins);
            if ins.is_invalid() {
                continue;
            }
            let is_syscall = ins.code() == Code::Syscall;
            let is_fs = ins.segment_prefix() == Register::FS;
            if !is_syscall && !is_fs {
                continue;
            }
            let len = ins.len();
            let dst = unsafe { std::slice::from_raw_parts_mut(ins.ip() as *mut u8, len) };
            dst[0] = 0xCC;
            for b in &mut dst[1..] {
                *b = 0x90;
            }
            sites.insert(ins.ip(), ins);
        }
    }
    Ok(sites)
}
