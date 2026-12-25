//! What the rewriter would do to every ELF file of a folder, held against what the files say of
//! themselves:
//!
//! `ELFO_CHECK_ELFS=folder cargo test --release --bin elfo -- --ignored --nocapture every_patch`
//!
//! Each file with an unwind table is then read again as if it had none, nor symbols other than
//! those the dynamic linker needs: what is found in it like that, by what is all there is in a
//! static program without them, is held against what the whole file proves.
//!
//! `ELFO_CHECK_LIST` names a file to get each patch: ELF file, first and last byte, and whether
//! it is in a function, in no symbol or, which fails the test, in an object. It gets the bytes of
//! a `syscall` that stay unproven too.

use super::*;
use crate::elf::layout::stripped;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct Count {
    files: usize,
    code: u64,
    raw: usize,
    syscalls: usize,
    traps: usize,
    fs: usize,
    carriers: usize,
    in_functions: usize,
    in_nothing: usize,
    in_objects: usize,
    suspects: usize,
    /// Of what is there after the patches, the bytes of a `syscall` that are no suspect.
    unseen: usize,
    suspect_files: usize,
    suspect_pages: usize,
    blind: Blind,
}

/// What was found in the files read as if they had no tables.
#[derive(Default)]
struct Blind {
    files: usize,
    /// Files with nothing left to prove.
    settled: usize,
    /// The `syscall`s and `fs:` accesses the whole file proves, those not proven by it, and those
    /// where it has something else.
    right: usize,
    unknown: usize,
    wrong: usize,
}

impl Count {
    fn add(&mut self, o: Count) {
        self.files += o.files;
        self.code += o.code;
        self.raw += o.raw;
        self.syscalls += o.syscalls;
        self.traps += o.traps;
        self.fs += o.fs;
        self.carriers += o.carriers;
        self.in_functions += o.in_functions;
        self.in_nothing += o.in_nothing;
        self.in_objects += o.in_objects;
        self.suspects += o.suspects;
        self.unseen += o.unseen;
        self.suspect_files += o.suspect_files;
        self.suspect_pages += o.suspect_pages;
        self.blind.files += o.blind.files;
        self.blind.settled += o.blind.settled;
        self.blind.right += o.blind.right;
        self.blind.unknown += o.blind.unknown;
        self.blind.wrong += o.blind.wrong;
    }
}

