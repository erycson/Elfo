//! Acesso à memória do convidado. O convidado roda no mesmo processo, então os
//! ponteiros Linux são ponteiros reais. Toda leitura de ponteiro vindo do convidado
//! passa por aqui, para que o `unsafe` fique concentrado num lugar só.

use std::ptr;

/// Lê `size` bytes (1, 2, 4 ou 8) little-endian em `addr`.
///
/// # Safety
/// `addr..addr+size` deve ser memória legível do convidado.
pub unsafe fn read(addr: u64, size: usize) -> u64 {
    // SAFETY: o chamador garante que o intervalo é legível.
    unsafe {
        match size {
            1 => *(addr as *const u8) as u64,
            2 => ptr::read_unaligned(addr as *const u16) as u64,
            4 => ptr::read_unaligned(addr as *const u32) as u64,
            _ => ptr::read_unaligned(addr as *const u64),
        }
    }
}

/// Escreve os `size` bytes menos significativos de `v` em `addr`.
///
/// # Safety
/// `addr..addr+size` deve ser memória gravável do convidado.
pub unsafe fn write(addr: u64, size: usize, v: u64) {
    // SAFETY: o chamador garante que o intervalo é gravável.
    unsafe {
        match size {
            1 => *(addr as *mut u8) = v as u8,
            2 => ptr::write_unaligned(addr as *mut u16, v as u16),
            4 => ptr::write_unaligned(addr as *mut u32, v as u32),
            _ => ptr::write_unaligned(addr as *mut u64, v),
        }
    }
}

/// Fatia de `len` bytes do convidado começando em `addr`.
///
/// # Safety
/// `addr..addr+len` deve ser memória legível, que fique válida pela vida de `'a`.
pub unsafe fn slice<'a>(addr: u64, len: usize) -> &'a [u8] {
    // O kernel do Windows não passa pelo tratador de falhas: o mapeamento tem de estar montado.
    crate::mm::touch(addr, len);
    // SAFETY: o chamador garante validade e legibilidade do intervalo.
    unsafe { std::slice::from_raw_parts(addr as *const u8, len) }
}

/// String terminada em NUL no convidado (até `max` bytes), em UTF-8 com perdas se inválida.
///
/// # Safety
/// `addr` deve apontar para memória legível até o NUL ou até `max` bytes.
pub unsafe fn cstr(addr: u64, max: usize) -> String {
    // SAFETY: o chamador garante que a leitura até o NUL/limite é válida.
    let bytes = unsafe { slice(addr, max) };
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(max);
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// Fatia mutável de `len` bytes do convidado (para read e getcwd).
///
/// # Safety
/// `addr..addr+len` deve ser memória gravável do convidado, sem alias durante o uso.
pub unsafe fn slice_mut<'a>(addr: u64, len: usize) -> &'a mut [u8] {
    // O kernel do Windows não passa pelo tratador de falhas: o mapeamento tem de estar montado.
    crate::mm::touch(addr, len);
    // SAFETY: o chamador garante validade, escrita e exclusividade do intervalo.
    unsafe { std::slice::from_raw_parts_mut(addr as *mut u8, len) }
}
