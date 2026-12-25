//! Scans of an image's code, kept next to the unpacked image so that later containers of it do not
//! disassemble the same bytes again. Only the loader outside the sandbox writes the file, from the
//! image itself: a container only says where in the image it looked, so it cannot put there what
//! other containers would then do to their code.

use super::Found;
use std::collections::HashMap;
use std::fs::File;
use std::os::windows::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::mpsc::Receiver;

/// Which code finds the places. To be raised with every change to it that finds other ones: what is
/// kept by an Elfo with another number is not used, and with the same one it is. The test
/// `the_number_changes_with_the_code` fails until that was thought about.
const FINDER: u64 = 3;
const MAGIC: [u8; 8] = *b"ELFOSCN3";
/// What the name of the file ends in, in place of the `flat` of the image.
const EXTENSION: &str = "scans3";
/// Most places kept for one image.
const MOST: usize = 4096;
/// The longest run of code a container may name.
const LONGEST: u64 = 1 << 30;

/// What was found in the `len` bytes at `at` of the image, by `(at, len)`.
type Table = HashMap<(u64, u64), Vec<Found>>;

/// In the container: the table it was given, and how [`super::Origin`] marks places of its image.
static GIVEN: OnceLock<(u64, Table)> = OnceLock::new();

/// Takes the table the loader outside handed over for the image of `image_len` bytes.
pub fn preload(bytes: &[u8], image_len: u64) {
    if let Some((_, table)) = decode(bytes) {
        let _ = GIVEN.set((image_len << 1 | 1, table));
    }
}

/// The scan of the code named `hash` in an image place, if it was handed over.
pub(super) fn find(hash: [u64; 2], len: usize) -> Option<Vec<Found>> {
    let (tag, table) = GIVEN.get()?;
    if hash[1] != *tag {
        return None;
    }
    table.get(&(hash[0], len as u64)).cloned()
}

/// The file of one image, in the loader outside the sandbox.
pub struct Store {
    path: PathBuf,
    /// Of what finds the places, and the length and date of the image: another of either makes what
    /// is kept worthless.
    identity: [u64; 3],
    image: File,
    table: Table,
}

impl Store {
    /// The store of an unpacked image of the image store; other files get none, as nothing is
    /// written next to what the user keeps.
    pub fn open(path: &Path, image: &File) -> Option<Store> {
        if path.extension()? != "flat" {
            return None;
        }
        let meta = image.metadata().ok()?;
        let identity = [
            FINDER << 1 | u64::from(crate::fsemu::native()),
            meta.len(),
            meta.last_write_time(),
        ];
        // Its own name: older versions keep theirs, in another form, in `.scans` and `.scans2`.
        let path = path.with_extension(EXTENSION);
        let table = std::fs::read(&path)
            .ok()
            .and_then(|b| decode(&b))
            .filter(|(kept, _)| *kept == identity)
            .map(|(_, table)| table)
            .unwrap_or_default();
        Some(Store {
            path,
            identity,
            image: image.try_clone().ok()?,
            table,
        })
    }

    /// What a container is given.
    pub fn bytes(&self) -> Vec<u8> {
        encode(self.identity, &self.table)
    }

    /// Scans the places a container names, writing the file as they come, until the sender goes.
    pub fn keep(mut self, asked: &Receiver<(u64, u64, u64)>) {
        while let Ok(first) = asked.recv() {
            let mut new = false;
            for (at, len, file_at) in std::iter::once(first).chain(asked.try_iter()) {
                new |= self.add(at, len, file_at);
            }
            if new {
                self.write();
            }
        }
    }

    /// Reads `out.len()` bytes of the image at `at`.
    fn read(&self, at: u64, out: &mut [u8]) -> bool {
        let mut read = 0;
        while read < out.len() {
            match self.image.seek_read(&mut out[read..], at + read as u64) {
                Ok(0) | Err(_) => return false,
                Ok(n) => read += n,
            }
        }
        true
    }

    /// Scans the `len` bytes at `at`, code of the ELF file that starts at `file_at`.
    fn add(&mut self, at: u64, len: u64, file_at: u64) -> bool {
        let inside = at
            .checked_add(len)
            .is_some_and(|end| end <= self.identity[1]);
        if self.table.len() >= MOST
            || len == 0
            || len > LONGEST
            || !inside
            || self.table.contains_key(&(at, len))
        {
            return false;
        }
        // The container names the file too: it is believed only if the code is in that file's
        // code, so that the functions taken are those of these bytes.
        let Some(from) = at.checked_sub(file_at) else {
            return false;
        };
        let read = |offset: u64, out: &mut [u8]| {
            file_at
                .checked_add(offset)
                .is_some_and(|at| self.read(at, out))
        };
        let segments = crate::elf::code_segments(read).unwrap_or_default();
        let to = from + len;
        if !segments.iter().any(|&(a, b)| a <= from && to <= b) {
            return false;
        }
        let mut code = vec![0; len as usize];
        if !self.read(at, &mut code) {
            return false;
        }
        let found = crate::rewrite::records(&code, from, &read);
        self.table.insert((at, len), found);
        true
    }

    /// Replaces the file whole, so that who reads it never sees half of one.
    fn write(&self) {
        let part = self
            .path
            .with_extension(format!("scans{}", std::process::id()));
        if std::fs::write(&part, self.bytes()).is_ok()
            && std::fs::rename(&part, &self.path).is_err()
        {
            let _ = std::fs::remove_file(&part);
        }
    }
}

