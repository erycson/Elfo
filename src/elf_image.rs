//! Maps the PT_LOAD segments. ET_EXEC goes at the fixed addresses the ELF asks for;
//! ET_DYN (PIE and ld.so) goes into the arena at any free address. Both are memory `mm` manages.

use crate::elf::{Elf, PF_R, PF_W, PF_X, Segment};
use crate::mm;
use std::ffi::c_void;
use std::ptr;
use std::sync::Mutex;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect,
};

/// VirtualAlloc reserves in 64 KB blocks; the ELF uses 4 KB pages.
const GRAN: u64 = 0x10000;
const PAGE: u64 = 0x1000;

/// Allocations outside the arena that `mm` does not manage (the stubs of an ET_EXEC image).
static FIXED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

pub fn register_fixed(base: u64) {
    FIXED.lock().expect("images mutex poisoned").push(base);
}

/// execve: frees what lives outside the arena, except the allocations of the images that stay.
pub fn release(keep: &[(u64, u64)]) {
    FIXED.lock().expect("images mutex poisoned").retain(|&p| {
        let kept = keep.iter().any(|&(a, _)| a == p);
        if !kept {
            // SAFETY: base returned by VirtualAlloc; the old program no longer runs.
            unsafe { VirtualFree(p as *mut c_void, 0, MEM_RELEASE) };
        }
        kept
    });
}

/// Range [lo, hi) relative to the ELF, aligned to 64 KB, covering all segments.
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

/// The memory the image takes: `[start, end)`.
pub fn extent(elf: &Elf, base: u64) -> (u64, u64) {
    let (lo, hi) = span(elf);
    (base.wrapping_add(lo), base.wrapping_add(hi))
}

/// The pages of the writable segments, or `None` if one of them also holds code: the image
/// could then not get its data back without losing the rewritten instructions.
pub fn data_pages(elf: &Elf, base: u64) -> Option<Vec<(u64, u64)>> {
    let pages = |s: &Segment| {
        let start = base.wrapping_add(s.vaddr);
        (
            start & !(PAGE - 1),
            (start + s.memsz + PAGE - 1) & !(PAGE - 1),
        )
    };
    let mut data: Vec<(u64, u64)> = elf
        .segments
        .iter()
        .filter(|s| s.flags & PF_W != 0 && s.memsz != 0)
        .map(pages)
        .collect();
    data.sort_unstable();
    data.dedup_by(|next, last| {
        let joins = next.0 <= last.1;
        if joins {
            last.1 = last.1.max(next.1);
        }
        joins
    });
    let code = elf.segments.iter().filter(|s| s.flags & PF_X != 0);
    for (a, b) in code.map(pages) {
        if data.iter().any(|&(x, y)| a < y && x < b) {
            return None;
        }
    }
    Some(data)
}

/// execve into the image already in memory: its data goes back to what the file says, zeros
/// included. The code stays, rewritten as it is. `protect` follows.
pub fn refresh(elf: &Elf, data: &[u8], base: u64, pages: &[(u64, u64)]) -> Result<(), String> {
    for &(a, b) in pages {
        let len = (b - a) as usize;
        // SAFETY: pages of this image's own reservation; no thread of the old program is left.
        // New pages come zeroed, and only those the program touches cost anything.
        let fresh = unsafe {
            VirtualFree(a as *mut c_void, len, MEM_DECOMMIT) != 0
                && !VirtualAlloc(a as *const c_void, len, MEM_COMMIT, PAGE_READWRITE).is_null()
        };
        if !fresh {
            return Err(format!(
                "could not renew the data at 0x{a:x}: {}",
                std::io::Error::last_os_error()
            ));
        }
        for s in &elf.segments {
            let start = base.wrapping_add(s.vaddr);
            let (from, to) = (start.max(a), (start + s.filesz).min(b));
            if from >= to {
                continue;
            }
            let at = (s.offset + (from - start)) as usize;
            let src = &data[at..at + (to - from) as usize];
            // SAFETY: `from..to` is inside the pages committed RW just above.
            unsafe { ptr::copy_nonoverlapping(src.as_ptr(), from as *mut u8, src.len()) };
        }
    }
    Ok(())
}

/// Reserves the image and copies the segment bytes. Everything stays RW until `protect`,
/// so the rewriter can modify the code. Returns the base: address = base + vaddr.
pub fn load(elf: &Elf, data: &[u8]) -> Result<u64, String> {
    let (lo, hi) = span(elf);
    let base = if elf.is_dyn() {
        let at = mm::reserve(hi - lo)?;
        mm::commit_rw(at, hi - lo)?;
        at.wrapping_sub(lo)
    } else {
        mm::reserve_fixed(lo, hi - lo)?;
        0
    };
    for s in &elf.segments {
        let src = &data[s.offset as usize..(s.offset + s.filesz) as usize];
        // SAFETY: the destination is committed RW (above) and covers vaddr..vaddr+filesz.
        unsafe { ptr::copy_nonoverlapping(src.as_ptr(), (base + s.vaddr) as *mut u8, src.len()) };
    }
    Ok(base)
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

/// Applies the final protection page by page (summing the permissions of
/// segments that share a page). After this the code is RX, without W.
pub fn protect(elf: &Elf, base: u64) -> Result<(), String> {
    let (lo_rel, hi_rel) = span(elf);
    let lo = base + lo_rel;
    let n = ((hi_rel - lo_rel) / PAGE) as usize;
    let mut perm = vec![0u8; n];
    for s in &elf.segments {
        mark(&mut perm, lo, base, s);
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
                "VirtualProtect failed at 0x{:x}",
                lo + i as u64 * PAGE
            ));
        }
        i = j;
    }
    Ok(())
}

fn mark(perm: &mut [u8], lo: u64, base: u64, s: &Segment) {
    let a = (base + s.vaddr) & !(PAGE - 1);
    let b = (base + s.vaddr + s.memsz + PAGE - 1) & !(PAGE - 1);
    let mut p = a;
    while p < b {
        perm[((p - lo) / PAGE) as usize] |= seg_bits(s.flags);
        p += PAGE;
    }
}
