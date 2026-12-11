//! Mapeia os segmentos PT_LOAD nos endereços fixos que o ELF pede.

use crate::elf::{Elf, PF_R, PF_W, PF_X, Segment};
use std::ffi::c_void;
use std::ptr;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_NOACCESS,
    PAGE_READONLY, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
};

/// VirtualAlloc reserva em blocos de 64 KB; o ELF usa páginas de 4 KB.
const GRAN: u64 = 0x10000;
const PAGE: u64 = 0x1000;

/// Faixa [lo, hi) alinhada a 64 KB que cobre todos os segmentos.
fn span(elf: &Elf) -> (u64, u64) {
    let lo = elf.segments.iter().map(|s| s.vaddr).min().unwrap() & !(GRAN - 1);
    let hi = elf
        .segments
        .iter()
        .map(|s| s.vaddr + s.memsz)
        .max()
        .unwrap();
    (lo, (hi + GRAN - 1) & !(GRAN - 1))
}

/// Reserva a imagem no endereço pedido e copia os bytes do arquivo.
/// Tudo fica RW até `protect`, para o rewriter poder escrever o código.
pub fn load(elf: &Elf, data: &[u8]) -> Result<(), String> {
    let (lo, hi) = span(elf);
    let p = unsafe {
        VirtualAlloc(
            lo as *const c_void,
            (hi - lo) as usize,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_READWRITE,
        )
    };
    if p as u64 != lo {
        return Err(format!(
            "nao consegui reservar a imagem em 0x{lo:x}: {}",
            std::io::Error::last_os_error()
        ));
    }
    for s in &elf.segments {
        let src = &data[s.offset as usize..(s.offset + s.filesz) as usize];
        unsafe { ptr::copy_nonoverlapping(src.as_ptr(), s.vaddr as *mut u8, src.len()) };
    }
    Ok(())
}

fn seg_bits(flags: u32) -> u8 {
    let mut b = 0;
    if flags & PF_R != 0 {
        b |= 1;
    }
    if flags & PF_W != 0 {
        b |= 2;
    }
    if flags & PF_X != 0 {
        b |= 4;
    }
    b
}

fn to_prot(bits: u8) -> u32 {
    match (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0) {
        (false, false, false) => PAGE_NOACCESS,
        (_, false, false) => PAGE_READONLY,
        (_, true, false) => PAGE_READWRITE,
        (_, false, true) => PAGE_EXECUTE_READ,
        (_, true, true) => PAGE_EXECUTE_READWRITE,
    }
}

/// Aplica a proteção final página a página (somando as permissões de
/// segmentos que dividem uma página). Depois disso o código fica RX, sem W.
pub fn protect(elf: &Elf) -> Result<(), String> {
    let (lo, hi) = span(elf);
    let n = ((hi - lo) / PAGE) as usize;
    let mut perm = vec![0u8; n];
    for s in &elf.segments {
        mark(&mut perm, lo, s);
    }
    let mut i = 0;
    while i < n {
        let bits = perm[i];
        let mut j = i + 1;
        while j < n && perm[j] == bits {
            j += 1;
        }
        let mut old = 0u32;
        let ok = unsafe {
            VirtualProtect(
                (lo + i as u64 * PAGE) as *const c_void,
                (j - i) * PAGE as usize,
                to_prot(bits),
                &mut old,
            )
        };
        if ok == 0 {
            return Err(format!(
                "VirtualProtect falhou em 0x{:x}",
                lo + i as u64 * PAGE
            ));
        }
        i = j;
    }
    Ok(())
}

fn mark(perm: &mut [u8], lo: u64, s: &Segment) {
    let a = s.vaddr & !(PAGE - 1);
    let b = (s.vaddr + s.memsz + PAGE - 1) & !(PAGE - 1);
    let mut p = a;
    while p < b {
        perm[((p - lo) / PAGE) as usize] |= seg_bits(s.flags);
        p += PAGE;
    }
}
