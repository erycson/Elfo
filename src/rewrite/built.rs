//! Patched code, kept in the memory the container's processes share. A process gets what its
//! parent built with the `fork` that made it, but what it builds itself dies with it: a shell that
//! runs the same program over and over would patch that program's libraries in every child.
//!
//! Every process of a container runs the same loader, so the instructions are copied as they are.

use super::Patched;
use crate::ram::common::{self, Vector};
use iced_x86::Instruction;

/// Most bytes of common memory spent; beyond that, further code is patched by who runs it.
const MOST: usize = 16 << 20;

#[repr(C)]
#[derive(Clone, Copy)]
struct Entry {
    name: [u64; 2],
    len: u64,
    block: u64,
}

#[repr(C)]
struct List {
    entries: Vector,
    used: u64,
}

/// Starts each block; the sites, the writes, the written bytes and the stubs follow it.
#[repr(C)]
#[derive(Clone, Copy)]
struct Head {
    addr: u64,
    delta: u64,
    sites: u64,
    writes: u64,
    bytes: u64,
    /// The stubs without the zeros at their end, and with them.
    stubs: u64,
    stub_block: u64,
}

const _: () = assert!(align_of::<Instruction>() <= 8 && size_of::<Head>().is_multiple_of(8));

/// With the lock held.
fn list() -> &'static mut List {
    let root = common::built_root();
    // SAFETY: a field of the common memory, only touched with the lock held; the block it points
    // to is a zeroed (empty) list that is never released.
    unsafe {
        if *root == 0 {
            *root = common::allocate(size_of::<List>()).expect("common memory");
        }
        &mut *(*root as *mut List)
    }
}

/// The entry of that code. With the lock held.
fn find(list: &List, name: [u64; 2], len: usize) -> Option<u64> {
    // SAFETY: vector of Entry.
    unsafe { list.entries.slice::<Entry>() }
        .iter()
        .find(|e| e.name == name && e.len == len as u64)
        .map(|e| e.block)
}

pub(super) fn get(name: [u64; 2], len: usize) -> Option<Patched> {
    let block = {
        let _t = common::lock();
        find(list(), name, len)?
    };
    // SAFETY: written whole by `put` before the entry was listed, and never changed or released.
    unsafe {
        let head = (block as *const Head).read();
        let sites = (block + size_of::<Head>() as u64) as *const Instruction;
        let writes = sites.add(head.sites as usize).cast::<(u32, u32)>();
        let bytes = writes.add(head.writes as usize).cast::<u8>();
        let stubs = bytes.add(head.bytes as usize);
        let mut stubs = std::slice::from_raw_parts(stubs, head.stubs as usize).to_vec();
        stubs.resize(head.stub_block as usize, 0);
        Some(Patched {
            addr: head.addr,
            delta: head.delta,
            stubs,
            writes: std::slice::from_raw_parts(writes, head.writes as usize).to_vec(),
            bytes: std::slice::from_raw_parts(bytes, head.bytes as usize).to_vec(),
            sites: std::slice::from_raw_parts(sites, head.sites as usize).to_vec(),
        })
    }
}

pub(super) fn put(name: [u64; 2], len: usize, p: &Patched) {
    let stubs = p.stubs.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    let head = Head {
        addr: p.addr,
        delta: p.delta,
        sites: p.sites.len() as u64,
        writes: p.writes.len() as u64,
        bytes: p.bytes.len() as u64,
        stubs: stubs as u64,
        stub_block: p.stubs.len() as u64,
    };
    let size = size_of::<Head>()
        + size_of_val(&p.sites[..])
        + size_of_val(&p.writes[..])
        + p.bytes.len()
        + stubs;
    // Blocks come in powers of two.
    let spent = size.next_power_of_two();
    let _t = common::lock();
    let list = list();
    if list.used as usize + spent > MOST || find(list, name, len).is_some() {
        return;
    }
    // A full common memory only means patching again next time.
    let Some(block) = common::allocate(size) else {
        return;
    };
    // SAFETY: a block of `size` bytes, just allocated; the parts follow one another in it, each
    // aligned as its type asks (the sites need 8, the pairs after them 4).
    unsafe {
        (block as *mut Head).write(head);
        let sites = (block + size_of::<Head>() as u64) as *mut Instruction;
        sites.copy_from_nonoverlapping(p.sites.as_ptr(), p.sites.len());
        let writes = sites.add(p.sites.len()).cast::<(u32, u32)>();
        writes.copy_from_nonoverlapping(p.writes.as_ptr(), p.writes.len());
        let bytes = writes.add(p.writes.len()).cast::<u8>();
        bytes.copy_from_nonoverlapping(p.bytes.as_ptr(), p.bytes.len());
        bytes
            .add(p.bytes.len())
            .copy_from_nonoverlapping(p.stubs.as_ptr(), stubs);
    }
    let entry = Entry {
        name,
        len: len as u64,
        block,
    };
    match list.entries.push(entry) {
        Some(()) => list.used += spent as u64,
        None => common::release(block, size),
    }
}
