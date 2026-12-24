//! What an ELF file says about the code in its executable sections, beyond where they are: where
//! functions start and end (the unwind table, the symbols, Go's own table) and which parts are
//! named as data. The rewriter patches nothing that does not follow from it.

use super::{PF_X, PT_LOAD, u16at, u32at, u64at};
use std::collections::HashMap;

/// Most of anything (entries, bytes of a table) taken from a file.
const MOST: usize = 1 << 28;

const PT_DYNAMIC: u32 = 2;
const PT_GNU_EH_FRAME: u32 = 0x6474_e550;
const SHT_SYMTAB: u32 = 2;
const SHT_DYNSYM: u32 = 11;
const STT_OBJECT: u8 = 1;
const STT_FUNC: u8 = 2;
const STT_GNU_IFUNC: u8 = 10;

/// See the module. Everything is in offsets into the file.
#[derive(Default)]
pub struct Layout {
    /// The segments loaded: address, offset and size in the file.
    pub loaded: Vec<(u64, u64, u64)>,
    /// What the unwind table covers, sorted: each entry is one function, or a part of one.
    pub functions: Vec<(u64, u64)>,
    /// Other places where an instruction starts, sorted: the entry point, functions with a symbol.
    pub entries: Vec<u64>,
    /// Symbols of data, sorted.
    pub objects: Vec<(u64, u64)>,
}

impl Layout {
    /// The address of what is at `offset` of the file.
    pub fn address(&self, offset: u64) -> Option<u64> {
        let part = |&&(_, at, len): &&(u64, u64, u64)| offset.wrapping_sub(at) < len;
        let &(address, at, _) = self.loaded.iter().find(part)?;
        Some(address + (offset - at))
    }

    /// Where in the file the `len` bytes at `address` are.
    pub fn offset(&self, address: u64, len: u64) -> Option<u64> {
        let part = |&&(from, _, size): &&(u64, u64, u64)| {
            let skip = address.wrapping_sub(from);
            skip < size && len <= size - skip
        };
        let &(from, at, _) = self.loaded.iter().find(part)?;
        Some(at + (address - from))
    }
}

/// A program header: type, flags, offset, address, size in the file.
#[derive(Clone, Copy)]
struct Header {
    kind: u32,
    flags: u32,
    at: u64,
    address: u64,
    len: u64,
}

struct Section {
    name: u32,
    kind: u32,
    address: u64,
    at: u64,
    len: u64,
}

struct File<R> {
    read: R,
    headers: Vec<Header>,
}

impl<R: Fn(u64, &mut [u8]) -> bool> File<R> {
    fn bytes(&self, at: u64, len: u64) -> Option<Vec<u8>> {
        let len = usize::try_from(len).ok().filter(|&n| n <= MOST)?;
        let mut out = vec![0; len];
        (self.read)(at, &mut out).then_some(out)
    }

    fn loaded(&self) -> impl Iterator<Item = &Header> {
        self.headers.iter().filter(|h| h.kind == PT_LOAD)
    }

    /// The offset of `address`, and how many bytes of its segment follow it in the file.
    fn offset(&self, address: u64) -> Option<(u64, u64)> {
        self.loaded()
            .find(|h| address.wrapping_sub(h.address) < h.len)
            .map(|h| {
                let skip = address - h.address;
                (h.at + skip, h.len - skip)
            })
    }

    /// The offset of `address`, if it is in an executable segment.
    fn code_offset(&self, address: u64) -> Option<u64> {
        self.loaded()
            .filter(|h| h.flags & PF_X != 0)
            .find(|h| address.wrapping_sub(h.address) < h.len)
            .map(|h| h.at + (address - h.address))
    }
}

