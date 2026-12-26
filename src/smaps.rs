//! `/proc/<pid>/smaps` and `smaps_rollup`: what is resident of each mapping, asked of Windows page
//! by page (`NtQueryVirtualMemory`). A page mapped by more than one process is shared; a page of a
//! private file mapping that only this process has is a copy it wrote. Windows says nothing of
//! dirty bits.
//!
//! It takes from the working set what has not been used for a while: such a page of the process's
//! own is still resident, but not `Referenced`, until it is only in the page file (`Swap`).

use crate::mm::{self, Kind};
use std::collections::BTreeSet;
use std::ffi::c_void;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HANDLE;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryVirtualMemory(
        process: HANDLE,
        base: *const c_void,
        class: u32,
        info: *mut c_void,
        size: usize,
        done: *mut usize,
    ) -> i32;
}

const CURRENT_PROCESS: HANDLE = -1isize as HANDLE;
const BASIC: u32 = 0;
const WORKING_SET_EX: u32 = 4;
const MEM_COMMIT: u32 = 0x1000;
const PAGE: u64 = 4096;
/// Pages asked for at a time.
const BATCH: usize = 512;

/// MEMORY_BASIC_INFORMATION.
#[repr(C)]
#[derive(Default)]
struct Basic {
    base: usize,
    allocation: usize,
    allocation_protect: u32,
    partition: u16,
    size: usize,
    state: u32,
    protect: u32,
    kind: u32,
}

/// PSAPI_WORKING_SET_EX_INFORMATION.
#[repr(C)]
#[derive(Clone, Copy)]
struct Page {
    address: u64,
    attributes: u64,
}

/// Bytes, but for `pss`, which is in 1/8 of a byte to divide by the sharers without loss.
#[derive(Default, Clone, Copy)]
struct Sums {
    rss: u64,
    pss: u64,
    pss_anon: u64,
    pss_file: u64,
    shared_clean: u64,
    shared_dirty: u64,
    private_clean: u64,
    private_dirty: u64,
    anonymous: u64,
    pss_shared: u64,
    referenced: u64,
    swap: u64,
}

/// Where a page that is not in the working set is: nowhere yet, in RAM or in the page file.
const IN_RAM: u64 = 1;
const PAGED_OUT: u64 = 2;

impl Sums {
    /// Counts a page, as Windows describes it.
    fn page(&mut self, kind: Kind, attributes: u64) {
        if attributes & 1 != 0 {
            self.referenced += PAGE;
            return self.resident(kind, attributes);
        }
        // Of a page of others too, it may be that this process never used it.
        match attributes >> 22 & 3 {
            IN_RAM if kind == Kind::Anonymous => self.resident(kind, 0),
            PAGED_OUT if kind == Kind::Anonymous => self.swap += PAGE,
            _ => {}
        }
    }

    fn resident(&mut self, kind: Kind, attributes: u64) {
        let sharers = attributes >> 1 & 7;
        let shared_bit = attributes >> 15 & 1 != 0;
        let shared = shared_bit && sharers >= 2;
        // A page of a file mapping that is nobody else's to share is a copy made by writing.
        let anonymous = kind == Kind::Anonymous || kind == Kind::File && !shared_bit;
        let share = PAGE * 8 / if shared { sharers } else { 1 };
        self.rss += PAGE;
        self.pss += share;
        *match kind {
            _ if anonymous => &mut self.pss_anon,
            Kind::Shared => &mut self.pss_shared,
            _ => &mut self.pss_file,
        } += share;
        // What is not in a file on a disk is dirty.
        *match (shared, anonymous || kind == Kind::Shared) {
            (true, true) => &mut self.shared_dirty,
            (true, false) => &mut self.shared_clean,
            (false, true) => &mut self.private_dirty,
            (false, false) => &mut self.private_clean,
        } += PAGE;
        if anonymous {
            self.anonymous += PAGE;
        }
    }

