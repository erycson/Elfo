//! Reading the ELF64 header and the program headers (PT_LOAD segments).

pub mod layout;

pub const PT_LOAD: u32 = 1;
pub const PT_INTERP: u32 = 3;
pub const PT_PHDR: u32 = 6;
pub const PF_X: u32 = 1;
pub const PF_W: u32 = 2;
pub const PF_R: u32 = 4;

#[derive(Debug, Clone, Copy)]
pub struct Segment {
    pub offset: u64,
    pub vaddr: u64,
    pub filesz: u64,
    pub memsz: u64,
    pub flags: u32,
}

pub struct Elf {
    /// True for ET_DYN (PIE or ld.so): the loader picks the base.
    dynamic: bool,
    /// Interpreter path (PT_INTERP), without the trailing NUL.
    pub interp: Option<String>,
    /// Entry address relative to the image base.
    pub entry: u64,
    /// Virtual address of the program header table (goes into AT_PHDR).
    pub phdr_vaddr: u64,
    pub phnum: u64,
    pub segments: Vec<Segment>,
}

fn rd<const N: usize>(d: &[u8], o: u64) -> Result<[u8; N], String> {
    let o = o as usize;
    d.get(o..o + N)
        .map(|s| s.try_into().unwrap())
        .ok_or_else(|| format!("file truncated at position 0x{o:x}"))
}
fn u16at(d: &[u8], o: u64) -> Result<u16, String> {
    Ok(u16::from_le_bytes(rd(d, o)?))
}
fn u32at(d: &[u8], o: u64) -> Result<u32, String> {
    Ok(u32::from_le_bytes(rd(d, o)?))
}
fn u64at(d: &[u8], o: u64) -> Result<u64, String> {
    Ok(u64::from_le_bytes(rd(d, o)?))
}

impl Elf {
    pub fn is_dyn(&self) -> bool {
        self.dynamic
    }
}

/// Exclusive end of [offset, offset+len) if it fits in the file.
fn offset_of(d: &[u8], offset: u64, len: u64) -> Result<usize, String> {
    match offset.checked_add(len) {
        Some(e) if e <= d.len() as u64 => Ok(e as usize),
        _ => Err(format!(
            "field at 0x{offset:x} runs past the end of the file"
        )),
    }
}

/// Where the code of an ELF file is: the offsets of its executable sections, in order. An
/// executable segment may also hold the headers and the symbol tables (files linked without a
/// separate code segment), where bytes that look like a `syscall` are not one. `None`, for a file
/// that says nothing of its sections, is that all of it may be code. `read` fills the buffer with
/// the bytes at an offset.
pub fn code_ranges(read: impl Fn(u64, &mut [u8]) -> bool) -> Option<Vec<(u64, u64)>> {
    const SHT_NOBITS: u32 = 8;
    const SHF_ALLOC: u64 = 2;
    const SHF_EXECINSTR: u64 = 4;
    let mut head = [0u8; 64];
    if !read(0, &mut head) || !head.starts_with(b"\x7fELF\x02\x01") {
        return None;
    }
    let shoff = u64at(&head, 40).ok()?;
    let entry = u16at(&head, 58).ok()?;
    let count = u16at(&head, 60).ok()?;
    if shoff == 0 || entry != 64 || count == 0 {
        return None;
    }
    let mut table = vec![0u8; 64 * usize::from(count)];
    if !read(shoff, &mut table) {
        return None;
    }
    let mut ranges: Vec<(u64, u64)> = table
        .as_chunks::<64>()
        .0
        .iter()
        .filter_map(|s| {
            let flags = u64at(s, 8).ok()?;
            let code = SHF_ALLOC | SHF_EXECINSTR;
            (flags & code == code && u32at(s, 4).ok()? != SHT_NOBITS).then_some(())?;
            let at = u64at(s, 24).ok()?;
            Some((at, at.checked_add(u64at(s, 32).ok()?)?))
        })
        .collect();
    ranges.sort_unstable();
    // Sections that follow one another are scanned as one.
    ranges.dedup_by(|next, last| {
        let joined = next.0 <= last.1 + 64;
        if joined {
            last.1 = last.1.max(next.1);
        }
        joined
    });
    (!ranges.is_empty()).then_some(ranges)
}