/// Reads the layout. `None`: not an ELF file. What a file lacks, or has in a form not known, is
/// left empty.
pub fn layout(read: impl Fn(u64, &mut [u8]) -> bool) -> Option<Layout> {
    let mut head = [0u8; 64];
    if !read(0, &mut head) || !head.starts_with(b"\x7fELF\x02\x01") {
        return None;
    }
    let mut file = File {
        read,
        headers: Vec::new(),
    };
    if u16at(&head, 54).ok()? != 56 {
        return None;
    }
    let table = file.bytes(
        u64at(&head, 32).ok()?,
        56 * u64::from(u16at(&head, 56).ok()?),
    )?;
    file.headers = table
        .as_chunks::<56>()
        .0
        .iter()
        .filter_map(|p| {
            Some(Header {
                kind: u32at(p, 0).ok()?,
                flags: u32at(p, 4).ok()?,
                at: u64at(p, 8).ok()?,
                address: u64at(p, 16).ok()?,
                len: u64at(p, 32).ok()?,
            })
        })
        .collect();
    let mut out = Layout {
        loaded: file.loaded().map(|h| (h.address, h.at, h.len)).collect(),
        ..Layout::default()
    };
    out.entries.extend(file.code_offset(u64at(&head, 24).ok()?));
    let sections = sections(&file, &head).unwrap_or_default();
    unwind(&file, &sections, &mut out);
    let mut symbols = false;
    for s in &sections {
        if matches!(s.kind, SHT_SYMTAB | SHT_DYNSYM)
            && let Some(table) = file.bytes(s.at, s.len)
        {
            symbols |= s.kind == SHT_DYNSYM;
            take_symbols(&file, &table, &mut out);
        }
    }
    dynamic(&file, !symbols, &mut out);
    go(&file, u64at(&head, 24).ok()?, &sections, &mut out);
    out.functions.sort_unstable();
    out.functions.dedup();
    out.entries.sort_unstable();
    out.entries.dedup();
    out.objects.sort_unstable();
    out.objects.dedup();
    Some(out)
}

fn sections<R: Fn(u64, &mut [u8]) -> bool>(file: &File<R>, head: &[u8]) -> Option<Vec<Section>> {
    let (at, count) = (u64at(head, 40).ok()?, u16at(head, 60).ok()?);
    if at == 0 || u16at(head, 58).ok()? != 64 {
        return None;
    }
    let table = file.bytes(at, 64 * u64::from(count))?;
    let all = table.as_chunks::<64>().0.iter().filter_map(|s| {
        Some(Section {
            name: u32at(s, 0).ok()?,
            kind: u32at(s, 4).ok()?,
            address: u64at(s, 16).ok()?,
            at: u64at(s, 24).ok()?,
            len: u64at(s, 32).ok()?,
        })
    });
    Some(all.collect())
}

fn take_symbols<R: Fn(u64, &mut [u8]) -> bool>(file: &File<R>, table: &[u8], out: &mut Layout) {
    for s in table.as_chunks::<24>().0 {
        let (kind, section) = (s[4] & 15, u16::from_le_bytes([s[6], s[7]]));
        if section == 0 || !matches!(kind, STT_OBJECT | STT_FUNC | STT_GNU_IFUNC) {
            continue;
        }
        let word = |at: usize| u64::from_le_bytes(s[at..at + 8].try_into().expect("8 bytes"));
        let Some(at) = file.code_offset(word(8)) else {
            continue;
        };
        match kind {
            STT_OBJECT => out.objects.push((at, at.saturating_add(word(16)))),
            _ => out.entries.push(at),
        }
    }
}

/// What the dynamic section names: the functions run at the start and at the end, and the symbols
/// of a file without sections (`names`).
fn dynamic<R: Fn(u64, &mut [u8]) -> bool>(
    file: &File<R>,
    names: bool,
    out: &mut Layout,
) -> Option<()> {
    const DT_HASH: u64 = 4;
    const DT_STRTAB: u64 = 5;
    const DT_SYMTAB: u64 = 6;
    const DT_INIT: u64 = 12;
    const DT_FINI: u64 = 13;
    let header = file.headers.iter().find(|h| h.kind == PT_DYNAMIC)?;
    let table = file.bytes(header.at, header.len)?;
    let entries: HashMap<u64, u64> = table
        .as_chunks::<16>()
        .0
        .iter()
        .map(|e| {
            let word = |at: usize| u64::from_le_bytes(e[at..at + 8].try_into().expect("8 bytes"));
            (word(0), word(8))
        })
        .take_while(|e| e.0 != 0)
        .collect();
    for tag in [DT_INIT, DT_FINI] {
        let at = entries.get(&tag).and_then(|&a| file.code_offset(a));
        out.entries.extend(at);
    }
    if !names {
        return Some(());
    }
    // The table of symbols says nothing of its size: `DT_HASH` does, and linkers put the names
    // right after it.
    let &symbols = entries.get(&DT_SYMTAB)?;
    let hash = entries.get(&DT_HASH).and_then(|&h| {
        let count = file.bytes(file.offset(h)?.0 + 4, 4)?;
        Some(24 * u64::from(u32at(&count, 0).ok()?))
    });
    let len = hash.or_else(|| entries.get(&DT_STRTAB)?.checked_sub(symbols))?;
    let (at, rest) = file.offset(symbols)?;
    let table = file.bytes(at, len.min(rest))?;
    take_symbols(file, &table, out);
    Some(())
}

