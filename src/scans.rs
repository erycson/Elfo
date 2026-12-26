//! What a disassembly found, kept in the memory the container's processes share. Programs are
//! `exec`ed over and over (shells, Postgres): the same bytes always give the same answer, and
//! hashing them costs a fraction of disassembling them.

use crate::ram::common::{self, Vector};
use crate::shape::{shapes, shared};

pub mod stored;

/// One instruction that needs attention, as offsets into the scanned bytes.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Found {
    /// The `syscall` or `fs:` instruction.
    pub at: u32,
    /// Start of its trampoline window, [`TRAP`] for an int3, [`SUSPECT`] or
    /// [`CARRIER`].
    pub begin: u32,
}
shared!(Found { at, begin });

pub const TRAP: u32 = u32::MAX;
/// In place of [`Found::begin`]: the bytes of a `syscall`, not known to be one.
pub const SUSPECT: u32 = u32::MAX - 1;
/// The same plus a length: that many bytes, instructions with those bytes inside, get a trampoline.
pub const CARRIER: u32 = SUSPECT - 64;

/// Most scans kept; beyond that, further code is just disassembled every time.
const MOST: usize = 4096;

#[repr(C)]
#[derive(Clone, Copy)]
struct Entry {
    hash: [u64; 2],
    len: u64,
    found: u64,
    count: u64,
}
shared!(Entry {
    hash,
    len,
    found,
    count
});

/// What is kept in the common memory.
pub const KEPT: &[u64] = shapes!(Entry, Found);

/// Identity of a run of code: two independent 64-bit mixes of every byte.
pub fn hash(code: &[u8]) -> [u64; 2] {
    const K: [u64; 4] = [
        0x9E37_79B1_85EB_CA87,
        0xC2B2_AE3D_27D4_EB4F,
        0x1656_67B1_9E37_79F9,
        0x85EB_CA77_C2B2_AE63,
    ];
    let mut lanes = [K[1], K[2], K[3], K[0]];
    let (blocks, rest) = code.as_chunks::<32>();
    let mix = |lanes: &mut [u64; 4], block: &[u8]| {
        for (i, lane) in lanes.iter_mut().enumerate() {
            let word = u64::from_le_bytes(block[i * 8..i * 8 + 8].try_into().expect("8 bytes"));
            *lane = (*lane ^ word).wrapping_mul(K[i]).rotate_left(29);
        }
    };
    for block in blocks {
        mix(&mut lanes, block);
    }
    let mut last = [0u8; 32];
    last[..rest.len()].copy_from_slice(rest);
    mix(&mut lanes, &last);
    let fold = |a: u64, b: u64| {
        let x = (a ^ b.rotate_left(32)).wrapping_mul(K[0]);
        x ^ (x >> 31)
    };
    [fold(lanes[0], lanes[1]), fold(lanes[2], lanes[3])]
}

/// The list in the common memory. With the lock held.
fn entries() -> &'static mut Vector {
    let root = common::scans_root();
    // SAFETY: a header field of the common memory, only touched with the lock held; the block
    // it points to is a zeroed (empty) vector that is never released.
    unsafe {
        if *root == 0 {
            *root = common::sure(|| common::allocate_of::<Vector>(0));
        }
        &mut *(*root as *mut Vector)
    }
}

/// What an earlier scan of the same bytes found.
pub fn get(hash: [u64; 2], len: usize) -> Option<Vec<Found>> {
    if let Some(found) = stored::find(hash, len) {
        return Some(found);
    }
    let _t = common::lock();
    // SAFETY: vector of Entry.
    let e = *unsafe { entries().slice::<Entry>() }
        .iter()
        .find(|e| e.hash == hash && e.len == len as u64)?;
    if e.count == 0 {
        return Some(Vec::new());
    }
    // SAFETY: the block holds `count` records and lives as long as the container.
    Some(unsafe { std::slice::from_raw_parts(e.found as *const Found, e.count as usize) }.to_vec())
}

pub fn put(hash: [u64; 2], len: usize, found: &[Found]) {
    let _t = common::lock();
    let list = entries();
    if list.len() >= MOST {
        return;
    }
    let mut at = 0;
    if !found.is_empty() {
        let Some(block) = common::allocate_row::<Found>(0, found.len()) else {
            return;
        };
        // SAFETY: a block of that size, just allocated.
        unsafe { std::ptr::copy_nonoverlapping(found.as_ptr(), block as *mut Found, found.len()) };
        at = block;
    }
    // A full common memory only means scanning again next time.
    let _ = list.push(Entry {
        hash,
        len: len as u64,
        found: at,
        count: found.len() as u64,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_byte_changes_the_hash() {
        let code = [0x90u8; 100];
        let base = hash(&code);
        for i in 0..code.len() {
            let mut other = code;
            other[i] = 0x91;
            assert_ne!(hash(&other), base, "byte {i}");
        }
        assert_ne!(hash(&code[..99]), base);
    }
}