    fn add(&mut self, o: &Sums) {
        self.rss += o.rss;
        self.pss += o.pss;
        self.pss_anon += o.pss_anon;
        self.pss_file += o.pss_file;
        self.shared_clean += o.shared_clean;
        self.shared_dirty += o.shared_dirty;
        self.private_clean += o.private_clean;
        self.private_dirty += o.private_dirty;
        self.anonymous += o.anonymous;
        self.pss_shared += o.pss_shared;
        self.referenced += o.referenced;
        self.swap += o.swap;
    }
}

/// `mapped`: told of the pages that have an entry in the page tables.
fn measure(start: u64, end: u64, kind: Kind, mut mapped: impl FnMut(u64)) -> Sums {
    let mut sums = Sums::default();
    let mut pages = [Page {
        address: 0,
        attributes: 0,
    }; BATCH];
    let mut at = start;
    while at < end {
        let mut b = Basic::default();
        // SAFETY: asks about an address of this process into a structure of the given size.
        let status = unsafe {
            NtQueryVirtualMemory(
                CURRENT_PROCESS,
                at as *const c_void,
                BASIC,
                (&raw mut b).cast(),
                size_of::<Basic>(),
                std::ptr::null_mut(),
            )
        };
        let next = (b.base as u64 + b.size as u64).min(end);
        if status < 0 || next <= at {
            break;
        }
        // Only what is committed can be resident: a large reservation is skipped at once.
        while b.state == MEM_COMMIT && at < next {
            let n = (((next - at) / PAGE) as usize).min(BATCH);
            for (i, p) in pages[..n].iter_mut().enumerate() {
                *p = Page {
                    address: at + i as u64 * PAGE,
                    attributes: 0,
                };
            }
            // SAFETY: `n` entries of the array, which is what the size says.
            let status = unsafe {
                NtQueryVirtualMemory(
                    CURRENT_PROCESS,
                    std::ptr::null(),
                    WORKING_SET_EX,
                    pages.as_mut_ptr().cast(),
                    n * size_of::<Page>(),
                    std::ptr::null_mut(),
                )
            };
            if status >= 0 {
                for p in &pages[..n] {
                    let before = sums.rss + sums.swap;
                    sums.page(kind, p.attributes);
                    if sums.rss + sums.swap != before {
                        mapped(p.address);
                    }
                }
            }
            at += n as u64 * PAGE;
        }
        at = next;
    }
    sums
}

/// The first page of `[start, end)` that has an entry in the page tables.
pub fn lowest_mapped(start: u64, end: u64) -> Option<u64> {
    let mut lowest = None;
    measure(start, end, Kind::Anonymous, |page| {
        lowest.get_or_insert(page);
    });
    lowest
}

fn line(s: &mut String, name: &str, bytes: u64) {
    s.push_str(&format!(
        "{:<16}{:>8} kB\n",
        format!("{name}:"),
        bytes / 1024
    ));
}

/// The lines smaps and smaps_rollup share.
fn residency(s: &mut String, m: &Sums, rollup: bool, locked: u64) {
    line(s, "Rss", m.rss);
    line(s, "Pss", m.pss / 8);
    if rollup {
        line(s, "Pss_Anon", m.pss_anon / 8);
        line(s, "Pss_File", m.pss_file / 8);
        line(s, "Pss_Shmem", m.pss_shared / 8);
    }
    line(s, "Shared_Clean", m.shared_clean);
    line(s, "Shared_Dirty", m.shared_dirty);
    line(s, "Private_Clean", m.private_clean);
    line(s, "Private_Dirty", m.private_dirty);
    line(s, "Referenced", m.referenced);
    line(s, "Anonymous", m.anonymous);
    // Elfo keeps no lazily freed, huge or hugetlb pages.
    for name in [
        "LazyFree",
        "AnonHugePages",
        "ShmemPmdMapped",
        "FilePmdMapped",
        "Shared_Hugetlb",
        "Private_Hugetlb",
    ] {
        line(s, name, 0);
    }
    line(s, "Swap", m.swap);
    // What is paged out is of this process alone.
    line(s, "SwapPss", m.swap);
    line(s, "Locked", locked / 8);
}