/// The entries of `.eh_frame`.
fn unwind<R: Fn(u64, &mut [u8]) -> bool>(
    file: &File<R>,
    sections: &[Section],
    out: &mut Layout,
) -> Option<()> {
    let (address, at, len) = eh_frame(file, sections)?;
    let table = file.bytes(at, len)?;
    // By offset: how the entries write addresses, and whether they are of signal frames.
    let mut shared: HashMap<usize, Option<(u8, bool)>> = HashMap::new();
    let mut next = 0;
    while let Ok(size) = u32at(&table, next as u64) {
        let body = next + 4;
        // 0 ends the table; the 64-bit form is not written for x86-64.
        if size == 0 || size == u32::MAX {
            break;
        }
        next = body + size as usize;
        let Some(entry) = table.get(body..next) else {
            break;
        };
        let Ok(back) = u32at(entry, 0) else { break };
        let Some(common) = (back != 0)
            .then(|| body.checked_sub(back as usize))
            .flatten()
        else {
            continue;
        };
        let Some((encoding, signal)) = *shared
            .entry(common)
            .or_insert_with(|| common_entry(&table, common))
        else {
            continue;
        };
        let place = address + body as u64 + 4;
        let Some((start, used)) = pointer(entry.get(4..)?, encoding, place) else {
            continue;
        };
        let Some((size, _)) = pointer(entry.get(4 + used..)?, encoding & 0x0f, 0) else {
            continue;
        };
        let Some(from) = file.code_offset(start).filter(|_| size != 0) else {
            continue;
        };
        if signal {
            // The entry of a signal return starts one byte before its code, so that the return
            // address less one is in it: only the code itself says where that is.
            for skip in 0..2 {
                let mut code = [0; RESTORE.len()];
                if (file.read)(from + skip, &mut code) && code == RESTORE {
                    out.entries.push(from + skip);
                }
            }
        } else {
            out.functions.push((from, from.saturating_add(size)));
        }
    }
    Some(())
}

/// `mov rax, 15; syscall`: how glibc returns from a signal handler.
const RESTORE: [u8; 9] = [0x48, 0xC7, 0xC0, 15, 0, 0, 0, 0x0F, 0x05];

/// Address, offset and size of `.eh_frame`, from the header the unwinder uses or by its name.
fn eh_frame<R: Fn(u64, &mut [u8]) -> bool>(
    file: &File<R>,
    sections: &[Section],
) -> Option<(u64, u64, u64)> {
    let from_header = || {
        let h = file.headers.iter().find(|h| h.kind == PT_GNU_EH_FRAME)?;
        let head = file.bytes(h.at, 12)?;
        let (address, _) = pointer(&head[4..], *head.get(1)?, h.address + 4)?;
        let (at, len) = file.offset(address)?;
        (head[0] == 1).then_some((address, at, len))
    };
    let named = || {
        let s = sections
            .iter()
            .find(|s| name(file, sections, s) == ".eh_frame")?;
        Some((s.address, s.at, s.len))
    };
    from_header().or_else(named)
}

/// The name of a section: in the table of names, which is the one that holds its own name.
fn name<R: Fn(u64, &mut [u8]) -> bool>(
    file: &File<R>,
    sections: &[Section],
    section: &Section,
) -> String {
    const SHT_STRTAB: u32 = 3;
    let word = |s: &Section, at: u32| {
        let mut text = [0u8; 12];
        let len = s.len.saturating_sub(at.into()).min(12) as usize;
        (len > 0 && (file.read)(s.at + u64::from(at), &mut text[..len])).then_some(())?;
        let end = text.iter().position(|&b| b == 0).unwrap_or(12);
        Some(String::from_utf8_lossy(&text[..end]).into_owned())
    };
    sections
        .iter()
        .filter(|s| s.kind == SHT_STRTAB)
        .find(|s| word(s, s.name).as_deref() == Some(".shstrtab"))
        .and_then(|names| word(names, section.name))
        .unwrap_or_default()
}

