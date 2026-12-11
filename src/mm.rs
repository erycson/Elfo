//! Memória do convidado: brk (heap contíguo reservado) e mmap/munmap/mprotect anônimos.
//! Limitações desta etapa: sem mapeamento de arquivos, sem MAP_FIXED e sem páginas executáveis
//! (exigem reescrita de código, previsto no W^X do projeto).

use crate::sys::errno::{EINVAL, ENODEV, ENOMEM, ENOSYS};
use crate::trace;
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::Mutex;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE,
    VirtualAlloc, VirtualFree, VirtualProtect,
};

const PAGE: u64 = 4096;
const HEAP_RESERVE: usize = 256 << 20;
const PROT_READ: u64 = 1;
const PROT_WRITE: u64 = 2;
const PROT_EXEC: u64 = 4;
const MAP_FIXED: u64 = 0x10;
const MAP_ANONYMOUS: u64 = 0x20;

struct Mm {
    heap_base: u64,
    brk: u64,
    heap_committed: u64,
    maps: BTreeMap<u64, usize>,
}

static MM: Mutex<Option<Mm>> = Mutex::new(None);

fn align_up(v: u64, a: u64) -> u64 {
    (v + a - 1) & !(a - 1)
}

/// Reserva o heap logo após a imagem. Deve ser chamado antes de qualquer syscall de memória.
pub fn init(image_end: u64) -> Result<(), String> {
    let base = align_up(image_end, 0x10000);
    // SAFETY: reserva de endereço (sem commit) num intervalo livre pedido; o resultado é checado.
    let p = unsafe {
        VirtualAlloc(
            base as *const c_void,
            HEAP_RESERVE,
            MEM_RESERVE,
            PAGE_NOACCESS,
        )
    };
    if p as u64 != base {
        return Err(format!("nao consegui reservar o heap em 0x{base:x}"));
    }
    *MM.lock().expect("mutex de memoria envenenado") = Some(Mm {
        heap_base: base,
        brk: base,
        heap_committed: base,
        maps: BTreeMap::new(),
    });
    Ok(())
}

fn with<T>(f: impl FnOnce(&mut Mm) -> T) -> T {
    let mut g = MM.lock().expect("mutex de memoria envenenado");
    f(g.as_mut().expect("mm::init nao foi chamado"))
}

/// brk(addr): addr == 0 consulta a quebra atual; falha devolve a quebra atual (semântica do Linux).
pub fn brk(addr: u64) -> i64 {
    with(|mm| {
        if addr == 0 || addr < mm.heap_base || addr > mm.heap_base + HEAP_RESERVE as u64 {
            return mm.brk as i64;
        }
        let want = align_up(addr, PAGE);
        if want > mm.heap_committed {
            let len = (want - mm.heap_committed) as usize;
            // SAFETY: intervalo dentro da reserva do heap, ainda não commitado.
            let p = unsafe {
                VirtualAlloc(
                    mm.heap_committed as *const c_void,
                    len,
                    MEM_COMMIT,
                    PAGE_READWRITE,
                )
            };
            if p.is_null() {
                return mm.brk as i64;
            }
            mm.heap_committed = want;
        }
        mm.brk = addr;
        addr as i64
    })
}

/// mmap anônimo. Hint de endereço e MAP_FIXED não são suportados; PROT_EXEC é recusado.
pub fn mmap(addr: u64, len: u64, prot: u64, flags: u64) -> i64 {
    if flags & MAP_ANONYMOUS == 0 {
        return -ENODEV;
    }
    if flags & MAP_FIXED != 0 {
        trace!("mmap MAP_FIXED ainda nao suportado");
        return -ENOSYS;
    }
    if prot & PROT_EXEC != 0 {
        eprintln!("[loader] mmap executavel ainda nao suportado (exige reescrita de codigo)");
        return -ENOMEM;
    }
    let _ = addr;
    if len == 0 {
        return -EINVAL;
    }
    let len = align_up(len, PAGE) as usize;
    // SAFETY: pedido de região nova ao sistema; o endereço é devolvido pelo sistema.
    let p = unsafe {
        VirtualAlloc(
            std::ptr::null(),
            len,
            MEM_RESERVE | MEM_COMMIT,
            protect(prot),
        )
    };
    if p.is_null() {
        return -ENOMEM;
    }
    with(|mm| mm.maps.insert(p as u64, len));
    p as i64
}

/// munmap: só libera regiões criadas por mmap inteiras (sem liberação parcial ainda).
pub fn munmap(addr: u64, len: u64) -> i64 {
    let removed = with(|mm| mm.maps.remove(&addr));
    match removed {
        Some(_) => {
            // SAFETY: `addr` é a base de uma região reservada por `mmap` (registrada no mapa).
            unsafe { VirtualFree(addr as *mut c_void, 0, MEM_RELEASE) };
            let _ = len;
            0
        }
        None => -EINVAL,
    }
}

/// mprotect sem páginas executáveis: aceita leitura/escrita e recusa PROT_EXEC.
pub fn mprotect(addr: u64, len: u64, prot: u64) -> i64 {
    if prot & PROT_EXEC != 0 {
        eprintln!(
            "[loader] mprotect para executavel ainda nao suportado (exige reescrita de codigo)"
        );
        return -ENOMEM;
    }
    let mut old = 0u32;
    // SAFETY: intervalo informado pelo convidado; VirtualProtect falha sem efeito se for inválido.
    let ok =
        unsafe { VirtualProtect(addr as *const c_void, len as usize, protect(prot), &mut old) };
    if ok == 0 { -ENOMEM } else { 0 }
}

fn protect(prot: u64) -> u32 {
    match prot & (PROT_READ | PROT_WRITE) {
        0 => PAGE_NOACCESS,
        PROT_READ => PAGE_READONLY,
        _ => PAGE_READWRITE,
    }
}
