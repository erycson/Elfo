//! Patched code, kept in the memory the container's processes share. A process gets what its
//! parent built with the `fork` that made it, but what it builds itself dies with it: a shell that
//! runs the same program over and over would patch that program's libraries in every child.
//!
//! Every process of a container runs the same loader, so the instructions are copied as they are.

use super::Patched;
use crate::ram::common::{self, Vector};
use crate::section::{self, Section};
use crate::shape::{Shared, shapes, shared, sized};
use iced_x86::Instruction;
use std::sync::{Arc, OnceLock};

/// Most bytes of common memory spent; beyond that, further code is patched by who runs it.
const MOST: usize = 16 << 20;

#[repr(C)]
#[derive(Clone, Copy)]
struct Entry {
    name: [u64; 2],
    len: u64,
    block: u64,
    /// Where the patched pages are in [`code`]: 0 is nowhere, [`WRITING`] not yet, and the rest is
    /// the offset plus [`AT`].
    pages: u64,
}
shared!(Entry {
    name,
    len,
    block,
    pages
});

const WRITING: u64 = 1;
const AT: u64 = 2;

#[repr(C)]
struct List {
    entries: Vector,
    used: u64,
    /// Bytes of [`code`] given out.
    pages: u64,
}
shared!(List {
    entries,
    used,
    pages
});

/// Starts each block; the sites, the writes, the suspects, the written bytes, as many that were
/// there before and the stubs follow it.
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
    suspects: u64,
}
shared!(Head {
    addr,
    delta,
    sites,
    writes,
    bytes,
    stubs,
    stub_block,
    suspects
});

/// Only those of one container read it, and they are all of one build of Elfo.
impl Shared for Instruction {
    const SHAPE: u64 = sized::<Self>();
}

/// What is kept in the common memory.
pub const KEPT: &[u64] = shapes!(Entry, List, Head, Instruction, (u32, u32));

const _: () = assert!(align_of::<Instruction>() <= 8 && size_of::<Head>().is_multiple_of(8));

/// With the lock held.
fn list() -> &'static mut List {
    let root = common::built_root();
    // SAFETY: a field of the common memory, only touched with the lock held; the block it points
    // to is a zeroed (empty) list that is never released.
    unsafe {
        if *root == 0 {
            *root = common::sure(|| common::allocate_of::<List>(0));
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
        let suspects = writes.add(head.writes as usize).cast::<u32>();
        let bytes = suspects.add(head.suspects as usize).cast::<u8>();
        let was = bytes.add(head.bytes as usize);
        let stubs = was.add(head.bytes as usize);
        let mut stubs = std::slice::from_raw_parts(stubs, head.stubs as usize).to_vec();
        stubs.resize(head.stub_block as usize, 0);
        Some(Patched {
            addr: head.addr,
            delta: head.delta,
            stubs,
            writes: std::slice::from_raw_parts(writes, head.writes as usize).to_vec(),
            bytes: std::slice::from_raw_parts(bytes, head.bytes as usize).to_vec(),
            was: std::slice::from_raw_parts(was, head.bytes as usize).to_vec(),
            sites: std::slice::from_raw_parts(sites, head.sites as usize).to_vec(),
            suspects: std::slice::from_raw_parts(suspects, head.suspects as usize).to_vec(),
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
        suspects: p.suspects.len() as u64,
    };
    let parts = size_of_val(&p.sites[..])
        + size_of_val(&p.writes[..])
        + size_of_val(&p.suspects[..])
        + 2 * p.bytes.len()
        + stubs;
    // Blocks come in powers of two.
    let spent = (size_of::<Head>() + parts).next_power_of_two();
    let _t = common::lock();
    let list = list();
    if list.used as usize + spent > MOST || find(list, name, len).is_some() {
        return;
    }
    // A full common memory only means patching again next time.
    let Some(block) = common::allocate_with::<Head>(0, parts) else {
        return;
    };
    // SAFETY: a block with room for all, just allocated; the parts follow one another in it, each
    // aligned as its type asks (the sites need 8, the pairs and the numbers after them 4).
    unsafe {
        (block as *mut Head).write(head);
        let sites = (block + size_of::<Head>() as u64) as *mut Instruction;
        sites.copy_from_nonoverlapping(p.sites.as_ptr(), p.sites.len());
        let writes = sites.add(p.sites.len()).cast::<(u32, u32)>();
        writes.copy_from_nonoverlapping(p.writes.as_ptr(), p.writes.len());
        let suspects = writes.add(p.writes.len()).cast::<u32>();
        suspects.copy_from_nonoverlapping(p.suspects.as_ptr(), p.suspects.len());
        let bytes = suspects.add(p.suspects.len()).cast::<u8>();
        bytes.copy_from_nonoverlapping(p.bytes.as_ptr(), p.bytes.len());
        let was = bytes.add(p.bytes.len());
        was.copy_from_nonoverlapping(p.was.as_ptr(), p.was.len());
        was.add(p.was.len())
            .copy_from_nonoverlapping(p.stubs.as_ptr(), stubs);
    }
    let entry = Entry {
        name,
        len: len as u64,
        block,
        pages: 0,
    };
    match list.entries.push(entry) {
        Some(()) => list.used += spent as u64,
        None => common::release_with::<Head>(block, parts),
    }
}

/// Patched pages and stubs, mapped by every process that runs that code instead of copying each
/// page to patch it. The memory is only spent on code that a second process maps.
static CODE: OnceLock<Option<Arc<Section>>> = OnceLock::new();
/// Address space of [`CODE`], and the most one piece of code may take of it.
const CODE_SIZE: u64 = 64 << 20;
const LARGEST: u64 = 16 << 20;

/// Before the first `fork`, for all the processes to have the same section and the same list of
/// what is in it.
pub fn start() {
    {
        let _t = common::lock();
        list();
    }
    CODE.get_or_init(|| section::create_code(CODE_SIZE).ok().map(Arc::new));
}

pub(super) fn code() -> Option<&'static Arc<Section>> {
    CODE.get()?.as_ref()
}

/// The entry of that code, if it was built with the stubs at `delta`. With the lock held.
fn entry(name: [u64; 2], len: usize, delta: u64) -> Option<&'static mut Entry> {
    // SAFETY: vector of Entry, only touched with the lock held; the head was written before the
    // entry was listed. Another process may have patched the code first, its stubs elsewhere.
    unsafe {
        list()
            .entries
            .slice::<Entry>()
            .iter_mut()
            .find(|e| e.name == name && e.len == len as u64)
            .filter(|e| (*(e.block as *const Head)).delta == delta)
    }
}

/// Where the patched pages of that code are in [`code`], with the stubs after them.
pub(super) fn pages_at(name: [u64; 2], len: usize, delta: u64) -> Option<u64> {
    let _t = common::lock();
    entry(name, len, delta)?.pages.checked_sub(AT)
}

/// `size` bytes of [`code`] for the caller to write those pages to, unless someone already did or
/// is doing it. They count once [`pages_written`] says so.
pub(super) fn claim_pages(name: [u64; 2], len: usize, delta: u64, size: u64) -> Option<u64> {
    let _t = common::lock();
    let at = list().pages;
    let e = entry(name, len, delta).filter(|e| e.pages == 0)?;
    if size > LARGEST || at + size > CODE_SIZE {
        return None;
    }
    e.pages = WRITING;
    list().pages += size;
    Some(at)
}

pub(super) fn pages_written(name: [u64; 2], len: usize, delta: u64, at: u64) {
    let _t = common::lock();
    if let Some(e) = entry(name, len, delta) {
        e.pages = at + AT;
    }
}