/// How the entries of the common entry at `at` write addresses, and whether they are of signal
/// frames.
fn common_entry(table: &[u8], at: usize) -> Option<(u8, bool)> {
    let size = u32at(table, at as u64).ok()? as usize;
    let entry = table.get(at + 4..at.checked_add(4 + size)?)?;
    let version = *entry.get(4)?;
    let mut rest = entry.get(5..)?;
    let end = rest.iter().position(|&b| b == 0)?;
    let augmentation = &rest[..end];
    rest = &rest[end + 1..];
    leb(&mut rest)?;
    leb(&mut rest)?;
    if version == 1 {
        rest = rest.get(1..)?;
    } else {
        leb(&mut rest)?;
    }
    let (mut encoding, mut signal) = (0, false);
    if let [b'z', letters @ ..] = augmentation {
        leb(&mut rest)?;
        for letter in letters {
            match letter {
                b'R' => {
                    encoding = *rest.first()?;
                    rest = &rest[1..];
                }
                b'L' => rest = rest.get(1..)?,
                b'P' => {
                    let (_, used) = pointer(rest.get(1..)?, *rest.first()?, 0)?;
                    rest = &rest[1 + used..];
                }
                b'S' => signal = true,
                _ => return None,
            }
        }
    }
    Some((encoding, signal))
}

fn leb(rest: &mut &[u8]) -> Option<()> {
    let end = rest.iter().position(|b| b & 0x80 == 0)?;
    *rest = &rest[end + 1..];
    Some(())
}

/// An address written as `encoding` says at `place`, and its size.
fn pointer(bytes: &[u8], encoding: u8, place: u64) -> Option<(u64, usize)> {
    let (value, used) = match encoding & 0x0f {
        0x00 | 0x04 | 0x0c => (u64::from_le_bytes(*bytes.first_chunk()?), 8),
        0x02 => (u16::from_le_bytes(*bytes.first_chunk()?).into(), 2),
        0x03 => (u32::from_le_bytes(*bytes.first_chunk()?).into(), 4),
        0x0a => (i16::from_le_bytes(*bytes.first_chunk()?) as u64, 2),
        0x0b => (i32::from_le_bytes(*bytes.first_chunk()?) as u64, 4),
        _ => return None,
    };
    match encoding & 0xf0 {
        0x00 => Some((value, used)),
        0x10 => Some((value.wrapping_add(place), used)),
        // Relative to something else, or through a pointer.
        _ => None,
    }
}

/// Go writes no unwind table, but one of its own with every function (`.gopclntab`). The layout is
/// that of Go 1.18 and later.
fn go<R: Fn(u64, &mut [u8]) -> bool>(
    file: &File<R>,
    entry: u64,
    sections: &[Section],
    out: &mut Layout,
) -> Option<()> {
    const MAGICS: [u32; 2] = [0xFFFF_FFF0, 0xFFFF_FFF1];
    let named = |n: &str| sections.iter().find(|s| name(file, sections, s) == n);
    let section = named(".gopclntab")?;
    let head = file.bytes(section.at, 72)?;
    // After the magic: two zeros, the alignment of code and the size of a pointer.
    if !MAGICS.contains(&u32at(&head, 0).ok()?) || head[4..8] != [0, 0, 1, 8] {
        return None;
    }
    let (count, text) = (u64at(&head, 8).ok()?, u64at(&head, 24).ok()?);
    let functions = u64at(&head, 64).ok()?;
    // Since Go 1.26 the table does not say where the code starts.
    let text = if text == 0 {
        named(".text")?.address
    } else {
        text
    };
    let pairs = count.checked_mul(8)?.checked_add(4)?;
    let table = file.bytes(section.at.checked_add(functions)?, pairs)?;
    let starts: Vec<u64> = (0..=count)
        .map(|k| Some(text + u64::from(u32at(&table, 8 * k).ok()?)))
        .collect::<Option<_>>()?;
    // A table read wrong would name places that are not functions.
    if !starts.is_sorted() || starts.binary_search(&entry).is_err() {
        return None;
    }
    let found: Option<Vec<(u64, u64)>> = starts
        .windows(2)
        .filter(|w| w[0] < w[1])
        .map(|w| Some((file.code_offset(w[0])?, file.code_offset(w[1] - 1)? + 1)))
        .collect();
    out.functions.extend(found?);
    Some(())
}
