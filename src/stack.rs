//! Pilha inicial do processo Linux: argc, argv, envp, auxv (como o kernel faz).

use std::hash::{BuildHasher, Hasher};
use std::collections::hash_map::RandomState;
use std::ptr;
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};

pub const STACK_SIZE: usize = 8 << 20;

pub const AT_NULL: u64 = 0;
pub const AT_PHDR: u64 = 3;
pub const AT_PHENT: u64 = 4;
pub const AT_PHNUM: u64 = 5;
pub const AT_PAGESZ: u64 = 6;
pub const AT_ENTRY: u64 = 9;
pub const AT_RANDOM: u64 = 25;
pub const AT_EXECFN: u64 = 31;

pub fn alloc() -> Result<u64, String> {
    let p = unsafe {
        VirtualAlloc(ptr::null(), STACK_SIZE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
    };
    if p.is_null() {
        return Err(format!("sem memoria para a pilha: {}", std::io::Error::last_os_error()));
    }
    Ok(p as u64)
}

/// Empilha bytes de cima para baixo e devolve o endereço onde ficaram.
fn push(cur: &mut u64, bytes: &[u8]) -> u64 {
    *cur -= bytes.len() as u64;
    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), *cur as *mut u8, bytes.len()) };
    *cur
}

fn push_cstr(cur: &mut u64, s: &str) -> u64 {
    let mut v = s.as_bytes().to_vec();
    v.push(0);
    push(cur, &v)
}

fn random16() -> [u8; 16] {
    let mut out = [0u8; 16];
    for chunk in out.chunks_mut(8) {
        let h = RandomState::new().build_hasher().finish();
        chunk.copy_from_slice(&h.to_le_bytes());
    }
    out
}

/// Monta a pilha e devolve o rsp de entrada (16 bytes alinhado, apontando para argc).
/// `aux` traz AT_PHDR/AT_PHENT/AT_PHNUM/AT_PAGESZ/AT_ENTRY; AT_RANDOM, AT_EXECFN e AT_NULL são acrescentados aqui.
pub fn build(base: u64, size: usize, argv: &[String], envp: &[String], aux: &[(u64, u64)]) -> u64 {
    let mut cur = base + size as u64;
    let exec_fn = push_cstr(&mut cur, &argv[0]);
    let rnd = push(&mut cur, &random16());
    let arg_ptrs: Vec<u64> = argv.iter().map(|a| push_cstr(&mut cur, a)).collect();
    let env_ptrs: Vec<u64> = envp.iter().map(|e| push_cstr(&mut cur, e)).collect();
    cur &= !15;

    let mut words: Vec<u64> = vec![argv.len() as u64];
    words.extend(arg_ptrs);
    words.push(0);
    words.extend(env_ptrs);
    words.push(0);
    for (k, v) in aux {
        words.push(*k);
        words.push(*v);
    }
    for (k, v) in [(AT_RANDOM, rnd), (AT_EXECFN, exec_fn), (AT_NULL, 0)] {
        words.push(k);
        words.push(v);
    }
    let sp = (cur - words.len() as u64 * 8) & !15;
    for (i, w) in words.iter().enumerate() {
        unsafe { ptr::write_unaligned((sp + i as u64 * 8) as *mut u64, *w) };
    }
    sp
}