/// The memory of the process in `status`, `stat` and `statm`, in bytes.
#[derive(Default, Clone, Copy)]
pub struct Memory {
    pub size: u64,
    pub anonymous: u64,
    pub file: u64,
    pub shared: u64,
    pub swap: u64,
    /// Private and writable, but for the stack.
    pub data: u64,
    pub stack: u64,
    /// Code of the program, and other code.
    pub text: u64,
    pub library: u64,
    pub page_tables: u64,
}

impl Memory {
    pub fn resident(&self) -> u64 {
        self.anonymous + self.file + self.shared
    }
}

/// The page tables x86-64 takes to map pages, but for the top one, which `mm_pgtables_bytes`
/// does not count: a table of 4 KB for each 2 MB with a page mapped, one above for each 1 GB and
/// one for each 512 GB.
#[derive(Default)]
struct Tables([BTreeSet<u64>; 3]);

impl Tables {
    fn map(&mut self, page: u64) {
        let [pte, pmd, pud] = &mut self.0;
        // Pages come in order: most are under the table of the one before.
        if pte.last() != Some(&(page >> 21)) && pte.insert(page >> 21) {
            pmd.insert(page >> 30);
            pud.insert(page >> 39);
        }
    }

    fn bytes(&self) -> u64 {
        self.0.iter().map(|t| t.len() as u64 * PAGE).sum()
    }
}

/// What was last measured, when, and how long it took.
static LAST: Mutex<Option<(Memory, Instant, Duration)>> = Mutex::new(None);
/// Measuring takes at most one part in this many of the time.
const SHARE: u32 = 20;

/// A forked process measures its own.
pub fn in_child() {
    *LAST.lock().expect("memory of the process") = None;
}

/// The mappings of the guest, without what is of the loader. Linux keeps these counts; here each
/// page is looked at, so a process with much memory that asks all the time is told of a moment ago.
pub fn memory() -> Memory {
    let mut last = LAST.lock().expect("memory of the process");
    if let Some((m, when, took)) = *last
        && when.elapsed() < took * SHARE
        && took > Duration::from_millis(1)
    {
        return m;
    }
    let start = Instant::now();
    let mut m = Memory::default();
    let mut tables = Tables::default();
    for e in mm::extents() {
        let size = e.end - e.start;
        let s = measure(e.start, e.end, e.kind, |page| tables.map(page));
        m.size += size;
        m.swap += s.swap;
        if e.kind == Kind::Shared {
            m.shared += s.rss;
        } else {
            m.anonymous += s.anonymous;
            m.file += s.rss - s.anonymous;
        }
        if e.stack {
            m.stack += size;
        } else if e.writable && e.kind != Kind::Shared {
            m.data += size;
        }
        if e.executable {
            *if e.program {
                &mut m.text
            } else {
                &mut m.library
            } += size;
        }
    }
    m.page_tables = tables.bytes();
    *last = Some((m, Instant::now(), start.elapsed()));
    m
}

pub fn smaps() -> String {
    let mut s = String::new();
    for r in mm::regions() {
        let m = measure(r.start, r.end, r.kind, |_| {});
        s.push_str(&r.line);
        line(&mut s, "Size", r.end - r.start);
        line(&mut s, "KernelPageSize", PAGE);
        line(&mut s, "MMUPageSize", PAGE);
        residency(&mut s, &m, false, if r.locked { m.pss } else { 0 });
        s.push_str("THPeligible:    0\nVmFlags: ");
        s.push_str(&r.flags);
        s.push('\n');
    }
    s
}

pub fn rollup() -> String {
    let regions = mm::regions();
    let mut all = Sums::default();
    let mut locked = 0;
    for r in &regions {
        let sums = measure(r.start, r.end, r.kind, |_| {});
        locked += if r.locked { sums.pss } else { 0 };
        all.add(&sums);
    }
    let (first, last) = regions
        .iter()
        .fold((u64::MAX, 0), |(a, b), r| (a.min(r.start), b.max(r.end)));
    let mut s = format!(
        "{:08x}-{last:08x} ---p 00000000 00:00 0                          [rollup]\n",
        first.min(last)
    );
    residency(&mut s, &all, true, locked);
    s
}
