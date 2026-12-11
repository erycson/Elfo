//! Desmontagem linear (iced-x86) e reescrita das seções executáveis.
//!
//! - `syscall` (0F 05) vira int3 + nop (2 bytes, mesmo tamanho).
//! - instruções com prefixo `fs:` viram int3 + nops; o VEH emula o acesso.
//!
//! Só bytes em fronteira de instrução são alterados, então 0F 05 dentro de
//! imediato ou deslocamento não é confundido com syscall.

use crate::elf::{Elf, PF_X};
use crate::mem;
use iced_x86::{Code, Decoder, DecoderOptions, Instruction, Register};
use std::slice;

const INT3: u8 = 0xCC;
const NOP: u8 = 0x90;

/// Instruções de `code` (carregado em `ip0`) que precisam de trap.
pub fn sites_in(code: &[u8], ip0: u64) -> Vec<Instruction> {
    let mut out = Vec::new();
    let mut dec = Decoder::with_ip(64, code, ip0, DecoderOptions::NONE);
    let mut ins = Instruction::default();
    while dec.can_decode() {
        dec.decode_out(&mut ins);
        if !ins.is_invalid()
            && (ins.code() == Code::Syscall || ins.segment_prefix() == Register::FS)
        {
            out.push(ins);
        }
    }
    out
}

/// Reescreve as seções executáveis de uma imagem carregada em `base` e devolve os pontos.
pub fn rewrite(elf: &Elf, base: u64) -> Result<Vec<Instruction>, String> {
    let mut found = Vec::new();
    for seg in elf.segments.iter().filter(|s| s.flags & PF_X != 0) {
        found.extend(rewrite_range(base + seg.vaddr, seg.filesz as usize));
    }
    Ok(found)
}

/// Reescreve `addr..addr+len` (memória RW já preenchida) e devolve os pontos trocados.
pub fn rewrite_range(addr: u64, len: usize) -> Vec<Instruction> {
    // SAFETY: o chamador garante que o intervalo é memória do convidado legível e gravável.
    let code = unsafe { mem::slice(addr, len) }.to_vec();
    let found = sites_in(&code, addr);
    for ins in &found {
        trap_in_place(ins.ip(), ins.len());
    }
    found
}

fn trap_in_place(ip: u64, len: usize) {
    // SAFETY: `ip..ip+len` é uma instrução decodificada de um segmento executável
    // que ainda está RW (antes de `image::protect`), então a escrita é válida.
    let dst = unsafe { slice::from_raw_parts_mut(ip as *mut u8, len) };
    dst[0] = INT3;
    dst[1..].fill(NOP);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syscall_isolada_vira_site() {
        let sites = sites_in(&[0x0F, 0x05, 0xC3], 0x1000);
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].ip(), 0x1000);
        assert_eq!(sites[0].len(), 2);
    }

    #[test]
    fn bytes_0f05_dentro_de_imediato_nao_sao_site() {
        // mov eax, 0x0000050F : B8 0F 05 00 00 (o 0F 05 é imediato, não syscall)
        assert!(sites_in(&[0xB8, 0x0F, 0x05, 0x00, 0x00], 0x1000).is_empty());
    }

    #[test]
    fn acesso_fs_vira_site_com_tamanho_da_instrucao() {
        // mov rax, fs:[0] : 64 48 8B 04 25 00 00 00 00
        let code = [0x64, 0x48, 0x8B, 0x04, 0x25, 0, 0, 0, 0];
        let sites = sites_in(&code, 0x2000);
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].len(), 9);
    }

    #[test]
    fn trap_substitui_primeiro_byte_e_preenche_com_nop() {
        let mut buf = [0u8; 4];
        trap_in_place(buf.as_mut_ptr() as u64, 3);
        assert_eq!(buf, [INT3, NOP, NOP, 0]);
    }
}