/// The file offsets of the executable segments of an ELF file. `None`: not an ELF.
pub fn code_segments(read: impl Fn(u64, &mut [u8]) -> bool) -> Option<Vec<(u64, u64)>> {
    /// The most program headers taken from a file.
    const MOST_HEADERS: u16 = 256;
    let mut head = [0u8; 64];
    if !read(0, &mut head) || !head.starts_with(b"\x7fELF\x02\x01") {
        return None;
    }
    let count = u16at(&head, 56).ok()?.min(MOST_HEADERS);
    let mut table = vec![0u8; 56 * usize::from(count)];
    if u16at(&head, 54).ok()? != 56 || !read(u64at(&head, 32).ok()?, &mut table) {
        return None;
    }
    let segments = table.as_chunks::<56>().0.iter().filter_map(|p| {
        let code = u32at(p, 0).ok()? == PT_LOAD && u32at(p, 4).ok()? & PF_X != 0;
        let at = u64at(p, 8).ok()?;
        code.then_some((at, at.saturating_add(u64at(p, 32).ok()?)))
    });
    Some(segments.collect())
}

pub fn parse(d: &[u8]) -> Result<Elf, String> {
    parse_head(d, d.len() as u64)
}

/// The same from the first bytes of a file of `size` bytes: enough if the program headers and the
/// interpreter's path are in them.
pub fn parse_head(d: &[u8], size: u64) -> Result<Elf, String> {
    if d.len() < 64 || !d.starts_with(b"\x7fELF") {
        return Err("the file is not ELF".into());
    }
    if d[4] != 2 {
        return Err("only 64-bit ELF (ELFCLASS64) is supported".into());
    }
    if d[5] != 1 {
        return Err("only little-endian ELF is supported".into());
    }
    let e_type = u16at(d, 16)?;
    let machine = u16at(d, 18)?;
    if machine != 0x3e {
        return Err(format!(
            "architecture e_machine={machine:#x}: only x86-64 (0x3e) is supported"
        ));
    }
    if e_type != 2 && e_type != 3 {
        return Err(format!(
            "e_type={e_type}: only ET_EXEC (2) and ET_DYN (3) are supported"
        ));
    }
    let entry = u64at(d, 24)?;
    let phoff = u64at(d, 32)?;
    let phentsize = u16at(d, 54)?;
    let phnum = u16at(d, 56)? as u64;
    if phentsize != 56 {
        return Err(format!("e_phentsize={phentsize}, expected 56"));
    }

    let mut segments = Vec::new();
    let mut phdr_vaddr = None;
    let mut interp = None;
    for i in 0..phnum {
        let o = phoff + i * 56;
        let p_type = u32at(d, o)?;
        let flags = u32at(d, o + 4)?;
        let offset = u64at(d, o + 8)?;
        let vaddr = u64at(d, o + 16)?;
        let filesz = u64at(d, o + 32)?;
        let memsz = u64at(d, o + 40)?;
        match p_type {
            PT_LOAD => {
                if filesz > memsz {
                    return Err(format!("segment at 0x{vaddr:x}: filesz > memsz"));
                }
                if offset.checked_add(filesz).is_none_or(|e| e > size) {
                    return Err(format!(
                        "segment at 0x{vaddr:x} runs past the end of the file"
                    ));
                }
                segments.push(Segment {
                    offset,
                    vaddr,
                    filesz,
                    memsz,
                    flags,
                });
            }
            PT_PHDR => phdr_vaddr = Some(vaddr),
            PT_INTERP => {
                let end = offset_of(d, offset, filesz)?;
                let raw = &d[offset as usize..end];
                let nul = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
                interp = Some(String::from_utf8_lossy(&raw[..nul]).into_owned());
            }
            _ => {}
        }
    }
    if segments.is_empty() {
        return Err("no PT_LOAD segment".into());
    }
    let phdr_vaddr = match phdr_vaddr {
        Some(v) => v,
        None => segments
            .iter()
            .find(|s| phoff >= s.offset && phoff < s.offset + s.filesz)
            .map(|s| s.vaddr + (phoff - s.offset))
            .ok_or("program header table outside the PT_LOAD segments")?,
    };
    Ok(Elf {
        dynamic: e_type == 3,
        interp,
        entry,
        phdr_vaddr,
        phnum,
        segments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal ELF64 with one program header of type `p_type`.
    fn elf_with(e_type: u16, machine: u16, p_type: u32) -> Vec<u8> {
        let mut d = vec![0u8; 64 + 56];
        d[..4].copy_from_slice(b"ELF");
        d[4] = 2; // ELFCLASS64
        d[5] = 1; // little-endian
        d[16..18].copy_from_slice(&e_type.to_le_bytes());
        d[18..20].copy_from_slice(&machine.to_le_bytes());
        d[24..32].copy_from_slice(&0x40_1000u64.to_le_bytes()); // e_entry
        d[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
        d[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
        d[56..58].copy_from_slice(&1u16.to_le_bytes()); // e_phnum
        let ph = 64;
        d[ph..ph + 4].copy_from_slice(&p_type.to_le_bytes());
        d[ph + 4..ph + 8].copy_from_slice(&(PF_R | PF_X).to_le_bytes());
        d[ph + 8..ph + 16].copy_from_slice(&0u64.to_le_bytes()); // p_offset
        d[ph + 16..ph + 24].copy_from_slice(&0x40_0000u64.to_le_bytes()); // p_vaddr
        d[ph + 32..ph + 40].copy_from_slice(&120u64.to_le_bytes()); // p_filesz
        d[ph + 40..ph + 48].copy_from_slice(&120u64.to_le_bytes()); // p_memsz
        d
    }

    #[test]
    fn accepts_et_exec_x86_64_with_pt_load() {
        let elf = parse(&elf_with(2, 0x3e, PT_LOAD)).unwrap();
        assert_eq!(elf.entry, 0x40_1000);
        assert_eq!(elf.segments.len(), 1);
        assert_eq!(elf.segments[0].vaddr, 0x40_0000);
        assert_eq!(elf.phdr_vaddr, 0x40_0040);
    }

    #[test]
    fn rejects_non_x86_64_architecture() {
        let err = parse(&elf_with(2, 0xB7, PT_LOAD)).err().unwrap();
        assert!(err.contains("x86-64"), "{err}");
    }

    #[test]
    fn accepts_et_dyn_and_marks_it_dynamic() {
        let elf = parse(&elf_with(3, 0x3e, PT_LOAD)).unwrap();
        assert!(elf.is_dyn());
    }

    #[test]
    fn rejects_relocatable_type_without_useful_pt_load() {
        let err = parse(&elf_with(1, 0x3e, PT_LOAD)).err().unwrap();
        assert!(err.contains("e_type"), "{err}");
    }

    #[test]
    fn pt_interp_becomes_interpreter_path() {
        // Two entries: PT_LOAD (the header itself) and PT_INTERP pointing to "/lib/x".
        let mut d = elf_with(3, 0x3e, PT_LOAD);
        d[56..58].copy_from_slice(&2u16.to_le_bytes()); // e_phnum = 2
        d.resize(256, 0);
        d[200..207].copy_from_slice(b"/lib/x\0");
        let ph = 64 + 56;
        d[ph..ph + 4].copy_from_slice(&PT_INTERP.to_le_bytes());
        d[ph + 8..ph + 16].copy_from_slice(&200u64.to_le_bytes());
        d[ph + 32..ph + 40].copy_from_slice(&7u64.to_le_bytes());
        d[ph + 40..ph + 48].copy_from_slice(&7u64.to_le_bytes());
        let elf = parse(&d).unwrap();
        assert_eq!(elf.interp.as_deref(), Some("/lib/x"));
    }

    #[test]
    fn rejects_non_elf_file() {
        assert!(parse(b"MZ not elf at all, just some bytes padding padding padding padding padding padding padding").is_err());
    }

    #[test]
    fn rejects_segment_beyond_end_of_file() {
        let mut d = elf_with(2, 0x3e, PT_LOAD);
        d[64 + 8..64 + 16].copy_from_slice(&10_000u64.to_le_bytes()); // p_offset
        assert!(parse(&d).is_err());
    }
}

#[cfg(test)]
mod code_tests {
    #[test]
    fn code_is_where_the_executable_sections_are() {
        // A header and three sections: two of code that follow one another, one of data.
        let mut f = vec![0u8; 64 + 3 * 64];
        f[..6].copy_from_slice(b"\x7fELF\x02\x01");
        f[40] = 64;
        f[58] = 64;
        f[60] = 3;
        for (i, (flags, at, len)) in [(6, 0x1000u64, 0x20u64), (6, 0x1020, 0x100), (2, 0x200, 8)]
            .into_iter()
            .enumerate()
        {
            let s = 64 + 64 * i;
            f[s + 4] = 1;
            f[s + 8] = flags;
            f[s + 24..s + 32].copy_from_slice(&at.to_le_bytes());
            f[s + 32..s + 40].copy_from_slice(&len.to_le_bytes());
        }
        let read = |at: u64, out: &mut [u8]| {
            let at = at as usize;
            f.get(at..at + out.len())
                .map(|b| out.copy_from_slice(b))
                .is_some()
        };
        assert_eq!(super::code_ranges(read), Some(vec![(0x1000, 0x1120)]));
        assert_eq!(super::code_ranges(|_, _| false), None);
    }
}
