//! What the rewriter would do to every ELF file of a folder, held against what the files say of
//! themselves:
//!
//! `ELFO_CHECK_ELFS=folder cargo test --release --bin elfo -- --ignored --nocapture every_patch`
//!
//! `ELFO_CHECK_LIST` names a file to get each patch: ELF file, first and last byte, and whether
//! it is in a function, in no symbol or, which fails the test, in an object.

use super::*;
use std::io::Write as _;
use std::path::{Path, PathBuf};

#[derive(Default)]
struct Count {
    files: usize,
    code: u64,
    raw: usize,
    syscalls: usize,
    traps: usize,
    fs: usize,
    in_functions: usize,
    in_nothing: usize,
    in_objects: usize,
    suspects: usize,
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

fn check(path: &Path, file: &[u8], count: &mut Count, list: &mut dyn FnMut(String)) {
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
    for (from, to) in ranges {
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
            .map(|i| (i.ip(), i.next_ip(), i.code(), true)))
        .chain(s.tramps.iter().map(|t| (t.ip, t.ret, t.sys.code(), false)));
        for (a, b, code, trap) in patches {
            count.syscalls += usize::from(code == Code::Syscall);
            count.traps += usize::from(trap);
            count.fs += usize::from(code != Code::Syscall);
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
            list(format!("{}\t{a:x}\t{:x}\t{what}", path.display(), b - 1));
        }
        count.code += to - from;
        count.suspects += s.suspects.len();
        let mut at = 0;
        while let Some(next) = reach::syscall_bytes(&code[at..]) {
            count.raw += 1;
            at += next + 1;
        }
    }
}

#[test]
#[ignore = "needs a folder of ELF files in ELFO_CHECK_ELFS"]
fn every_patch_is_outside_the_data() {
    let folder = std::env::var_os("ELFO_CHECK_ELFS").expect("ELFO_CHECK_ELFS");
    let mut out = std::env::var_os("ELFO_CHECK_LIST")
        .map(|p| std::io::BufWriter::new(std::fs::File::create(p).expect("list")));
    let mut list = |line: String| {
        if let Some(out) = &mut out {
            writeln!(out, "{line}").expect("list");
        }
    };
    let mut files = Vec::new();
    files_in(Path::new(&folder), &mut files);
    let mut count = Count::default();
    let start = std::time::Instant::now();
    for path in files {
        if let Ok(file) = std::fs::read(&path) {
            check(&path, &file, &mut count, &mut list);
        }
    }
    let Count {
        files, code, raw, ..
    } = count;
    println!(
        "{files} files, {code} bytes of code, {raw} times 0F 05, {:?}",
        start.elapsed()
    );
    println!(
        "patched: {} syscall, {} fs:, of them {} by int3; {} in functions, {} in no symbol, {} in objects; {} suspects",
        count.syscalls,
        count.fs,
        count.traps,
        count.in_functions,
        count.in_nothing,
        count.in_objects,
        count.suspects
    );
    assert!(files > 0);
    assert_eq!(count.in_objects, 0);
}