fn files_in(folder: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files_in(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// `code`, at `from`, as it is once the trampolines are there.
fn patched(s: &Scan, code: &[u8], from: u64) -> Vec<u8> {
    let mut out = code.to_vec();
    // As far from the code as the stubs of a program may be.
    let mut put = |ip: u64, bytes: &[u8]| {
        let at = (ip - from) as usize;
        out[at..at + bytes.len()].copy_from_slice(bytes);
    };
    let mut at = (from + code.len() as u64).next_multiple_of(GRAN);
    for t in &s.tramps {
        while carry::holds(&finish(t, at)) || carry::holds(&t.patch(at)) {
            at += STUB_ALIGN;
        }
        put(t.ip, &t.patch(at));
        at += (t.size() as u64).next_multiple_of(STUB_ALIGN);
    }
    for i in &s.traps {
        put(i.ip(), &[INT3, NOP]);
    }
    out
}

fn check(path: &Path, file: &[u8], count: &mut Count, list: &mut Vec<String>) {
    let read = |at: u64, out: &mut [u8]| {
        let bytes = usize::try_from(at)
            .ok()
            .and_then(|at| file.get(at..at + out.len()));
        bytes.map(|b| out.copy_from_slice(b)).is_some()
    };
    let Some(ranges) = crate::elf::code_ranges(read).or_else(|| crate::elf::code_segments(read))
    else {
        return;
    };
    let source = Source::new(&read);
    count.files += 1;
    let mut left = 0;
    for &(from, to) in &ranges {
        let Some(code) = file.get(from as usize..to as usize) else {
            continue;
        };
        let s = source.scan(code, from, from);
        let layout = source.layout.get().expect("read by the scan");
        let within =
            |list: &[(u64, u64)], a: u64, b: u64| list.iter().any(|&(x, y)| a < y && x < b);
        let patches = (s
            .traps
            .iter()
            .map(|i| (i.ip(), i.next_ip(), i.code(), true, true)))
        .chain((s.tramps.iter()).map(|t| (t.ip, t.ret, t.sys.code(), false, t.how == How::Site)));
        for (a, b, code, trap, site) in patches {
            count.syscalls += usize::from(site && code == Code::Syscall);
            count.traps += usize::from(trap);
            count.fs += usize::from(site && code != Code::Syscall);
            count.carriers += usize::from(!site);
            let what = if within(&layout.objects, a, b) {
                count.in_objects += 1;
                "OBJECT"
            } else if within(&layout.functions, a, b) {
                count.in_functions += 1;
                "function"
            } else {
                count.in_nothing += 1;
                "nothing"
            };
            list.push(format!("{}\t{a:x}\t{:x}\t{what}", path.display(), b - 1));
        }
        count.code += to - from;
        let after = patched(&s, code, from);
        let mut raw: Vec<u32> = pairs(&after, 0, after.len());
        raw.retain(|at| s.suspects.binary_search(at).is_err());
        count.unseen += raw.len();
        list.extend((raw.iter()).map(|at| {
            let at = from + u64::from(*at);
            format!("{}\t{at:x}\t{at:x}\tUNSEEN", path.display())
        }));
        left += s.suspects.len();
        for &at in &s.suspects {
            let at = from + u64::from(at);
            let near = &code
                [(at - from).saturating_sub(8) as usize..code.len().min((at - from) as usize + 8)];
            list.push(format!(
                "{}\t{at:x}\t{:x}\tsuspect {near:02x?}",
                path.display(),
                at + 1
            ));
        }
        let mut pages: Vec<u32> = s.suspects.iter().map(|at| at / PAGE as u32).collect();
        pages.dedup();
        count.suspect_pages += pages.len();
        let mut at = 0;
        while let Some(next) = reach::syscall_bytes(&code[at..]) {
            count.raw += 1;
            at += next + 1;
        }
    }
    count.suspects += left;
    count.suspect_files += usize::from(left != 0);
    let Some(layout) = source.layout.get().filter(|l| !l.bare()) else {
        return;
    };
    let blind = stripped(read).expect("read before");
    if !blind.bare() {
        return;
    }
    count.blind.files += 1;
    let mut left = 0;
    for &(from, to) in &ranges {
        let Some(code) = file.get(from as usize..to as usize) else {
            continue;
        };
        let reach = |layout: &Layout| {
            with_known(layout, &read, from, to - from, |known| {
                reach::reach(code, from, known)
            })
        };
        let (all, some) = (reach(layout), reach(&blind));
        let mut scan = Scan::default();
        rest(code, from, &some, &mut scan);
        left += scan.suspects.len();
        let none = reach::reach(code, from, &Known::default());
        let mut at = 0;
        while let Some(next) = reach::syscall_bytes(&code[at..]) {
            at += next;
            let place = from + at as u64;
            for (found, how) in [(&some, "tables"), (&none, "alone")] {
                if found.starts.has(at) && all.covered.has(at) && !all.starts.has(at) {
                    count.blind.wrong += 1;
                    list.push(format!("{}\t{place:x}\t{how}\tWRONG", path.display()));
                }
            }
            at += 1;
        }
        for &at in &some.sites {
            let place = at as usize;
            if all.starts.has(place) {
                count.blind.right += 1;
            } else if all.covered.has(place) {
                count.blind.wrong += 1;
                let at = from + u64::from(at);
                list.push(format!("{}\t{at:x}\t{at:x}\tWRONG", path.display()));
            } else {
                count.blind.unknown += 1;
                let at = from + u64::from(at);
                list.push(format!("{}\t{at:x}\t{at:x}\tunknown", path.display()));
            }
        }
    }
    count.blind.settled += usize::from(left == 0);
}

#[test]
#[ignore = "needs a folder of ELF files in ELFO_CHECK_ELFS"]
fn every_patch_is_outside_the_data() {
    let folder = std::env::var_os("ELFO_CHECK_ELFS").expect("ELFO_CHECK_ELFS");
    let out = Mutex::new(
        std::env::var_os("ELFO_CHECK_LIST")
            .map(|p| std::io::BufWriter::new(std::fs::File::create(p).expect("list"))),
    );
    let mut files = Vec::new();
    files_in(Path::new(&folder), &mut files);
    let count = Mutex::new(Count::default());
    let start = std::time::Instant::now();
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let Ok(file) = std::fs::read(path) else {
                        continue;
                    };
                    let (mut one, mut list) = (Count::default(), Vec::new());
                    check(path, &file, &mut one, &mut list);
                    count.lock().expect("count").add(one);
                    if let Some(out) = out.lock().expect("list").as_mut() {
                        for line in list {
                            writeln!(out, "{line}").expect("list");
                        }
                    }
                }
            });
        }
    });
    let count = count.into_inner().expect("count");
    println!(
        "{} files, {} bytes of code, {} times 0F 05, {:?}",
        count.files,
        count.code,
        count.raw,
        start.elapsed()
    );
    println!(
        "patched: {} syscall, {} fs:, {} with those bytes inside; {} by int3; {} in functions, {} in no symbol, {} in objects",
        count.syscalls,
        count.fs,
        count.carriers,
        count.traps,
        count.in_functions,
        count.in_nothing,
        count.in_objects,
    );
    println!(
        "{} suspects on {} pages of {} files",
        count.suspects, count.suspect_pages, count.suspect_files
    );
    let blind = &count.blind;
    println!(
        "without tables: {} files, {} with no suspect; {} sites right, {} not known, {} wrong",
        blind.files, blind.settled, blind.right, blind.unknown, blind.wrong
    );
    assert!(count.files > 0);
    assert_eq!(count.in_objects, 0);
    assert_eq!(count.unseen, 0);
    assert_eq!(count.blind.wrong, 0);
}
