//! `/proc/<pid>/smaps` and `smaps_rollup`: what is resident of each mapping, asked of Windows page
//! by page (`NtQueryVirtualMemory`). A page mapped by more than one process is shared; a page of a
//! private file mapping that only this process has is a copy it wrote. Windows says nothing of
//! dirty bits or of what it paged out, so `Referenced` and `Swap` are not listed.

use crate::mm;
use std::ffi::c_void;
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
    locked: u64,
}

impl Sums {
    /// Counts a resident page: of a file or anonymous, and as Windows describes it.
    fn page(&mut self, file: bool, attributes: u64) {
        let sharers = attributes >> 1 & 7;
        let shared_bit = attributes >> 15 & 1 != 0;
        let shared = shared_bit && sharers >= 2;
        // A page of a file mapping that is nobody else's to share is a copy made by writing.
        let anonymous = !file || !shared_bit;
        let share = PAGE * 8 / if shared { sharers } else { 1 };
        self.rss += PAGE;
        self.pss += share;
        *if anonymous {
            &mut self.pss_anon
        } else {
            &mut self.pss_file
        } += share;
        *match (shared, anonymous) {
            (true, true) => &mut self.shared_dirty,
            (true, false) => &mut self.shared_clean,
            (false, true) => &mut self.private_dirty,
            (false, false) => &mut self.private_clean,
        } += PAGE;
        if anonymous {
            self.anonymous += PAGE;
        }
        if attributes >> 22 & 1 != 0 {
            self.locked += PAGE;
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
        self.locked += o.locked;
    }
}

fn measure(start: u64, end: u64, file: bool) -> Sums {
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
                for p in pages[..n].iter().filter(|p| p.attributes & 1 != 0) {
                    sums.page(file, p.attributes);
                }
            }
            at += n as u64 * PAGE;
        }
        at = next;
    }
    sums
}

fn line(s: &mut String, name: &str, bytes: u64) {
    s.push_str(&format!(
        "{:<16}{:>8} kB\n",
        format!("{name}:"),
        bytes / 1024
    ));
}

/// The lines smaps and smaps_rollup share.
fn residency(s: &mut String, m: &Sums, rollup: bool) {
    line(s, "Rss", m.rss);
    line(s, "Pss", m.pss / 8);
    if rollup {
        line(s, "Pss_Anon", m.pss_anon / 8);
        line(s, "Pss_File", m.pss_file / 8);
        line(s, "Pss_Shmem", 0);
    }
    line(s, "Shared_Clean", m.shared_clean);
    line(s, "Shared_Dirty", m.shared_dirty);
    line(s, "Private_Clean", m.private_clean);
    line(s, "Private_Dirty", m.private_dirty);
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
    line(s, "Locked", m.locked);
}

pub fn smaps() -> String {
    let mut s = String::new();
    for r in mm::regions() {
        let m = measure(r.start, r.end, r.file);
        s.push_str(&r.line);
        line(&mut s, "Size", r.end - r.start);
        line(&mut s, "KernelPageSize", PAGE);
        line(&mut s, "MMUPageSize", PAGE);
        residency(&mut s, &m, false);
        s.push_str("THPeligible:    0\nVmFlags: ");
        s.push_str(&r.flags);
        s.push('\n');
    }
    s
}

pub fn rollup() -> String {
    let regions = mm::regions();
    let mut all = Sums::default();
    for r in &regions {
        all.add(&measure(r.start, r.end, r.file));
    }
    let (first, last) = regions
        .iter()
        .fold((u64::MAX, 0), |(a, b), r| (a.min(r.start), b.max(r.end)));
    let mut s = format!(
        "{:08x}-{last:08x} ---p 00000000 00:00 0                          [rollup]\n",
        first.min(last)
    );
    residency(&mut s, &all, true);
    s
}
