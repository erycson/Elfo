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
//! not see them. Who else may look at a name while a directory is on its way is kept waiting by
//! the caller (see `files::ops`): programs of Windows are not.

use crate::files::cache::NtSetInformationFile;
use crate::files::disk::{NtQueryInformationFile, nt};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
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
fn park(folder: &Path, inside: &Path, top: &Path, parked: &mut Vec<Parked>) -> io::Result<()> {
    let items = std::fs::read_dir(folder)?.collect::<io::Result<Vec<_>>>()?;
    for item in items {
        let (path, inside) = (item.path(), inside.join(item.file_name()));
        let attributes = match open(&path, FILE_READ_ATTRIBUTES) {
            Ok(f) => {
                let a = f.metadata()?.file_attributes();
                if a & (ATTRIBUTE_DIRECTORY | ATTRIBUTE_REPARSE_POINT) == ATTRIBUTE_DIRECTORY {
                    drop(f);
                    // What is in it first: only then can it be moved itself.
                    park(&path, &inside, top, parked)?;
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
    insist(|| {
        match folder(from, to, replace) {
            Err(e) if in_the_way(&e) => {}
            r => return r,
        }
        let mut parked = Vec::new();
        let r =
            park(from, Path::new(""), top, &mut parked).and_then(|()| folder(from, to, replace));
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
    let carry = |from: &Path, to: &Path, is_folder: bool| {
        if is_folder {
            folder_in_use(from, to, false, top)
        } else {
            insist(|| match step(from, to, false) {
                Err(e) if unknown(&e) => std::fs::rename(from, to),
                r => r,
            })
        }
    };
    let aside = hidden_name(top, 'e');
    carry(a, &aside, a_folder)?;
    if let Err(e) = carry(b, a, b_folder) {
        let _ = carry(&aside, a, a_folder);
        return Err(e);
    }
    if let Err(e) = carry(&aside, b, a_folder) {
        let _ = carry(a, b, b_folder);
        let _ = carry(&aside, a, a_folder);
        return Err(e);
    }
    Ok(())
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
    if let Err(e) = insist(|| step(&was_b, a, true)) {
        let _ = std::fs::remove_file(&was_a);
        let _ = std::fs::remove_file(&was_b);
        return Err(e);
    }
    if let Err(e) = insist(|| step(&was_a, b, true)) {
        let _ = step(&was_a, a, true);
        return Err(e);
    }
    Ok(true)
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
}
