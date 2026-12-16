//! The DLLs of the desktop must load on first use (`build.rs`): loaded at start they are also in
//! every guest process, where IMM32 faults in the forked ones.

use std::convert::TryInto;

fn word(b: &[u8], at: usize) -> usize {
    u16::from_le_bytes(b[at..at + 2].try_into().unwrap()).into()
}

fn dword(b: &[u8], at: usize) -> usize {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize
}

/// The names in the import directory of a PE32+ file.
fn imports(b: &[u8]) -> Vec<String> {
    let pe = dword(b, 0x3c);
    let optional = pe + 24;
    let sections = optional + word(b, pe + 20);
    let offset = |rva: usize| {
        (0..word(b, pe + 6))
            .map(|i| sections + i * 40)
            .find_map(|s| {
                let (size, start, at) = (dword(b, s + 8), dword(b, s + 12), dword(b, s + 20));
                (rva >= start && rva < start + size).then(|| rva - start + at)
            })
            .expect("address in a section")
    };
    let mut entry = offset(dword(b, optional + 112 + 8));
    let mut names = Vec::new();
    while dword(b, entry + 12) != 0 {
        let at = offset(dword(b, entry + 12));
        let end = at + b[at..].iter().position(|&c| c == 0).unwrap();
        names.push(String::from_utf8_lossy(&b[at..end]).to_lowercase());
        entry += 20;
    }
    names
}

#[test]
fn the_desktop_libraries_are_not_loaded_at_start() {
    let exe = std::fs::read(env!("CARGO_BIN_EXE_elfo")).expect("the loader");
    let at_start = imports(&exe);
    assert!(at_start.contains(&"ntdll.dll".to_string()), "{at_start:?}");
    for dll in ["user32", "gdi32", "imm32", "ole32", "combase"] {
        let name = format!("{dll}.dll");
        assert!(!at_start.contains(&name), "{name}: {at_start:?}");
    }
}
