//! Initial stack of the Linux process (argc, argv, envp, auxv), built the way the kernel does.
//! The build writes into a byte slice, so it is testable without touching real memory.

use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicU64, Ordering};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
};

pub const STACK_SIZE: usize = 8 << 20;

pub const AT_NULL: u64 = 0;
pub const AT_PHDR: u64 = 3;
pub const AT_PHENT: u64 = 4;
pub const AT_PHNUM: u64 = 5;
pub const AT_PAGESZ: u64 = 6;
pub const AT_BASE: u64 = 7;
pub const AT_ENTRY: u64 = 9;
pub const AT_UID: u64 = 11;
pub const AT_EUID: u64 = 12;
pub const AT_GID: u64 = 13;
pub const AT_EGID: u64 = 14;
pub const AT_CLKTCK: u64 = 17;
pub const AT_SECURE: u64 = 23;
pub const AT_RANDOM: u64 = 25;
pub const AT_EXECFN: u64 = 31;

/// Reservation of the stack of the current program.
static CURRENT: AtomicU64 = AtomicU64::new(0);

/// execve: returns the old program's stack.
pub fn release() {
    let p = CURRENT.swap(0, Ordering::Relaxed);
    if p != 0 {
        // SAFETY: base returned by VirtualAlloc; nobody else runs on it.
        unsafe { VirtualFree(p as *mut std::ffi::c_void, 0, MEM_RELEASE) };
    }
}

/// Address space kept free on both sides of the stack. Windows would put there whatever is mapped
/// next, and that can be the bytes of a file in RAM, which every process of the container has: a
/// program that writes past its arguments must fault, and not change what the others read.
const GUARD: usize = 64 << 10;

/// Reserves the stack. Returns the base address and the slice covering it (valid until `release`).
/// `fixed`: at the same address in every run, if it is free.
pub fn alloc(fixed: bool) -> Result<(u64, &'static mut [u8]), String> {
    // SAFETY: asks the system for a new region, with no overlap with anything existing, and
    // commits a part of it.
    let (whole, p) = unsafe {
        const WHOLE: usize = STACK_SIZE + 2 * GUARD;
        let reserve = |at| VirtualAlloc(at, WHOLE, MEM_RESERVE, PAGE_NOACCESS);
        let mut whole = ptr::null_mut();
        if fixed {
            whole = reserve(crate::mm::below_the_fixed(WHOLE));
        }
        if whole.is_null() {
            whole = reserve(ptr::null());
        }
        let at = whole.wrapping_byte_add(GUARD);
        let p = match whole.is_null() {
            true => whole,
            false => VirtualAlloc(at, STACK_SIZE, MEM_COMMIT, PAGE_READWRITE),
        };
        (whole, p)
    };
    if p.is_null() {
        let e = std::io::Error::last_os_error();
        // SAFETY: the reservation made above (or null, which only fails).
        unsafe { VirtualFree(whole, 0, MEM_RELEASE) };
        return Err(format!("no memory for the stack: {e}"));
    }
    CURRENT.store(whole as u64, Ordering::Relaxed);
    // SAFETY: the region was committed with STACK_SIZE bytes RW and only `release` gives it back.
    let region = unsafe { slice::from_raw_parts_mut(p.cast::<u8>(), STACK_SIZE) };
    Ok((p as u64, region))
}

/// Cursor that pushes from top to bottom inside the region.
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
    crate::sys::random(&mut out);
    out
}

/// Builds the stack in `region` (whose start address is `base`) and returns the entry rsp,
/// aligned to 16 bytes and pointing at argc. `aux` carries AT_PHDR, AT_PHENT, AT_PHNUM,
/// AT_PAGESZ and AT_ENTRY; AT_RANDOM, AT_EXECFN and AT_NULL are appended here.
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
    // The arguments and then the environment in one stretch, in their order. Programs that change
    // their title rely on it: from `argv[0]` they write up to the end of the last argument (libuv)
    // or of the last variable, and in any other order that lands on other strings.
    d.push(&[0; 8]);
    let exec_fn = d.push_cstr(&argv[0]);
    let mut strings = |list: &[String]| -> Vec<u64> {
        let mut at: Vec<u64> = list.iter().rev().map(|s| d.push_cstr(s)).collect();
        at.reverse();
        at
    };
    let env_ptrs = strings(envp);
    let arg_ptrs = strings(argv);
    let random = d.push(&random16());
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
    fn stack_has_readable_argc_argv_envp_and_auxv() {
        const BASE: u64 = 0x10_0000;
        let mut region = vec![0u8; 4096];
        let argv = vec!["prog".to_string(), "x".to_string()];
        let envp = vec!["A=1".to_string()];
        let aux = [(AT_PAGESZ, 4096), (AT_ENTRY, 0x40_1000)];

        let sp = fill(&mut region, BASE, &argv, &envp, &aux);

        assert_eq!(sp % 16, 0, "entry rsp must be 16-byte aligned");
        assert_eq!(word(&region, BASE, sp), 2, "argc");
        let argv0 = word(&region, BASE, sp + 8);
        let argv1 = word(&region, BASE, sp + 16);
        assert_eq!(cstr(&region, BASE, argv0), "prog");
        assert_eq!(cstr(&region, BASE, argv1), "x");
        assert_eq!(word(&region, BASE, sp + 24), 0, "end of argv");
        assert_eq!(cstr(&region, BASE, word(&region, BASE, sp + 32)), "A=1");
        assert_eq!(word(&region, BASE, sp + 40), 0, "end of envp");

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

    #[test]
    fn arguments_and_environment_are_one_stretch_in_order() {
        const BASE: u64 = 0x10_0000;
        let mut region = vec![0u8; 4096];
        let argv = ["prog", "run", "x"].map(String::from);
        let envp = ["PATH=/bin", "A=", "B=2"].map(String::from);

        let sp = fill(&mut region, BASE, &argv, &envp, &[]);

        let at = (word(&region, BASE, sp + 8) - BASE) as usize;
        let expected = b"prog\0run\0x\0PATH=/bin\0A=\0B=2\0prog\0";
        assert_eq!(&region[at..at + expected.len()], expected);
        let pointers = [8, 16, 24, 40, 48, 56].map(|o| word(&region, BASE, sp + o));
        let texts = pointers.map(|p| cstr(&region, BASE, p));
        assert_eq!(texts, ["prog", "run", "x", "PATH=/bin", "A=", "B=2"]);
    }

    #[test]
    fn nothing_is_put_next_to_the_stack() {
        use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
        let state = |at: u64| unsafe {
            let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
            VirtualQuery(at as *const _, &mut info, size_of_val(&info));
            info.State
        };
        let (base, region) = alloc(false).unwrap();
        let end = base + region.len() as u64;
        assert_eq!([base, end - 1].map(state), [MEM_COMMIT; 2]);
        let around = [base - GUARD as u64, base - 1, end, end + GUARD as u64 - 1];
        assert_eq!(around.map(state), [MEM_RESERVE; 4]);
        release();
        assert_ne!(state(base), MEM_COMMIT);
    }
}
