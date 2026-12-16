//! For tests: the data `hid.dll` reads a device by ("HidP KDR", as hidapi documents it), made
//! from a report descriptor, so the functions of the system run on devices that are not there.

/// A main item of the descriptor, as one capability.
struct Cap {
    kind: usize,
    page: u16,
    id: u8,
    bit: usize,
    size: u16,
    count: u16,
    flags: u32,
    collection: u16,
    first: u16,
    last: u16,
    min: i32,
    max: i32,
    unit: u32,
    exponent: u32,
    more: bool,
}

struct Node {
    usage: u16,
    page: u16,
    parent: u16,
    kind: u32,
}

#[derive(Clone, Copy, Default)]
struct Global {
    page: u16,
    id: u8,
    size: u16,
    count: u16,
    min: i32,
    max: i32,
    unit: u32,
    exponent: u32,
}

/// The preparsed data of a descriptor, 8-byte aligned. Input, output and feature reports.
pub fn preparsed(descriptor: &[u8]) -> Vec<u64> {
    let mut global = Global::default();
    let mut usages: Vec<u16> = Vec::new();
    let mut range: (Option<u16>, Option<u16>) = (None, None);
    let mut nodes: Vec<Node> = Vec::new();
    let mut open: Vec<u16> = Vec::new();
    let mut caps: Vec<Cap> = Vec::new();
    // Bits used in each report: (kind, id).
    let mut used = std::collections::BTreeMap::<(usize, u8), usize>::new();
    let mut top = (0u16, 0u16);
    let mut at = 0;
    while at < descriptor.len() {
        let prefix = descriptor[at];
        let size = [0, 1, 2, 4][usize::from(prefix & 3)];
        let data = &descriptor[at + 1..at + 1 + size];
        at += 1 + size;
        let value = data.iter().rev().fold(0u32, |v, &b| v << 8 | u32::from(b));
        let signed = match size {
            1 => i32::from(value as u8 as i8),
            2 => i32::from(value as u16 as i16),
            _ => value as i32,
        };
        match prefix & 0xfc {
            0x04 => global.page = value as u16,
            0x14 => global.min = signed,
            0x24 => global.max = signed,
            0x54 => global.exponent = value,
            0x64 => global.unit = value,
            0x74 => global.size = value as u16,
            0x84 => global.id = value as u8,
            0x94 => global.count = value as u16,
            0x08 => usages.push(value as u16),
            0x18 => range.0 = Some(value as u16),
            0x28 => range.1 = Some(value as u16),
            0xa0 => {
                let usage = usages.first().copied().unwrap_or(0);
                if nodes.is_empty() {
                    top = (usage, global.page);
                }
                nodes.push(Node {
                    usage,
                    page: global.page,
                    parent: open.last().copied().unwrap_or(0),
                    kind: value,
                });
                open.push(nodes.len() as u16 - 1);
                usages.clear();
            }
            0xc0 => {
                open.pop();
            }
            item @ (0x80 | 0x90 | 0xb0) => {
                let kind = match item {
                    0x80 => 0,
                    0x90 => 1,
                    _ => 2,
                };
                let used = used.entry((kind, global.id)).or_default();
                let start = *used;
                *used += usize::from(global.size) * usize::from(global.count);
                let constant = value & 1 != 0;
                let variable = value & 2 != 0;
                // Runs of consecutive usages, each with how many fields it takes.
                let mut runs: Vec<(u16, u16)> = Vec::new();
                if let (Some(first), Some(last)) = range {
                    runs.push((first, last));
                }
                for &u in &usages {
                    match runs.last_mut() {
                        Some(run) if !variable && run.1 + 1 == u => run.1 = u,
                        _ => runs.push((u, u)),
                    }
                }
                let cap = |first, last, bit, count| Cap {
                    kind,
                    page: global.page,
                    id: global.id,
                    bit,
                    size: global.size,
                    count,
                    flags: value,
                    collection: open.last().copied().unwrap_or(0),
                    first,
                    last,
                    min: global.min,
                    max: global.max,
                    unit: global.unit,
                    exponent: global.exponent,
                    more: false,
                };
                if constant {
                } else if variable {
                    let mut field = 0;
                    for (n, &(first, last)) in runs.iter().enumerate() {
                        let count = if n + 1 == runs.len() {
                            global.count - field
                        } else {
                            last - first + 1
                        };
                        let bit = start + usize::from(field) * usize::from(global.size);
                        caps.push(cap(first, last, bit, count));
                        field += count;
                    }
                } else {
                    // An array: every run of selectors shares its fields.
                    // All but the last say that more of them follow.
                    for (n, &(first, last)) in runs.iter().enumerate() {
                        let mut selector = cap(first, last, start, global.count);
                        selector.more = n + 1 < runs.len();
                        caps.push(selector);
                    }
                }
                usages.clear();
                range = (None, None);
            }
            _ => {}
        }
        if matches!(prefix & 0x0c, 0x00) {
            usages.clear();
            range = (None, None);
        }
    }

    let mut out: Vec<u8> = b"HidP KDR".to_vec();
    let word = |out: &mut Vec<u8>, v: u16| out.extend(v.to_le_bytes());
    let long = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    for v in [top.0, top.1, 0, 0] {
        word(&mut out, v);
    }
    // Where the capabilities of each kind of report are, and how long its reports are.
    let mut first = 0;
    for kind in 0..3 {
        let n = caps.iter().filter(|c| c.kind == kind).count() as u16;
        let bytes = used
            .iter()
            .filter(|u| u.0.0 == kind)
            .map(|u| u.1.div_ceil(8) as u16 + 1)
            .max()
            .unwrap_or(0);
        for v in [first, n, first + n, bytes] {
            word(&mut out, v);
        }
        first += n;
    }
    word(&mut out, first * 104);
    word(&mut out, nodes.len() as u16);
    for kind in 0..3 {
        let mut index = 0;
        for c in caps.iter().filter(|c| c.kind == kind) {
            let array = c.flags & 2 == 0;
            let button = array || c.size == 1;
            let ranged = c.first != c.last;
            let node = &nodes[usize::from(c.collection)];
            word(&mut out, c.page);
            out.push(c.id);
            out.push((c.bit % 8) as u8);
            word(&mut out, c.size);
            word(&mut out, c.count);
            word(&mut out, (c.bit / 8) as u16 + 1);
            word(&mut out, c.size * c.count);
            long(&mut out, c.flags);
            word(
                &mut out,
                (c.bit + usize::from(c.size * c.count)).div_ceil(8) as u16 + 1,
            );
            word(&mut out, c.collection);
            word(&mut out, node.page);
            word(&mut out, node.usage);
            // More of the array, button, absolute and range.
            out.push(u8::from(c.more) | u8::from(button) << 2 | 1 << 3 | u8::from(ranged) << 4);
            out.extend([0; 3 + 32]);
            let indices = c.last - c.first + 1;
            if ranged {
                for v in [c.first, c.last, 0, 0, 0, 0, index, index + indices - 1] {
                    word(&mut out, v);
                }
            } else {
                for v in [c.first, 0, 0, 0, 0, 0, index, 0] {
                    word(&mut out, v);
                }
            }
            index += indices;
            if button {
                long(&mut out, c.min as u32);
                long(&mut out, c.max as u32);
                out.extend([0; 12]);
            } else {
                out.extend([0; 4]);
                for v in [c.min, c.max, c.min, c.max] {
                    long(&mut out, v as u32);
                }
            }
            long(&mut out, c.unit);
            long(&mut out, c.exponent);
        }
    }
    for (n, node) in nodes.iter().enumerate() {
        let children: Vec<u16> = (1..nodes.len() as u16)
            .filter(|&c| usize::from(nodes[usize::from(c)].parent) == n && usize::from(c) != n)
            .collect();
        let next = (n as u16 + 1..nodes.len() as u16)
            .find(|&c| n > 0 && nodes[usize::from(c)].parent == node.parent)
            .unwrap_or(0);
        for v in [
            node.usage,
            node.page,
            node.parent,
            children.len() as u16,
            next,
            children.first().copied().unwrap_or(0),
        ] {
            word(&mut out, v);
        }
        long(&mut out, node.kind);
    }
    out.resize(out.len().next_multiple_of(8), 0);
    out.as_chunks::<8>()
        .0
        .iter()
        .map(|c| u64::from_le_bytes(*c))
        .collect()
}
