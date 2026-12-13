//! Tar archives (ustar, with the pax and GNU long-name headers): the format of the layers
//! of an OCI image and of the container that holds them.

/// A tar entry.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Item {
    pub path: String,
    /// Type: `b'0'` file, `b'5'` directory, `b'2'` symbolic link, `b'1'` hardlink...
    pub kind: u8,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    /// Link target (symbolic or hardlink).
    pub target: String,
    pub data: Vec<u8>,
}

pub const FILE: u8 = b'0';
pub const HARDLINK: u8 = b'1';
pub const LINK: u8 = b'2';
pub const DIR: u8 = b'5';

fn text_of(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// A uid or gid field. `docker save` writes zero as an all-NUL field, which is not octal.
fn owner(field: &[u8], read: impl FnOnce() -> std::io::Result<u64>) -> Result<u32, String> {
    if field.iter().all(|&c| c == 0 || c == b' ') {
        return Ok(0);
    }
    Ok(read().map_err(|e| format!("tar: {e}"))? as u32)
}

/// Reads all entries of a tar (ustar, pax and GNU long names).
pub fn read(b: &[u8]) -> Result<Vec<Item>, String> {
    let filled = |(mut item, data): (Item, Data)| {
        item.data = match data {
            Data::At(r) => b[r].to_vec(),
            Data::Own(v) => v,
        };
        item
    };
    Ok(entries(b)?.into_iter().map(filled).collect())
}

/// Where the content of an entry is: in the tar itself, or rebuilt (GNU sparse files).
pub enum Data {
    At(std::ops::Range<usize>),
    Own(Vec<u8>),
}

/// The entries of a tar without copying their content (`Item::data` comes empty).
pub fn entries(b: &[u8]) -> Result<Vec<(Item, Data)>, String> {
    let mut items = Vec::new();
    let mut file = ::tar::Archive::new(std::io::Cursor::new(b));
    for e in file.entries_with_seek().map_err(|e| format!("tar: {e}"))? {
        let mut e = e.map_err(|e| format!("tar: {e}"))?;
        let h = e.header();
        let kind = h.entry_type().as_byte();
        // A global header names no file (the unpacked image uses them as padding).
        if kind == b'g' {
            continue;
        }
        let mut item = Item {
            path: text_of(&e.path_bytes()),
            kind: if kind == 0 { FILE } else { kind },
            mode: h.mode().map_err(|e| format!("tar: {e}"))?,
            uid: owner(&h.as_old().uid, || h.uid())?,
            gid: owner(&h.as_old().gid, || h.gid())?,
            target: e.link_name_bytes().map(|a| text_of(&a)).unwrap_or_default(),
            data: Vec::new(),
        };
        // uid and gid too large for octal come in the pax header.
        if let Some(ext) = e.pax_extensions().map_err(|e| format!("tar: {e}"))? {
            for x in ext.flatten() {
                let v = x.value().ok().and_then(|v| v.parse::<u32>().ok());
                match (x.key().unwrap_or(""), v) {
                    ("uid", Some(v)) => item.uid = v,
                    ("gid", Some(v)) => item.gid = v,
                    _ => {}
                }
            }
        }
        let at = usize::try_from(e.raw_file_position()).map_err(|e| format!("tar: {e}"))?;
        let end = usize::try_from(e.size())
            .ok()
            .and_then(|n| at.checked_add(n));
        let data = match end.filter(|&end| end <= b.len()) {
            Some(end) if kind != b'S' => Data::At(at..end),
            _ => {
                let mut v = Vec::new();
                std::io::Read::read_to_end(&mut e, &mut v).map_err(|e| format!("tar: {e}"))?;
                Data::Own(v)
            }
        };
        items.push((item, data));
    }
    Ok(items)
}

/// Builds a tar in memory. The modification time is always zero: the same entry yields the
/// same bytes (and the same digest).
pub struct Writer(::tar::Builder<Vec<u8>>);

impl Default for Writer {
    fn default() -> Self {
        let mut b = ::tar::Builder::new(Vec::new());
        b.mode(::tar::HeaderMode::Deterministic);
        Writer(b)
    }
}

impl Writer {
    pub fn write(&mut self, i: &Item) {
        let mut h = ::tar::Header::new_ustar();
        h.set_entry_type(::tar::EntryType::new(i.kind));
        h.set_mode(i.mode & 0o7777);
        h.set_mtime(0);
        let big = |v: u32| v > 0o777_7777;
        if big(i.uid) || big(i.gid) {
            let mut ext = Vec::new();
            if big(i.uid) {
                ext.push(("uid", i.uid.to_string()));
            }
            if big(i.gid) {
                ext.push(("gid", i.gid.to_string()));
            }
            self.0
                .append_pax_extensions(ext.iter().map(|(k, v)| (*k, v.as_bytes())))
                .expect("write to memory");
        }
        h.set_uid(u64::from(i.uid.min(0o777_7777)));
        h.set_gid(u64::from(i.gid.min(0o777_7777)));
        h.set_size(if i.kind == FILE {
            i.data.len() as u64
        } else {
            0
        });
        // A backslash is part of a name in Linux, but the archive library takes it for a
        // separator on Windows: such names go as they are, in the pax header.
        if i.path.contains('\\') || i.target.contains('\\') {
            return self.write_verbatim(h, i);
        }
        match i.kind {
            LINK | HARDLINK => self.0.append_link(&mut h, &i.path, &i.target),
            FILE => self.0.append_data(&mut h, &i.path, i.data.as_slice()),
            _ => self.0.append_data(&mut h, &i.path, std::io::empty()),
        }
        .expect("write to memory");
    }

    fn write_verbatim(&mut self, mut h: ::tar::Header, i: &Item) {
        let link = matches!(i.kind, LINK | HARDLINK);
        let mut ext = vec![("path", i.path.as_bytes())];
        if link {
            ext.push(("linkpath", i.target.as_bytes()));
        }
        self.0.append_pax_extensions(ext).expect("write to memory");
        // The names in the header are only for readers that ignore pax.
        let short = |field: &mut [u8], s: &str| {
            for (to, from) in field.iter_mut().zip(s.replace('\\', "_").bytes()) {
                *to = from;
            }
        };
        short(&mut h.as_old_mut().name, &i.path);
        if link {
            short(&mut h.as_old_mut().linkname, &i.target);
        }
        h.set_cksum();
        let data: &[u8] = if i.kind == FILE { &i.data } else { &[] };
        self.0.append(&h, data).expect("write to memory");
    }

    /// End of archive: two zeroed blocks.
    pub fn close(self) -> Vec<u8> {
        self.0.into_inner().expect("write to memory")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(path: &str, kind: u8, mode: u32, data: &[u8], target: &str) -> Item {
        Item {
            path: path.into(),
            kind,
            mode,
            uid: 1000,
            gid: 100,
            target: target.into(),
            data: data.to_vec(),
        }
    }

    fn mount(items: &[Item]) -> Vec<u8> {
        let mut e = Writer::default();
        for i in items {
            e.write(i);
        }
        e.close()
    }

    #[test]
    fn empty_owner_fields_are_zero() {
        let mut t = mount(&[item("f", FILE, 0o644, b"x", "")]);
        t[108..124].fill(0);
        // The checksum counts its own field as spaces.
        t[148..156].fill(b' ');
        let sum: u32 = t[..512].iter().map(|&c| u32::from(c)).sum();
        t[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        let read = read(&t).unwrap();
        assert_eq!((read[0].uid, read[0].gid), (0, 0));
    }

    #[test]
    fn backslashes_and_dots_stay_in_the_name() {
        let items = vec![
            item("o/..\\escaped", FILE, 0o644, b"x", ""),
            item("o/unit\\x2d.slice", FILE, 0o644, b"yy", ""),
            item("o/link", LINK, 0o777, b"", "..\\escaped"),
        ];
        assert_eq!(read(&mount(&items)).unwrap(), items);
    }

    #[test]
    fn writes_and_reads_including_long_names() {
        let long = format!("{}/file", "d".repeat(150));
        let target_long = "a".repeat(130);
        let items = vec![
            item("bin/", DIR, 0o755, b"", ""),
            item("bin/app", FILE, 0o4755, &[7u8; 700], ""),
            item("bin/empty", FILE, 0o600, b"", ""),
            item("bin/ln", LINK, 0o777, b"", "app"),
            item(&long, FILE, 0o644, b"x", ""),
            item("bin/ln2", LINK, 0o777, b"", &target_long),
        ];
        let mut t = mount(&items);
        assert_eq!(t.len() % 512, 0);
        assert_eq!(read(&t).unwrap(), items);
        // Equal again, byte for byte: the layer digest is stable.
        assert_eq!(t, mount(&items));
        // A flipped bit in the header breaks the checksum.
        t[10] ^= 1;
        assert!(read(&t).is_err());
    }
}
