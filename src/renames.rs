//! Renames of files on the disk of Windows that Linux has and Windows has no single call for: a
//! directory in the place of an empty one, a directory with files open in it, and two names that
//! trade what they have (`RENAME_EXCHANGE`). All with the calls of the kernel, as NTFS has them.
//!
//! NTFS refuses to rename a directory while anything below it is open, however it was opened
//! (`STATUS_ACCESS_DENIED`, 0xC0000022). It does rename the open files themselves, and an open
//! file keeps to the name it was opened by: so each one is given a second name, the one it was
//! opened by is moved out of the directory and the second takes its place. Nothing in the
//! directory is open then, and after the rename the name of each is put back. A file is under its
//! name in the directory all along, but for the moment between two renames.
//!
//! The names used meanwhile are at the top of the volume and start with [`HIDDEN`]; the guest does
//! not see them. What takes more than one step is written down first, in a [`Journal`] next to the
//! names that change, so that whoever looks there after the process has ended in the middle
//! finishes it or undoes it ([`recover`]). Who else may look at a name while a directory is on its way is kept waiting by
//! the caller (see `files::ops`): programs of Windows are not.

use crate::files::cache::NtSetInformationFile;
use crate::files::disk::{NtQueryInformationFile, nt};
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

/// How the names the guest is not to see start.
pub const HIDDEN: &str = ".elfo~";

const DELETE: u32 = 0x1_0000;
const SYNCHRONIZE: u32 = 0x10_0000;
const FILE_READ_ATTRIBUTES: u32 = 0x80;
const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const ATTRIBUTE_DIRECTORY: u32 = 0x10;
const ATTRIBUTE_NORMAL: u64 = 0x80;
const ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

const FILE_BASIC_INFORMATION: u32 = 4;
const FILE_PROCESS_IDS_USING_FILE_INFORMATION: u32 = 47;
const FILE_DISPOSITION_INFORMATION_EX: u32 = 64;
const FILE_RENAME_INFORMATION_EX: u32 = 65;
const FILE_LINK_INFORMATION_EX: u32 = 72;
/// The flags of the rename and of the link.
const REPLACE_IF_EXISTS: u32 = 1;
const POSIX_SEMANTICS: u32 = 2;
const IGNORE_READONLY_ATTRIBUTE: u32 = 0x40;
/// Of the disposition: it is about what happens when the file is closed.
const ON_CLOSE: u32 = 8;

const ERROR_INVALID_FUNCTION: i32 = 1;
const ERROR_ACCESS: i32 = 5;
const ERROR_SHARING: i32 = 32;
const ERROR_NOT_SUPPORTED: i32 = 50;
const ERROR_INVALID_PARAMETER: i32 = 87;
const ERROR_INVALID_LEVEL: i32 = 124;

/// Turns of 1 ms: who is only creating or looking at a file is soon done.
const TRIES: u32 = 50;

fn set(f: &File, class: u32, info: &mut [u64], len: usize) -> io::Result<()> {
    // SAFETY: an output structure; zero is valid.
    let mut status: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: a valid handle and `len` bytes of the buffer, which is not shorter.
    let st = unsafe {
        NtSetInformationFile(
            f.as_raw_handle() as HANDLE,
            &mut status,
            info.as_mut_ptr().cast(),
            len as u32,
            class,
        )
    };
    if st < 0 {
        crate::trace!(
            "NtSetInformationFile class {class} flags 0x{:x}: 0x{st:08x}",
            info[0] as u32
        );
    }
    nt(st)
}

