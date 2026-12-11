//! Pilha inicial do processo Linux (argc, argv, envp, auxv), montada como o kernel faz.
//! A montagem escreve numa fatia de bytes; assim é testável sem tocar memória real.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicU64, Ordering};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
};

pub const STACK_SIZE: usize = 8 << 20;

pub const AT_NULL: u64 = 0;
pub const AT_PHDR: u64 = 3;
pub const AT_PHENT: u64 = 4;
pub const AT_PHNUM: u64 = 5;
pub const AT_PAGESZ: u64 = 6;
pub const AT_BASE: u64 = 7;
pub const AT_ENTRY: u64 = 9;
pub const AT_RANDOM: u64 = 25;
pub const AT_EXECFN: u64 = 31;

/// Pilha do programa atual.
static ATUAL: AtomicU64 = AtomicU64::new(0);

/// execve: devolve a pilha do programa antigo.
pub fn libera() {
    let p = ATUAL.swap(0, Ordering::Relaxed);
    if p != 0 {
        // SAFETY: base devolvida por VirtualAlloc; ninguém mais roda nela.
        unsafe { VirtualFree(p as *mut std::ffi::c_void, 0, MEM_RELEASE) };
    }
}

/// Reserva a pilha. Devolve o endereço base e a fatia que a cobre (vale até `libera`).
pub fn alloc() -> Result<(u64, &'static mut [u8]), String> {
    // SAFETY: pedido ao sistema de uma região nova, sem sobreposição com nada existente.
    let p = unsafe {
        VirtualAlloc(
            ptr::null(),
            STACK_SIZE,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_READWRITE,
        )
    };
    if p.is_null() {
        return Err(format!(
            "sem memoria para a pilha: {}",
            std::io::Error::last_os_error()
        ));
    }
    ATUAL.store(p as u64, Ordering::Relaxed);
    // SAFETY: a região foi commitada com STACK_SIZE bytes RW e só `libera` a devolve.
    let region = unsafe { slice::from_raw_parts_mut(p.cast::<u8>(), STACK_SIZE) };
    Ok((p as u64, region))
}

/// Cursor que empilha de cima para baixo dentro da região.
struct Down<'a> {
    region: &'a mut [u8],
    base: u64,
    top: usize,
}

impl Down<'_> {
    fn push(&mut self, bytes: &[u8]) -> u64 {
        self.top -= bytes.len();
        self.region[self.top..self.top + bytes.len()].copy_from_slice(bytes);
        self.base + self.top as u64
    }

    fn push_cstr(&mut self, s: &str) -> u64 {
        let mut v = Vec::with_capacity(s.len() + 1);
        v.extend_from_slice(s.as_bytes());
        v.push(0);
        self.push(&v)
    }
}

fn random16() -> [u8; 16] {
    let mut out = [0u8; 16];
    for chunk in out.chunks_mut(8) {
        let h = RandomState::new().build_hasher().finish();
        chunk.copy_from_slice(&h.to_le_bytes());
    }
    out
}

/// Monta a pilha em `region` (cujo endereço inicial é `base`) e devolve o rsp de entrada,
/// alinhado a 16 bytes e apontando para argc. `aux` traz AT_PHDR, AT_PHENT, AT_PHNUM,
/// AT_PAGESZ e AT_ENTRY; AT_RANDOM, AT_EXECFN e AT_NULL são acrescentados aqui.
pub fn fill(
    region: &mut [u8],
    base: u64,
    argv: &[String],
    envp: &[String],
    aux: &[(u64, u64)],
) -> u64 {
    let mut d = Down {
        top: region.len(),
        region,
        base,
    };
    let exec_fn = d.push_cstr(&argv[0]);
    let random = d.push(&random16());
    let arg_ptrs: Vec<u64> = argv.iter().map(|a| d.push_cstr(a)).collect();
    let env_ptrs: Vec<u64> = envp.iter().map(|e| d.push_cstr(e)).collect();
    d.top &= !15;

    let mut words = Vec::with_capacity(arg_ptrs.len() + env_ptrs.len() + 2 * (aux.len() + 4));
    words.push(argv.len() as u64);
    words.extend(arg_ptrs);
    words.push(0);
    words.extend(env_ptrs);
    words.push(0);
    for &(k, v) in aux {
        words.extend([k, v]);
    }
    words.extend([AT_RANDOM, random, AT_EXECFN, exec_fn, AT_NULL, 0]);

    let sp = (d.top - words.len() * 8) & !15;
    for (i, w) in words.iter().enumerate() {
        d.region[sp + i * 8..sp + i * 8 + 8].copy_from_slice(&w.to_le_bytes());
    }
    base + sp as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(region: &[u8], base: u64, addr: u64) -> u64 {
        let off = (addr - base) as usize;
        u64::from_le_bytes(region[off..off + 8].try_into().unwrap())
    }

    fn cstr(region: &[u8], base: u64, addr: u64) -> String {
        let off = (addr - base) as usize;
        let end = region[off..].iter().position(|&b| b == 0).unwrap();
        String::from_utf8(region[off..off + end].to_vec()).unwrap()
    }

    #[test]
    fn pilha_tem_argc_argv_envp_e_auxv_legiveis() {
        const BASE: u64 = 0x10_0000;
        let mut region = vec![0u8; 4096];
        let argv = vec!["prog".to_string(), "x".to_string()];
        let envp = vec!["A=1".to_string()];
        let aux = [(AT_PAGESZ, 4096), (AT_ENTRY, 0x40_1000)];

        let sp = fill(&mut region, BASE, &argv, &envp, &aux);

        assert_eq!(sp % 16, 0, "rsp de entrada precisa estar alinhado a 16");
        assert_eq!(word(&region, BASE, sp), 2, "argc");
        let argv0 = word(&region, BASE, sp + 8);
        let argv1 = word(&region, BASE, sp + 16);
        assert_eq!(cstr(&region, BASE, argv0), "prog");
        assert_eq!(cstr(&region, BASE, argv1), "x");
        assert_eq!(word(&region, BASE, sp + 24), 0, "fim de argv");
        assert_eq!(cstr(&region, BASE, word(&region, BASE, sp + 32)), "A=1");
        assert_eq!(word(&region, BASE, sp + 40), 0, "fim de envp");

        let mut auxv = Vec::new();
        for i in (sp + 48..).step_by(16) {
            let k = word(&region, BASE, i);
            auxv.push((k, word(&region, BASE, i + 8)));
            if k == AT_NULL {
                break;
            }
        }
        assert!(auxv.contains(&(AT_PAGESZ, 4096)));
        assert!(auxv.contains(&(AT_ENTRY, 0x40_1000)));
        assert_eq!(auxv.last(), Some(&(AT_NULL, 0)));
        let execfn = auxv.iter().find(|(k, _)| *k == AT_EXECFN).unwrap().1;
        assert_eq!(cstr(&region, BASE, execfn), "prog");
    }
}