fn encode(identity: [u64; 3], table: &Table) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    let mut put = |v: u64| out.extend_from_slice(&v.to_le_bytes());
    identity.into_iter().for_each(&mut put);
    for (&(at, len), found) in table {
        put(at);
        put(len);
        put(found.len() as u64);
        for f in found {
            put(u64::from(f.at) | u64::from(f.begin) << 32);
        }
    }
    out
}

/// `None` for a file that is not one of these; what is cut short at its end is left out.
fn decode(bytes: &[u8]) -> Option<([u64; 3], Table)> {
    let mut words = bytes
        .strip_prefix(&MAGIC)?
        .as_chunks::<8>()
        .0
        .iter()
        .map(|w| u64::from_le_bytes(*w));
    let identity = [words.next()?, words.next()?, words.next()?];
    let mut table = Table::new();
    while let (Some(at), Some(len), Some(count)) = (words.next(), words.next(), words.next()) {
        let count = usize::try_from(count).ok()?;
        let found: Vec<Found> = words
            .by_ref()
            .take(count)
            .map(|w| Found {
                at: w as u32,
                begin: (w >> 32) as u32,
            })
            .collect();
        // A record past the code it is for would be decoded from nowhere.
        if found.len() == count && found.iter().all(|f| u64::from(f.at) < len) {
            table.insert((at, len), found);
        }
    }
    Some((identity, table))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The code that decides which places are found, without comments, blank lines nor tests, and
    /// the version of the decoder.
    fn finder() -> String {
        const FILES: [&str; 8] = [
            include_str!("../rewrite.rs"),
            include_str!("../rewrite/carry.rs"),
            include_str!("../rewrite/reach.rs"),
            include_str!("../rewrite/reach/ahead.rs"),
            include_str!("../rewrite/reach/islands.rs"),
            include_str!("../elf/layout.rs"),
            include_str!("../elf.rs"),
            include_str!("../scans.rs"),
        ];
        let mut code = String::new();
        for file in FILES {
            let tests = file.lines().position(|l| l == "mod tests {");
            for line in file.lines().take(tests.unwrap_or(usize::MAX)) {
                let line = line.trim();
                if !line.is_empty() && !line.starts_with("//") {
                    code.push_str(line);
                    code.push('\n');
                }
            }
        }
        let mut lock = include_str!("../../Cargo.lock").lines();
        lock.find(|l| *l == "name = \"iced-x86\"");
        code.push_str(lock.next().expect("the version of the decoder"));
        crate::sha256::hex(code.as_bytes())
    }

    #[test]
    fn the_number_changes_with_the_code() {
        // `rewrite/arrive.rs` and `rewrite/built.rs` use what was found, and find nothing.
        const OF: (u64, &str) = (
            3,
            "4242df4651a8dd4375682cac3957ad14f8d66c071ef19bd1ad4173daa0193989",
        );
        let now = (FINDER, finder());
        assert!(
            (now.0, now.1.as_str()) == OF,
            "the code that finds the places changed. If it finds other ones, raise `FINDER`: what \
             is kept beside the images would hide the change. Then write here {now:?}"
        );
    }

    #[test]
    fn what_is_kept_comes_back() {
        let mut table = Table::new();
        table.insert((4096, 100), vec![Found { at: 3, begin: 1 }]);
        table.insert((8192, 50), Vec::new());
        let bytes = encode([1, 2, 3], &table);
        let (identity, back) = decode(&bytes).expect("one of these");
        assert_eq!(identity, [1, 2, 3]);
        assert_eq!(back.len(), 2);
        assert_eq!(back[&(4096, 100)][0].begin, 1);
        // Cut short, the last one is left out and the rest stands.
        assert!(decode(&bytes[..bytes.len() - 8]).expect("header").1.len() < 2);
        assert!(decode(b"something else").is_none());
    }

    #[test]
    fn a_container_names_a_place_and_the_next_one_gets_its_scan() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp");
        std::fs::create_dir_all(&dir).expect("folder");
        let path = dir.join(format!("scans-{}.flat", std::process::id()));
        // An ELF file some way into the image: one executable segment with mov eax, 39; syscall;
        // ret after the headers, where the program starts.
        let mut image = vec![0u8; 100 + 120];
        let elf = &mut image[100..];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[24] = 120; // e_entry
        elf[32] = 64; // e_phoff
        elf[54] = 56; // e_phentsize
        elf[56] = 1; // e_phnum
        elf[64] = 1; // PT_LOAD
        elf[68] = 5; // readable and executable
        elf[64 + 32] = 128; // p_filesz
        let code = image.len() as u64;
        image.extend_from_slice(&[0xb8, 39, 0, 0, 0, 0x0f, 0x05, 0xc3]);
        std::fs::write(&path, &image).expect("image");
        let file = File::open(&path).expect("open");
        let store = Store::open(&path, &file).expect("an image of the store");
        let (to, asked) = std::sync::mpsc::channel();
        // Past the end of the image: not read.
        to.send((code, 1000, 100)).expect("send");
        // Named as code of a file that is not there: not kept.
        to.send((code, 8, 0)).expect("send");
        to.send((code, 8, 100)).expect("send");
        drop(to);
        store.keep(&asked);
        let again = Store::open(&path, &file).expect("an image of the store");
        assert_eq!(again.table.len(), 1);
        assert_eq!(again.table[&(code, 8)][0].at, 5);
        // Another image in the same place gets none of it.
        image.push(0);
        std::fs::write(&path, &image).expect("image");
        let file = File::open(&path).expect("open");
        assert!(Store::open(&path, &file).expect("store").table.is_empty());
        // What the user keeps gets nothing written next to it.
        assert!(Store::open(&path.with_extension("tar"), &file).is_none());
        let _ = std::fs::remove_file(path.with_extension(EXTENSION));
        let _ = std::fs::remove_file(path);
    }
}