/// `p` as the kernel names it: `\??\D:\a\b`.
fn kernel_name(p: &Path) -> io::Result<Vec<u16>> {
    let p = std::path::absolute(p)?;
    let whole: Vec<u16> = p.as_os_str().encode_wide().collect();
    let text = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
    if let Some(rest) = whole.strip_prefix(text(r"\\?\").as_slice()) {
        return Ok([text(r"\??\").as_slice(), rest].concat());
    }
    if let Some(rest) = whole.strip_prefix(text(r"\\").as_slice()) {
        return Ok([text(r"\??\UNC\").as_slice(), rest].concat());
    }
    Ok([text(r"\??\").as_slice(), &whole].concat())
}

/// The file itself, never what a link leads to.
fn open(p: &Path, access: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(access | SYNCHRONIZE)
        .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
        .open(p)
}

/// Gives the open file `f` the name `to` (`FILE_RENAME_INFORMATION`, and that of a link alike).
fn name(f: &File, class: u32, to: &Path, flags: u32) -> io::Result<()> {
    let to = kernel_name(to)?;
    // The flags, the folder (none: the name is whole) and the length, then the name.
    let len = 20 + to.len() * 2;
    let mut info = vec![0u64; len.div_ceil(8).max(3)];
    info[0] = u64::from(flags);
    info[2] = to.len() as u64 * 2;
    // SAFETY: the name fits after the 20 bytes.
    unsafe {
        let at = info.as_mut_ptr().cast::<u8>().add(20).cast::<u16>();
        std::ptr::copy_nonoverlapping(to.as_ptr(), at, to.len());
    }
    set(f, class, &mut info, len)
}

/// Renames in one step, whatever is open of what `to` had. An empty directory gives way to
/// another, which only this way of renaming allows.
fn step(from: &Path, to: &Path, replace: bool) -> io::Result<()> {
    let f = open(from, DELETE | FILE_READ_ATTRIBUTES)?;
    let flags = if replace {
        REPLACE_IF_EXISTS | IGNORE_READONLY_ATTRIBUTE
    } else {
        0
    };
    name(&f, FILE_RENAME_INFORMATION_EX, to, POSIX_SEMANTICS | flags)
}

/// A second name for the file, which nothing has yet.
fn link(from: &Path, to: &Path) -> io::Result<()> {
    let f = open(from, FILE_WRITE_ATTRIBUTES)?;
    name(&f, FILE_LINK_INFORMATION_EX, to, POSIX_SEMANTICS)
}

/// Whether the file system does not know what was asked of it (FAT, some shares).
fn unknown(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(
            ERROR_INVALID_FUNCTION
                | ERROR_NOT_SUPPORTED
                | ERROR_INVALID_PARAMETER
                | ERROR_INVALID_LEVEL
        )
    )
}

fn in_the_way(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(ERROR_ACCESS | ERROR_SHARING))
}

/// Renames the directory `from`. With `replace`, an empty directory may have the new name (and
/// for a file, another file).
pub fn folder(from: &Path, to: &Path, replace: bool) -> io::Result<()> {
    match step(from, to, replace) {
        Err(e) if unknown(&e) => {
            if replace && to.is_dir() {
                std::fs::remove_dir(to)?;
            }
            std::fs::rename(from, to)
        }
        r => r,
    }
}

/// A name at the top of the volume, `top`, that nothing has.
pub fn hidden_name(top: &Path, kind: char) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    top.join(format!("{HIDDEN}{kind}{:x}-{n:x}", std::process::id()))
}

/// Whether some process has the file open. `f` itself does not count.
fn in_use(f: &File) -> bool {
    // The number of processes, and then theirs.
    let mut info = [0u64; 64];
    // SAFETY: an output structure; zero is valid.
    let mut status: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: valid handle and a buffer of the length given.
    let r = unsafe {
        NtQueryInformationFile(
            f.as_raw_handle() as HANDLE,
            &mut status,
            info.as_mut_ptr().cast(),
            size_of_val(&info) as u32,
            FILE_PROCESS_IDS_USING_FILE_INFORMATION,
        )
    };
    // Too many to fit, or a file system that cannot tell: it is taken for open.
    nt(r).is_err() || info[0] as u32 != 0
}

/// Something open that was moved out of a directory: where it is now and its name in there.
struct Parked {
    at: PathBuf,
    inside: PathBuf,
}

/// Moves what is open below `folder` out of it, and adds it to `parked`.
fn park(
    folder: &Path,
    inside: &Path,
    top: &Path,
    parked: &mut Vec<Parked>,
    (journal, owner): (&Journal, u64),
) -> io::Result<()> {
    let items = std::fs::read_dir(folder)?.collect::<io::Result<Vec<_>>>()?;
    for item in items {
        let (path, inside) = (item.path(), inside.join(item.file_name()));
        let attributes = match open(&path, FILE_READ_ATTRIBUTES) {
            Ok(f) => {
                let a = f.metadata()?.file_attributes();
                if a & (ATTRIBUTE_DIRECTORY | ATTRIBUTE_REPARSE_POINT) == ATTRIBUTE_DIRECTORY {
                    drop(f);
                    // What is in it first: only then can it be moved itself.
                    park(&path, &inside, top, parked, (journal, owner))?;
                    if !open(&path, FILE_READ_ATTRIBUTES).is_ok_and(|f| in_use(&f)) {
                        continue;
                    }
                } else if !in_use(&f) {
                    continue;
                }
                a
            }
            // Removed in between.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let at = hidden_name(top, 'p');
        let second = hidden_name(top, 's');
        journal.parked(owner, &at, &inside, &second)?;
        let stays = attributes & ATTRIBUTE_DIRECTORY == 0 && link(&path, &second).is_ok();
        if let Err(e) = step(&path, &at, false) {
            if stays {
                let _ = std::fs::remove_file(&second);
            }
            // Removed in between.
            if e.kind() == io::ErrorKind::NotFound {
                continue;
            }
            return Err(e);
        }
        parked.push(Parked { at, inside });
        if stays && let Err(e) = step(&second, &path, false) {
            let _ = std::fs::remove_file(&second);
            return Err(e);
        }
    }
    Ok(())
}

/// Gives back their names to what [`park`] moved out, now that the directory is `folder`.
fn unpark(folder: &Path, parked: &[Parked]) {
    // A directory goes back before what was in it.
    for p in parked.iter().rev() {
        // Over the second name of the same file, which is then the only one.
        let _ = insist(|| step(&p.at, &folder.join(&p.inside), true));
    }
}

/// Again for a moment, if another process is in the way.
fn insist(mut f: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let mut tries = 0;
    loop {
        match f() {
            Err(e) if in_the_way(&e) && tries < TRIES => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(1));
            }
            r => return r,
        }
    }
}

/// The same as [`folder`], with files open in the directory. `top`: the top of its volume.
pub fn folder_in_use(from: &Path, to: &Path, replace: bool, top: &Path) -> io::Result<()> {
    match folder(from, to, replace) {
        Err(e) if in_the_way(&e) => {}
        r => return r,
    }
    let journal = Journal::start(MOVE, [from, to], [])?;
    let r = carry_folder(from, to, replace, top, &journal);
    journal.end();
    r
}

fn carry_folder(
    from: &Path,
    to: &Path,
    replace: bool,
    top: &Path,
    journal: &Journal,
) -> io::Result<()> {
    let owner = number(from);
    insist(|| {
        match folder(from, to, replace) {
            Err(e) if in_the_way(&e) => {}
            r => return r,
        }
        let mut parked = Vec::new();
        let r = park(from, Path::new(""), top, &mut parked, (journal, owner)).and_then(|()| {
            point("parked");
            folder(from, to, replace)
        });
        unpark(if r.is_ok() { to } else { from }, &parked);
        r
    })
}

fn is_folder(p: &Path) -> io::Result<bool> {
    let a = std::fs::symlink_metadata(p)?.file_attributes();
    Ok(a & (ATTRIBUTE_DIRECTORY | ATTRIBUTE_REPARSE_POINT) == ATTRIBUTE_DIRECTORY)
}

/// `a` and `b`, which are both there, trade names. `top`: the top of their volume.
///
/// Two files are each given a second name first, which then replaces the other's: both names have
/// a file at every moment. A directory has a single name, so with one of them there are three
/// renames, with a moment in which one name has nothing.
pub fn exchange(a: &Path, b: &Path, top: &Path) -> io::Result<()> {
    let (a_folder, b_folder) = (is_folder(a)?, is_folder(b)?);
    if !a_folder && !b_folder && exchange_files(a, b, top)? {
        return Ok(());
    }
    let aside = hidden_name(top, 'e');
    let journal = Journal::start(THREE, [a, b], [&aside])?;
    let carry = |from: &Path, to: &Path, is_folder: bool| {
        if is_folder {
            carry_folder(from, to, false, top, &journal)
        } else {
            insist(|| match step(from, to, false) {
                Err(e) if unknown(&e) => std::fs::rename(from, to),
                r => r,
            })
        }
    };
    let r = (|| {
        carry(a, &aside, a_folder)?;
        point("first");
        if let Err(e) = carry(b, a, b_folder) {
            let _ = carry(&aside, a, a_folder);
            return Err(e);
        }
        point("second");
        if let Err(e) = carry(&aside, b, a_folder) {
            let _ = carry(a, b, b_folder);
            let _ = carry(&aside, a, a_folder);
            return Err(e);
        }
        Ok(())
    })();
    journal.end();
    r
}

/// False: one of them can have no second name here, and nothing was done.
fn exchange_files(a: &Path, b: &Path, top: &Path) -> io::Result<bool> {
    let (was_a, was_b) = (hidden_name(top, 'e'), hidden_name(top, 'e'));
    if link(a, &was_a).is_err() {
        return Ok(false);
    }
    if link(b, &was_b).is_err() {
        std::fs::remove_file(&was_a)?;
        return Ok(false);
    }
    let journal = Journal::start(LINKS, [a, b], [&was_a, &was_b])?;
    let r = (|| {
        if let Err(e) = insist(|| step(&was_b, a, true)) {
            let _ = std::fs::remove_file(&was_a);
            let _ = std::fs::remove_file(&was_b);
            return Err(e);
        }
        point("first");
        if let Err(e) = insist(|| step(&was_a, b, true)) {
            let _ = step(&was_a, a, true);
            return Err(e);
        }
        Ok(true)
    })();
    journal.end();
    r
}

/// The file `a` gets the name `b`, whose file Windows does not let another replace: it does that for
/// as long as its own kernel has the file, and then still moves it. It goes aside first, so for a
/// moment nothing has the name. `top`: the top of their volume.
pub fn replace_aside(a: &Path, b: &Path, top: &Path) -> io::Result<()> {
    if is_folder(b)? {
        return Err(io::ErrorKind::IsADirectory.into());
    }
    let aside = hidden_name(top, 'e');
    let journal = Journal::start(ASIDE, [a, b], [&aside])?;
    let r = insist(|| step(b, &aside, false)).and_then(|()| {
        point("aside");
        // Over a file that somebody made there in the meantime, too.
        insist(|| step(a, b, true)).inspect_err(|_| {
            if insist(|| step(&aside, b, false)).is_err() {
                let _ = std::fs::remove_file(&aside);
            }
        })
    });
    if r.is_ok() {
        point("named");
        let _ = insist(|| std::fs::remove_file(&aside));
    }
    journal.end();
    r
}

/// Ends the process at the step `ELFO_END_IN_EXCHANGE` names, for the tests of [`recover`].
fn point(step: &str) {
    if std::env::var_os("ELFO_END_IN_EXCHANGE").is_some_and(|at| at == step) {
        std::process::exit(99);
    }
}

/// How the journals are named: this, and a number of the name they stand for.
pub const JOURNAL: &str = ".elfo~j";

/// What a journal says is being done: a move of a folder with files open in it, an exchange by
/// three renames, one of two files by their second names, or a file going aside for another.
const MOVE: &str = "m";
const THREE: &str = "x";
const LINKS: &str = "f";
const ASIDE: &str = "r";
/// A journal that only says where the other one is.
const SEE: &str = "@";
/// A record of something moved out of a folder.
const PARKED: &str = "p";

/// Where the journal of `p` is: next to it, under a name that only its name decides.
pub fn journal_of(p: &Path) -> Option<PathBuf> {
    let name = p.file_name()?;
    // Names are compared as Windows compares them.
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for c in name.to_string_lossy().to_lowercase().bytes() {
        hash = (hash ^ u64::from(c)).wrapping_mul(0x100_0000_01b3);
    }
    Some(p.parent()?.join(format!("{JOURNAL}{hash:016x}")))
}

/// Which directory is at `p`, 0 for none.
fn number(p: &Path) -> u64 {
    crate::files::disk::stat(p).map_or(0, |s| s.ino)
}

/// Open only by who does what it says: one that can be opened was left by a process that ended.
fn alone(p: &Path, new: bool) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(new)
        .share_mode(0)
        .open(p)
}

/// A record: its length, and the fields apart by a zero.
fn record(fields: &[&[u16]]) -> Vec<u8> {
    let all = fields.join(&[0u16][..]);
    let mut out = (all.len() as u32).to_le_bytes().to_vec();
    out.extend(all.iter().flat_map(|c| c.to_le_bytes()));
    out
}

/// The records of a journal; one the process did not finish writing is not there.
fn records(mut data: &[u8]) -> Vec<Vec<OsString>> {
    let mut all = Vec::new();
    while let Some((len, rest)) = data.split_first_chunk::<4>() {
        let len = u32::from_le_bytes(*len) as usize * 2;
        let Some(body) = rest.get(..len) else { break };
        let wide: Vec<u16> = body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        all.push(wide.split(|&c| c == 0).map(OsString::from_wide).collect());
        data = &rest[len..];
    }
    all
}

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().collect()
}

struct Journal {
    file: File,
    /// The second one first.
    at: Vec<PathBuf>,
}

impl Journal {
    /// Writes down, next to each of `changing`, what is about to be done with `names`.
    fn start<const N: usize>(
        kind: &str,
        changing: [&Path; 2],
        names: [&Path; N],
    ) -> io::Result<Journal> {
        let none = || io::Error::from(io::ErrorKind::InvalidInput);
        let at = journal_of(changing[0]).ok_or_else(none)?;
        let other = journal_of(changing[1]).ok_or_else(none)?;
        let create = |at: &Path| match alone(at, true) {
            // Left by one that ended: what it was doing comes first.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                recover_journal(at);
                alone(at, true)
            }
            r => r,
        };
        let mut file = create(&at)?;
        let mut fields = vec![wide(kind)];
        for name in changing.into_iter().chain(names) {
            fields.push(wide(std::path::absolute(name)?));
        }
        let fields: Vec<&[u16]> = fields.iter().map(Vec::as_slice).collect();
        file.write_all(&record(&fields))?;
        let mut journal = Journal {
            file,
            at: vec![at.clone()],
        };
        if other != at {
            let see = record(&[&wide(SEE), &wide(std::path::absolute(&at)?)]);
            match create(&other).and_then(|mut f| f.write_all(&see)) {
                Ok(()) => journal.at.insert(0, other),
                Err(e) => {
                    journal.end();
                    return Err(e);
                }
            }
        }
        crate::ram::common::journals().fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(journal)
    }

    /// Before something is moved out of the folder of number `owner`.
    fn parked(&self, owner: u64, at: &Path, inside: &Path, second: &Path) -> io::Result<()> {
        (&self.file).write_all(&record(&[
            &wide(PARKED),
            &wide(owner.to_string()),
            &wide(std::path::absolute(at)?),
            &wide(inside),
            &wide(std::path::absolute(second)?),
        ]))
    }

    fn end(self) {
        drop(self.file);
        for at in &self.at {
            let _ = std::fs::remove_file(at);
        }
    }
}

/// `p` was not found, or its folder listed: finishes or undoes what a process that ended was doing
/// with it. False when there was nothing of the kind.
pub fn recover_journal(at: &Path) -> bool {
    // In use: its process is at it.
    let Ok(mut file) = alone(at, false) else {
        return false;
    };
    let mut data = Vec::new();
    if file.read_to_end(&mut data).is_err() {
        return false;
    }
    let records = records(&data);
    let done = |file: File| {
        drop(file);
        let _ = std::fs::remove_file(at);
    };
    let Some(first) = records.first() else {
        done(file);
        return false;
    };
    let path = |i: usize| first.get(i).map(PathBuf::from).unwrap_or_default();
    let there = |p: &Path| std::fs::symlink_metadata(p).is_ok();
    let kind = first[0].to_string_lossy().into_owned();
    match kind.as_str() {
        SEE => {
            drop(file);
            let primary = path(1);
            let found = recover_journal(&primary);
            if !there(&primary) {
                let _ = std::fs::remove_file(at);
            }
            return found;
        }
        THREE => {
            let (a, b, aside) = (path(1), path(2), path(3));
            if there(&aside) {
                let carry = |to: &Path| {
                    let _ = insist(|| step(&aside, to, false));
                };
                if !there(&a) {
                    carry(&a);
                } else if !there(&b) {
                    carry(&b);
                }
            }
        }
        ASIDE => {
            let (b, aside) = (path(2), path(3));
            if there(&b) {
                let _ = std::fs::remove_file(&aside);
            } else {
                let _ = insist(|| step(&aside, &b, false));
            }
        }
        LINKS => {
            let (b, was_a, was_b) = (path(2), path(3), path(4));
            match (there(&was_a), there(&was_b)) {
                (true, false) => {
                    let _ = insist(|| step(&was_a, &b, true));
                }
                (a_left, b_left) => {
                    // Nothing was traded.
                    for (left, p) in [(a_left, &was_a), (b_left, &was_b)] {
                        if left {
                            let _ = std::fs::remove_file(p);
                        }
                    }
                }
            }
        }
        _ => {}
    }
    // What is still out of its folder goes back to it, wherever that one is now.
    let folders = if kind == THREE { 1..=3 } else { 1..=2 };
    for p in records.iter().skip(1).rev() {
        let [mark, owner, moved, inside, second] = p.as_slice() else {
            continue;
        };
        if mark != PARKED {
            continue;
        }
        let (moved, second) = (Path::new(moved), Path::new(second));
        let owner: u64 = owner.to_string_lossy().parse().unwrap_or(0);
        let folder = folders.clone().map(path).find(|f| number(f) == owner);
        if let Some(folder) = folder
            && owner != 0
            && there(moved)
        {
            let _ = insist(|| step(moved, &folder.join(inside), true));
        }
        if there(second) {
            let _ = std::fs::remove_file(second);
        }
    }
    // The one that points here goes too.
    for i in [1, 2] {
        if let Some(other) = journal_of(&path(i))
            && other != at
            && there(&other)
        {
            let _ = std::fs::remove_file(other);
        }
    }
    done(file);
    true
}

/// Whether a program holds `p` open without letting others delete it (`FILE_SHARE_DELETE`): NTFS
/// then refuses to take the name away, by any call.
pub fn held(p: &Path) -> bool {
    open(p, DELETE).is_err_and(|e| e.raw_os_error() == Some(ERROR_SHARING))
}

/// The file `f`, made to vanish with its last handle, stays.
pub fn stay(f: &File) -> io::Result<()> {
    // Without FILE_DISPOSITION_DELETE: no more.
    set(
        f,
        FILE_DISPOSITION_INFORMATION_EX,
        &mut [u64::from(ON_CLOSE)],
        4,
    )
}

/// Takes the mark of a file nobody has to write to the disk soon off `f`.
pub fn not_temporary(f: &File) -> io::Result<()> {
    // The four times, where 0 keeps the one there is, and the attributes.
    set(
        f,
        FILE_BASIC_INFORMATION,
        &mut [0, 0, 0, 0, ATTRIBUTE_NORMAL],
        40,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("renames-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a folder");
        dir
    }

    fn put(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().expect("in a folder")).expect("its folder");
        std::fs::write(p, text).expect("write");
    }

    fn read(p: &Path) -> String {
        std::fs::read_to_string(p).unwrap_or_else(|e| format!("{e}"))
    }

    fn left(top: &Path) -> usize {
        std::fs::read_dir(top)
            .expect("list")
            .filter(|e| {
                let e = e.as_ref().expect("an entry");
                e.file_name().to_string_lossy().starts_with(HIDDEN)
            })
            .count()
    }

    #[test]
    fn a_folder_moves_with_what_is_open_in_it() {
        let top = at("open");
        put(&top.join("d/one"), "1");
        put(&top.join("d/in/two"), "2");
        std::fs::create_dir(top.join("e")).expect("an empty folder");
        let one = File::open(top.join("d/one")).expect("open");
        let two = File::open(top.join("d/in/two")).expect("open");
        let inner = open(&top.join("d/in"), FILE_READ_ATTRIBUTES).expect("open");
        let e = folder(&top.join("d"), &top.join("e"), true).expect_err("refused");
        assert_eq!(e.raw_os_error(), Some(ERROR_ACCESS));
        folder_in_use(&top.join("d"), &top.join("e"), true, &top).expect("moved");
        assert_eq!(read(&top.join("e/one")), "1");
        assert_eq!(read(&top.join("e/in/two")), "2");
        for (f, end) in [(&one, "e\\one"), (&two, "e\\in\\two"), (&inner, "e\\in")] {
            let now = crate::hostfs::current_name(f).expect("a name");
            assert!(now.ends_with(end), "{}", now.display());
        }
        assert!(!top.join("d").exists());
        assert_eq!(left(&top), 0);
        drop((one, two, inner));
        std::fs::remove_dir_all(&top).expect("clean");
    }

    #[test]
    fn names_trade_what_they_have() {
        let top = at("trade");
        put(&top.join("a"), "a");
        put(&top.join("in/b"), "b");
        put(&top.join("d/x"), "x");
        exchange(&top.join("a"), &top.join("in/b"), &top).expect("two files");
        assert_eq!(read(&top.join("a")) + &read(&top.join("in/b")), "ba");
        let x = File::open(top.join("d/x")).expect("open");
        exchange(&top.join("d"), &top.join("in"), &top).expect("two folders");
        assert_eq!(read(&top.join("d/b")) + &read(&top.join("in/x")), "ax");
        exchange(&top.join("a"), &top.join("in"), &top).expect("a file and a folder");
        assert_eq!(read(&top.join("in")) + &read(&top.join("a/x")), "bx");
        assert_eq!(left(&top), 0);
        drop(x);
        std::fs::remove_dir_all(&top).expect("clean");
    }

    #[test]
    fn a_file_goes_aside_for_another() {
        let top = at("aside");
        let (a, b, aside) = (top.join("a"), top.join("b"), top.join(".elfo~e1"));
        put(&a, "new");
        put(&b, "old");
        let held = File::open(&b).expect("open");
        replace_aside(&a, &b, &top).expect("replaced");
        assert_eq!(read(&b), "new");
        assert!(!a.exists());
        assert_eq!(left(&top), 0);
        drop(held);
        // Its process ended with nothing done, with the file aside, and with the new one named.
        for (steps, end) in [(0, "old"), (1, "old"), (2, "new")] {
            put(&a, "new");
            put(&b, "old");
            drop(Journal::start(ASIDE, [&a, &b], [&aside]).expect("a journal"));
            if steps > 0 {
                step(&b, &aside, false).expect("aside");
            }
            if steps > 1 {
                step(&a, &b, false).expect("named");
            }
            assert!(recover_journal(&journal_of(&b).expect("a name")));
            assert_eq!(read(&b), end, "{steps} steps");
            assert_eq!(a.exists(), steps < 2, "{steps} steps");
            assert_eq!(left(&top), 0, "{steps} steps");
        }
        std::fs::remove_dir_all(&top).expect("clean");
    }
    #[test]
    fn a_missing_name_is_looked_for_in_the_journals_on_its_way() {
        use crate::hostfs::recover_missing;
        let top = at("missing");
        let (a, b, aside) = (top.join("a"), top.join("b"), top.join(".elfo~e1"));
        std::fs::create_dir_all(a.join("in")).expect("folder");
        std::fs::create_dir_all(&b).expect("folder");
        put(&a.join("in").join("file"), "x");
        assert!(!recover_missing(&top.join("none")));
        assert!(!recover_missing(&top.join("none").join("of").join("these")));
        assert!(!recover_missing(&a.join("in").join("file").join("below")));
        // The process that was moving `b` ended while the name had nothing.
        drop(Journal::start(ASIDE, [&a, &b], [&aside]).expect("a journal"));
        step(&b, &aside, false).expect("aside");
        assert!(recover_missing(&b.join("deep").join("name")));
        assert!(b.is_dir());
        assert_eq!(left(&top), 0);
        // Also where many names were looked for already, whatever the name.
        for name in ["b", "other"] {
            (0..5).for_each(|_| assert!(!recover_missing(&top.join("none"))));
            drop(Journal::start(ASIDE, [&a, &b], [&aside]).expect("a journal"));
            step(&b, &aside, false).expect("aside");
            for _ in 0..2 {
                recover_missing(&top.join(name));
            }
            assert!(b.is_dir(), "{name}");
            assert_eq!(left(&top), 0, "{name}");
        }

        // Programs look for many names that are not there: it opens nothing.
        let file = a.join("in").join("file");
        let fastest = |f: &dyn Fn()| {
            let once = |_| {
                let begin = std::time::Instant::now();
                (0..50).for_each(|_| f());
                begin.elapsed()
            };
            (0..20).map(once).min().expect("rounds")
        };
        let miss = fastest(&|| assert!(!recover_missing(&a.join("in").join("no"))));
        let open = fastest(&|| drop(File::open(&file).expect("open")));
        assert!(
            miss < open,
            "{miss:?} to look for a name, {open:?} to open one"
        );
        std::fs::remove_dir_all(&top).expect("clean");
    }
}
