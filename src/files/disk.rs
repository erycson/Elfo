//! Disk file metadata and operations through NTDLL. Relative symbolic links, within the
//! same volume and with an existing target, become native Windows links (`readlink` returns the
//! Linux text); without Windows permission for that the guest gets `EPERM`. The others
//! (absolute, target not yet existing, different volume) use the WSL `LX_SYMLINK` reparse, which
//! NTFS stores without requiring privilege. Permissions and owner live in the
//! virtual table (`permissions`); the WSL EAs (`$LXMOD`, `$LXUID`, `$LXGID`) are only read,
//! for files that already had them.

use super::meta::{Stat, Time};
use super::permissions;
use crate::hostfs::Open as OpenOptions;
use crate::renames;
use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::ptr::null_mut;
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Foundation::{HANDLE, NTSTATUS, RtlNtStatusToDosError, UNICODE_STRING};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_STANDARD_INFO, FileStandardInfo, GetFileInformationByHandle,
    GetFileInformationByHandleEx,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_DATA,
    ReOpenFile,
};
use windows_sys::Win32::System::IO::{DeviceIoControl, IO_STATUS_BLOCK};

const FILE_READ_ATTRIBUTES: u32 = 0x80;
const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
const FILE_READ_EA: u32 = 0x8;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;

const ATTR_DIRECTORY: u32 = 0x10;
const ATTR_REPARSE: u32 = 0x400;
/// NTFS keeps what is written in memory while it can. The files of `O_TMPFILE` have it.
const ATTR_TEMPORARY: u32 = 0x100;
const DELETE: u32 = 0x1_0000;
const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
const TAG_LX_SYMLINK: u32 = 0xA000_001D;
const TAG_SYMLINK: u32 = 0xA000_000C;
/// A junction (or a volume mounted on a folder): a link made on the Windows side.
const TAG_MOUNT_POINT: u32 = 0xA000_0003;
const SYMLINK_FLAG_RELATIVE: u32 = 1;
const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00A8;
const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
const FSCTL_SET_ZERO_DATA: u32 = 0x0009_80C8;
const FILE_STAT_LX_INFORMATION: u32 = 70;
const LX_HAS_UID: u32 = 1;
const LX_HAS_GID: u32 = 2;
const LX_HAS_MODE: u32 = 4;
/// 100 ns intervals between 1601 (the NT epoch) and 1970.
const EPOCH: i64 = 116_444_736_000_000_000;

#[repr(C)]
#[derive(Default)]
struct StatLx {
    file_id: i64,
    creation: i64,
    access: i64,
    write: i64,
    change: i64,
    allocated: i64,
    size: i64,
    attributes: u32,
    tag: u32,
    links: u32,
    access_effective: u32,
    lx_flags: u32,
    uid: u32,
    gid: u32,
    mode: u32,
    major: u32,
    minor: u32,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    pub(crate) fn NtQueryInformationFile(
        file: HANDLE,
        io: *mut IO_STATUS_BLOCK,
        info: *mut c_void,
        len: u32,
        class: u32,
    ) -> NTSTATUS;
    fn NtQueryInformationByName(
        object: *const OBJECT_ATTRIBUTES,
        io: *mut IO_STATUS_BLOCK,
        info: *mut c_void,
        len: u32,
        class: u32,
    ) -> NTSTATUS;
    fn RtlDosPathNameToNtPathName_U_WithStatus(
        dos: *const u16,
        nt: *mut UNICODE_STRING,
        file_part: *mut c_void,
        reserved: *mut c_void,
    ) -> NTSTATUS;
    fn RtlFreeUnicodeString(name: *mut UNICODE_STRING);
}

const OBJ_CASE_INSENSITIVE: u32 = 0x40;
const STATUS_OBJECT_NAME_NOT_FOUND: NTSTATUS = 0xC000_0034_u32 as i32;
const STATUS_OBJECT_PATH_NOT_FOUND: NTSTATUS = 0xC000_003A_u32 as i32;
/// The file is being removed: on Linux its name is gone by now.
const STATUS_DELETE_PENDING: NTSTATUS = 0xC000_0056_u32 as i32;
const STATUS_NOT_IMPLEMENTED: NTSTATUS = 0xC000_0002_u32 as i32;
const STATUS_INVALID_INFO_CLASS: NTSTATUS = 0xC000_0003_u32 as i32;
const STATUS_INVALID_PARAMETER: NTSTATUS = 0xC000_000D_u32 as i32;
const STATUS_INVALID_DEVICE_REQUEST: NTSTATUS = 0xC000_0010_u32 as i32;
const STATUS_NOT_SUPPORTED: NTSTATUS = 0xC000_00BB_u32 as i32;

fn handle(f: &File) -> HANDLE {
    f.as_raw_handle() as HANDLE
}

pub(crate) fn nt(st: NTSTATUS) -> io::Result<()> {
    if st >= 0 {
        Ok(())
    } else {
        // SAFETY: pure code conversion.
        let e = unsafe { RtlNtStatusToDosError(st) };
        Err(io::Error::from_raw_os_error(e as i32))
    }
}

/// Opens the object itself (file, directory or link), without following reparse points.
fn open(path: &Path, access: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(access)
        .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
        .open(path)
}

fn time(t: i64) -> Time {
    let d = (t - EPOCH).max(0);
    Time {
        seg: d / 10_000_000,
        nano: (d % 10_000_000) * 100,
    }
}

/// `stat` of an already-open file, in a single kernel query.
pub fn stat_handle(f: &File) -> io::Result<Stat> {
    read_stat(f).map(|(s, _)| s)
}

/// The `stat` with the NTFS identity (`FileId`) that keys the permissions.
pub fn read_stat(f: &File) -> io::Result<(Stat, u64)> {
    let mut s = StatLx::default();
    // SAFETY: the structure is only integers.
    let mut io: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: valid handle and a buffer of the size of the requested class.
    let status = unsafe {
        NtQueryInformationFile(
            handle(f),
            &mut io,
            (&raw mut s).cast(),
            size_of::<StatLx>() as u32,
            FILE_STAT_LX_INFORMATION,
        )
    };
    if let Err(e) = nt(status) {
        // A share does not know this class: the plain query of every file system.
        s = plain_stat(f).ok_or(e)?;
    }
    let (mut st, id) = to_stat(&s, || read_link_handle(f).map_or(0, |t| t.len() as u64));
    if s.links == 0 && removed(f)
        || s.links == 1
            && s.attributes & ATTR_TEMPORARY != 0
            && crate::hostfs::current_name(f).is_some_and(|p| unnamed(&p))
    {
        st.nlink = 0;
    }
    Ok((st, id))
}

/// Whether no name leads to an open file any more. A file system that counts no links says 0 too.
fn removed(f: &File) -> bool {
    // SAFETY: a structure of integers only.
    let mut info: FILE_STANDARD_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: valid handle and a buffer of the size of the requested class.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle(f),
            FileStandardInfo,
            (&raw mut info).cast(),
            size_of::<FILE_STANDARD_INFO>() as u32,
        )
    };
    ok != 0 && info.DeletePending != 0
}

/// What any file system answers, without the WSL attributes.
fn plain_stat(f: &File) -> Option<StatLx> {
    // SAFETY: a structure of integers only.
    let mut i: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: valid handle and output.
    if unsafe { GetFileInformationByHandle(handle(f), &mut i) } == 0 {
        return None;
    }
    let time = |t: FILETIME| (i64::from(t.dwHighDateTime) << 32) | i64::from(t.dwLowDateTime);
    let join = |high: u32, low: u32| (i64::from(high) << 32) | i64::from(low);
    let size = join(i.nFileSizeHigh, i.nFileSizeLow);
    Some(StatLx {
        file_id: join(i.nFileIndexHigh, i.nFileIndexLow),
        creation: time(i.ftCreationTime),
        access: time(i.ftLastAccessTime),
        write: time(i.ftLastWriteTime),
        change: time(i.ftLastWriteTime),
        allocated: (size + 4095) & !4095,
        size,
        attributes: i.dwFileAttributes,
        links: i.nNumberOfLinks,
        ..StatLx::default()
    })
}

/// `lstat` in one call, without opening the file (about eight times cheaper). `None`: a reparse
/// point, or something this call does not answer, so take the long way.
fn stat_by_name(path: &Path) -> Option<io::Result<Stat>> {
    let (status, s) = ask_name(path)?;
    match status {
        STATUS_OBJECT_NAME_NOT_FOUND | STATUS_OBJECT_PATH_NOT_FOUND => {
            Some(Err(nt(status).expect_err("a failure status")))
        }
        STATUS_DELETE_PENDING => Some(Err(io::ErrorKind::NotFound.into())),
        0.. if s.attributes & ATTR_REPARSE == 0 => Some(Ok(to_stat(&s, || 0).0)),
        _ => None,
    }
}

/// When what the folder at `path` lists last changed, by any program. 0: it is not known, or too
/// recent for a change right after it to have another time.
pub fn listing_time(path: &Path) -> i64 {
    /// The coarsest a file system keeps times: the 2 s of FAT.
    const RESOLUTION: i64 = 2 * 10_000_000;
    let Some((0.., s)) = ask_name(path) else {
        return 0;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| EPOCH + (d.as_nanos() / 100) as i64);
    let settled = s.attributes & ATTR_REPARSE == 0 && s.change < now - RESOLUTION;
    if settled { s.change } else { 0 }
}

/// The size of the file at `path` and when it was last written, as Windows keeps them; of a link,
/// its own.
pub fn size_and_time(path: &Path) -> Option<(u64, u64)> {
    use std::os::windows::fs::MetadataExt;
    if let Some((0.., s)) = ask_name(path) {
        return Some((s.size as u64, s.write as u64));
    }
    let m = std::fs::symlink_metadata(path).ok()?;
    Some((m.file_size(), m.last_write_time()))
}

/// The name the kernel gives `path`, when it only needs its prefix: a drive and names that no rule
/// of Win32 changes.
fn kernel_name(path: &Path) -> Option<Vec<u16>> {
    const PREFIX: &[u8] = br"\??\";
    const DEVICES: [&[u8]; 6] = [b"con", b"prn", b"aux", b"nul", b"com", b"lpt"];
    let text = path.as_os_str().as_encoded_bytes();
    let [drive, b':', b'\\', names @ ..] = text else {
        return None;
    };
    let kept = |name: &[u8]| !matches!(name, [] | [.., b'.' | b' ']);
    let mut last: &[u8] = &[];
    let plain = names.split(|&c| c == b'\\').all(|name| {
        last = name;
        kept(name) && !name.contains(&b'/')
    });
    let device = |name: &[u8]| {
        let first = name.get(..3);
        first.is_some_and(|f| DEVICES.iter().any(|d| f.eq_ignore_ascii_case(d)))
    };
    if !drive.is_ascii_alphabetic() || !plain || device(last) {
        return None;
    }
    let mut name = Vec::with_capacity(PREFIX.len() + text.len());
    name.extend(PREFIX.iter().map(|&c| u16::from(c)));
    if text.is_ascii() {
        name.extend(text.iter().map(|&c| u16::from(c)));
    } else {
        name.extend(path.as_os_str().encode_wide());
    }
    (size_of_val(&name[..]) <= usize::from(u16::MAX)).then_some(name)
}

/// Asks about a name without opening it: the status and the answer.
fn ask_name(path: &Path) -> Option<(NTSTATUS, StatLx)> {
    let mut name = kernel_name(path).or_else(|| translated(path))?;
    let bytes = size_of_val(&name[..]) as u16;
    Some(ask_kernel(&UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: name.as_mut_ptr(),
    }))
}

/// The name the kernel gives any path, by the rules of Win32.
fn translated(path: &Path) -> Option<Vec<u16>> {
    let dos: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut name = UNICODE_STRING {
        Length: 0,
        MaximumLength: 0,
        Buffer: null_mut(),
    };
    // SAFETY: a terminated path; `name` receives a buffer that is freed below.
    let made = unsafe {
        RtlDosPathNameToNtPathName_U_WithStatus(dos.as_ptr(), &mut name, null_mut(), null_mut())
    };
    if made < 0 {
        return None;
    }
    // SAFETY: the buffer made above, of that length in bytes, read before it is freed, once.
    unsafe {
        let text = std::slice::from_raw_parts(name.Buffer, usize::from(name.Length) / 2).to_vec();
        RtlFreeUnicodeString(&mut name);
        Some(text)
    }
}

fn ask_kernel(name: &UNICODE_STRING) -> (NTSTATUS, StatLx) {
    let object = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: null_mut(),
        ObjectName: name,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: std::ptr::null(),
        SecurityQualityOfService: std::ptr::null(),
    };
    let mut s = StatLx::default();
    // SAFETY: the structure is only integers.
    let mut io: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: the name and the buffers live across the call.
    let status = unsafe {
        NtQueryInformationByName(
            &object,
            &mut io,
            (&raw mut s).cast(),
            size_of::<StatLx>() as u32,
            FILE_STAT_LX_INFORMATION,
        )
    };
    (status, s)
}

/// The status and the attributes of a name, asked without opening it. `None`: the file system does
/// not answer that.
pub(crate) fn attributes_by_name(object: &OBJECT_ATTRIBUTES) -> Option<(i32, u32)> {
    let mut s = StatLx::default();
    // SAFETY: the structure is only integers.
    let mut io: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: the caller's object and the buffers live across the call.
    let status = unsafe {
        NtQueryInformationByName(
            object,
            &mut io,
            (&raw mut s).cast(),
            size_of::<StatLx>() as u32,
            FILE_STAT_LX_INFORMATION,
        )
    };
    let unknown = matches!(
        status,
        STATUS_INVALID_PARAMETER
            | STATUS_NOT_SUPPORTED
            | STATUS_INVALID_INFO_CLASS
            | STATUS_NOT_IMPLEMENTED
            | STATUS_INVALID_DEVICE_REQUEST
    );
    (!unknown).then_some((status, s.attributes))
}

/// The name is certainly not there (asked in one cheap call).
pub fn missing(path: &Path) -> bool {
    matches!(stat_by_name(path), Some(Err(e)) if e.kind() == io::ErrorKind::NotFound)
}

/// The guest's `stat` of what Windows reports, and the `FileId`.
fn to_stat(s: &StatLx, link_size: impl FnOnce() -> u64) -> (Stat, u64) {
    let link = s.attributes & ATTR_REPARSE != 0
        && matches!(s.tag, TAG_LX_SYMLINK | TAG_SYMLINK | TAG_MOUNT_POINT);
    let dir = !link && s.attributes & ATTR_DIRECTORY != 0;
    let (kind, perm) = if link {
        (super::meta::S_IFLNK, 0o777)
    } else if dir {
        (super::meta::S_IFDIR, 0o755)
    } else if s.lx_flags & LX_HAS_MODE != 0
        && matches!(s.mode & super::meta::S_IFMT, 0o140000 | 0o010000)
    {
        // AF_UNIX socket node (created by bind) or FIFO.
        (s.mode & super::meta::S_IFMT, 0o755)
    } else {
        // Windows has no execute bit: without $LXMOD, every file is executable.
        (super::meta::S_IFREG, 0o755)
    };
    let perm = if s.lx_flags & LX_HAS_MODE != 0 {
        s.mode & 0o7777
    } else {
        perm
    };
    // The virtual table wins over the WSL EA.
    let reg = super::permissions::query(s.file_id as u64);
    let (kind, perm) = match reg.filter(|r| r.has(permissions::HAS_MODE)) {
        Some(r) => {
            let t = r.mode & super::meta::S_IFMT;
            let special = matches!(t, 0o140000 | 0o010000) && !link && !dir;
            (if special { t } else { kind }, r.mode & 0o7777)
        }
        None => (kind, perm),
    };
    let size = if link {
        link_size()
    } else if dir {
        4096
    } else {
        s.size as u64
    };
    let uid = match reg.filter(|r| r.has(permissions::HAS_UID)) {
        Some(r) => r.uid,
        None if s.lx_flags & LX_HAS_UID != 0 => s.uid,
        None => 0,
    };
    let gid = match reg.filter(|r| r.has(permissions::HAS_GID)) {
        Some(r) => r.gid,
        None if s.lx_flags & LX_HAS_GID != 0 => s.gid,
        None => 0,
    };
    let st = Stat {
        dev: 1,
        mode: kind | perm,
        nlink: u64::from(s.links.max(1)),
        uid,
        gid,
        size,
        // The whole FileId: neighbor records differ only in the low bit.
        ino: (s.file_id as u64).max(1),
        rdev: 0,
        blocks: if dir {
            8
        } else {
            (s.allocated as u64).div_ceil(512)
        },
        atime: time(s.access),
        mtime: time(s.write),
        ctime: time(s.change),
    };
    (st, s.file_id as u64)
}

/// `lstat` of a host path.
pub fn stat(path: &Path) -> io::Result<Stat> {
    if let Some(r) = stat_by_name(path) {
        return r;
    }
    stat_handle(
        &open(path, FILE_READ_ATTRIBUTES | FILE_READ_EA)
            .or_else(|_| open(path, FILE_READ_ATTRIBUTES))?,
    )
}

/// Creates a new file (fails if it already exists) whose attributes can also be read.
pub fn create_new(path: &Path) -> io::Result<File> {
    create_new_for(path, GENERIC_WRITE, 0)
}

/// What a descriptor may do with a new file.
pub enum Use {
    Read,
    Write { read: bool, append: bool },
}

/// The same, with the handle a descriptor keeps. It is never opened again by the name, which
/// another process may have taken away by then, or given to a file of its own.
pub fn create_new_to(path: &Path, what: &Use, custom_flags: u32) -> io::Result<File> {
    let access = match what {
        Use::Read => GENERIC_READ,
        Use::Write { read, append } => {
            let write = if *append {
                // As the standard library does it: without the right to write anywhere else.
                FILE_GENERIC_WRITE & !FILE_WRITE_DATA
            } else {
                GENERIC_WRITE
            };
            write | if *read { GENERIC_READ } else { 0 }
        }
    };
    create_new_for(path, access, custom_flags)
}

fn create_new_for(path: &Path, access: u32, custom_flags: u32) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .access_mode(access | FILE_READ_ATTRIBUTES | FILE_READ_EA)
        .custom_flags(custom_flags)
        .open(path)
}

/// Creates the file of an `O_TMPFILE` under the name `path`, which goes with its last handle.
pub fn create_unnamed(path: &Path, what: &Use, custom_flags: u32) -> io::Result<File> {
    let mut access = DELETE;
    if let Use::Write { read, append } = what {
        access |= if *append {
            FILE_GENERIC_WRITE & !FILE_WRITE_DATA
        } else {
            GENERIC_WRITE
        };
        access |= if *read { GENERIC_READ } else { 0 };
    }
    let flags = FILE_FLAG_DELETE_ON_CLOSE | ATTR_TEMPORARY;
    create_new_for(path, access, custom_flags | flags)
}

/// A place in the folder `top` for a file with no name for the guest. `nameable`: `linkat` may
/// give it one.
pub fn unnamed_place(top: &Path, nameable: bool) -> std::path::PathBuf {
    renames::hidden_name(top, if nameable { 't' } else { 'x' })
}

/// Whether `path` is one of those.
pub fn unnamed(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with(renames::HIDDEN))
}

pub fn may_be_named(path: &Path) -> bool {
    path.file_name().is_some_and(|n| {
        n.to_string_lossy()
            .strip_prefix(renames::HIDDEN)
            .is_some_and(|n| n.starts_with('t'))
    })
}

/// Gives the name `to`, which nothing may have, to the file `f` that is kept at `place`.
pub fn give_name(f: &File, place: &Path, to: &Path) -> io::Result<()> {
    crate::hostfs::hard_link(place, to)?;
    // From here on it has a name, even if this process ends. The place is then given up: the
    // rename to another name of the same file leaves only that one.
    if renames::stay(f).is_ok() && crate::hostfs::rename_folder(place, to, true).is_err() {
        let _ = crate::hostfs::remove_file(place);
    }
    let _ = renames::not_temporary(f);
    Ok(())
}

/// Opens only to read the identity and state (the `stat`).
fn open_identity(path: &Path) -> io::Result<File> {
    open(path, FILE_READ_ATTRIBUTES | FILE_READ_EA).or_else(|_| open(path, FILE_READ_ATTRIBUTES))
}

/// Records the mode (with the type) of a newly created file, opened with `FILE_READ_ATTRIBUTES`.
/// The Windows default (file 0755) generates no record.
pub fn write_mode(path: &Path, f: &File, mode: u32) -> io::Result<()> {
    if mode == super::meta::S_IFREG | 0o755 {
        return Ok(());
    }
    let (_, id) = read_stat(f)?;
    permissions::define(path, id, Some(mode), None, None);
    Ok(())
}

/// Like `write_mode`, and also the owner and group: the file coming from the overlay layer.
pub fn write_attributes(path: &Path, f: &File, mode: u32, uid: u32, gid: u32) -> io::Result<()> {
    let (_, id) = read_stat(f)?;
    let m = (mode != super::meta::S_IFREG | 0o755).then_some(mode);
    let (u, g) = ((uid != 0).then_some(uid), (gid != 0).then_some(gid));
    if m.is_some() || u.is_some() || g.is_some() {
        permissions::define(path, id, m, u, g);
    }
    Ok(())
}

/// chmod: stores the full mode (with the type, like WSL).
pub fn change_mode(path: &Path, perm: u32) -> io::Result<()> {
    let f = open_identity(path)?;
    let (current, id) = read_stat(&f)?;
    let mode = (current.mode & super::meta::S_IFMT) | (perm & 0o7777);
    permissions::define(path, id, Some(mode), None, None);
    Ok(())
}

/// chown: `u32::MAX` keeps the value.
pub fn change_owner(path: &Path, uid: u32, gid: u32) -> io::Result<()> {
    let f = open_identity(path)?;
    let (_, id) = read_stat(&f)?;
    let new = |v: u32| (v != u32::MAX).then_some(v);
    permissions::define(path, id, None, new(uid), new(gid));
    Ok(())
}

/// utimensat: `None` keeps the time.
pub fn change_times(path: &Path, atime: Option<Time>, mtime: Option<Time>) -> io::Result<()> {
    set_times(&open(path, FILE_WRITE_ATTRIBUTES)?, atime, mtime)
}

/// The same on the file `f` is open on, whatever its name is now.
pub fn change_times_of(f: &File, atime: Option<Time>, mtime: Option<Time>) -> io::Result<()> {
    // SAFETY: a valid handle; the result is a new handle or the invalid one.
    let h = unsafe {
        ReOpenFile(
            handle(f),
            FILE_WRITE_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            BACKUP_SEMANTICS,
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the handle just opened, owned by the File from here.
    set_times(&unsafe { File::from_raw_handle(h.cast()) }, atime, mtime)
}

fn set_times(f: &File, atime: Option<Time>, mtime: Option<Time>) -> io::Result<()> {
    let mut t = std::fs::FileTimes::new();
    if let Some(a) = atime {
        t = t.set_accessed(a.for_system());
    }
    if let Some(m) = mtime {
        t = t.set_modified(m.for_system());
    }
    f.set_times(t)
}

/// Synchronous DeviceIoControl; returns the output bytes.
fn control(f: &File, code: u32, input: &[u8], output: &mut [u8]) -> io::Result<usize> {
    let mut n = 0u32;
    // SAFETY: consistent buffers and sizes; synchronous call.
    let ok = unsafe {
        DeviceIoControl(
            handle(f),
            code,
            input.as_ptr().cast(),
            input.len() as u32,
            output.as_mut_ptr().cast(),
            output.len() as u32,
            &mut n,
            null_mut(),
        )
    };
    if ok == 0 {
        let e = io::Error::last_os_error();
        // A less privileged AppContainer is refused every file system control.
        if e.kind() == io::ErrorKind::PermissionDenied && crate::hostfs::remote() {
            return crate::hostfs::control(f, code, input, output);
        }
        Err(e)
    } else {
        Ok(n as usize)
    }
}

/// Creates a symbolic link pointing to `target` (guest path, stored as is). In the folders of the
/// loader itself it is never one Windows would follow: nothing looks for those there.
pub fn create_link(path: &Path, target: &str, limit: &Path) -> io::Result<()> {
    if !crate::hostfs::own(path) && create_link_native(path, target, limit)? {
        return Ok(());
    }
    create_link_lx(path, target)
}

fn create_link_lx(path: &Path, target: &str) -> io::Result<()> {
    let f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(path)?;
    // REPARSE_DATA_BUFFER: tag, size, reserved; LX data: version 2 + target in UTF-8.
    let mut buf = Vec::with_capacity(12 + target.len());
    buf.extend_from_slice(&TAG_LX_SYMLINK.to_le_bytes());
    buf.extend_from_slice(&((4 + target.len()) as u16).to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&2u32.to_le_bytes());
    buf.extend_from_slice(target.as_bytes());
    let r = control(&f, FSCTL_SET_REPARSE_POINT, &buf, &mut []);
    drop(f);
    if let Err(e) = r {
        let _ = crate::hostfs::remove_file(path);
        return Err(e);
    }
    Ok(())
}

/// Whether `path` is a native link to a directory such as [`create_link`] makes. It is a directory
/// for NTFS: it can have no second name.
pub fn single_name_link(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    let Ok(f) = open(path, FILE_READ_ATTRIBUTES) else {
        return false;
    };
    let mut buf = vec![0u8; 16 << 10];
    f.metadata()
        .is_ok_and(|m| m.file_attributes() & ATTR_DIRECTORY != 0)
        && control(&f, FSCTL_GET_REPARSE_POINT, &[], &mut buf).is_ok_and(|n| n >= SYMLINK_BASE)
        && buf[0..4] == TAG_SYMLINK.to_le_bytes()
        && buf[16] & SYMLINK_FLAG_RELATIVE as u8 != 0
}

/// A second name, `b`, for the link `a` that [`single_name_link`] is true of: the link becomes one
/// of the LX format, which is a file. `top`: the top of their volume. There is a moment in which
/// `a` has nothing.
pub fn link_to_link(a: &Path, b: &Path, top: &Path) -> io::Result<()> {
    let (was, target) = (stat(a)?, read_link(a)?);
    let new = renames::hidden_name(top, 's');
    let creation = permissions::Creation::start();
    create_link_lx(&new, &target)?;
    creation.named();
    let r = change_owner(&new, was.uid, was.gid)
        .and_then(|()| change_times(&new, Some(was.atime), Some(was.mtime)))
        .and_then(|()| crate::hostfs::hard_link(&new, b));
    if let Err(e) = r {
        let _ = crate::hostfs::remove_file(&new);
        return Err(e);
    }
    if let Err(e) = crate::hostfs::exchange(a, &new, top) {
        let _ = crate::hostfs::remove_file(b);
        let _ = crate::hostfs::remove_file(&new);
        return Err(e);
    }
    // The old link, for Windows a directory.
    crate::hostfs::remove_dir(&new)
}

/// Target text (the guest's) as the native Windows link stores it.
fn to_windows(target: &str) -> String {
    target
        .split('/')
        .map(super::name_host)
        .collect::<Vec<_>>()
        .join("\\")
}

fn from_windows(target: &str) -> String {
    target
        .split('\\')
        .map(super::host_name)
        .collect::<Vec<_>>()
        .join("/")
}

/// Tries the native link. `Ok(false)` means "when in doubt, no": the caller uses the LX format.
/// `limit` is the folder the guest sees as root (or the volume), which the target does not leave.
fn create_link_native(path: &Path, target: &str, limit: &Path) -> io::Result<bool> {
    if target.is_empty() || target.starts_with('/') || from_windows(&to_windows(target)) != target {
        return Ok(false);
    }
    let Some(parent) = path.parent() else {
        return Ok(false);
    };
    let win = to_windows(target);
    let destination = parent.join(&win);
    let (Ok(real), Ok(parent_real), Ok(lim)) = (
        crate::hostfs::canonicalize(&destination),
        crate::hostfs::canonicalize(parent),
        crate::hostfs::canonicalize(limit),
    ) else {
        return Ok(false);
    };
    // Windows resolves the target at creation time; outside the volume or root the LX format is used.
    if !real.starts_with(&lim) || real.components().next() != parent_real.components().next() {
        return Ok(false);
    }
    // Refused without Developer Mode or the link privilege: the LX format needs neither.
    let dir = crate::hostfs::is_dir(&real);
    let made = crate::hostfs::symlink_native(path, &win, dir);
    crate::trace!("native link to {win} (a directory: {dir}): {made:?}");
    Ok(made.is_ok())
}

/// Print name (the text) of a native link: Linux `readlink`.
const SYMLINK_BASE: usize = 20;

fn read_link_native(buf: &[u8]) -> Option<String> {
    let u16_em = |i: usize| {
        buf.get(i..i + 2)
            .map(|b| usize::from(u16::from_le_bytes([b[0], b[1]])))
    };
    // 8-byte header + offsets/sizes of 4 fields (+ flags in a symlink); the text comes after.
    let (so, sl, po, pl) = (u16_em(8)?, u16_em(10)?, u16_em(12)?, u16_em(14)?);
    let base = if buf.starts_with(&TAG_MOUNT_POINT.to_le_bytes()) {
        16
    } else {
        SYMLINK_BASE
    };
    let (off, len) = if pl > 0 { (po, pl) } else { (so, sl) };
    let bytes = buf.get(base + off..base + off + len)?;
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let t = String::from_utf16_lossy(&units);
    let t = t.strip_prefix(r"\??\").unwrap_or(&t);
    let relative = base == SYMLINK_BASE
        && u32::from_le_bytes(buf.get(16..20)?.try_into().ok()?) & SYMLINK_FLAG_RELATIVE != 0;
    Some(if relative {
        from_windows(t)
    } else {
        super::guest_of_host(t)
    })
}

fn read_link_handle(f: &File) -> io::Result<String> {
    let mut buf = vec![0u8; 16 << 10];
    let n = control(f, FSCTL_GET_REPARSE_POINT, &[], &mut buf)?;
    if (n >= SYMLINK_BASE && buf[0..4] == TAG_SYMLINK.to_le_bytes())
        || (n >= 16 && buf[0..4] == TAG_MOUNT_POINT.to_le_bytes())
    {
        return read_link_native(&buf[..n]).ok_or_else(|| io::ErrorKind::InvalidData.into());
    }
    if n < 12 || buf[0..4] != TAG_LX_SYMLINK.to_le_bytes() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let len = usize::from(u16::from_le_bytes([buf[4], buf[5]]));
    let end = (8 + len).min(n);
    Ok(String::from_utf8_lossy(&buf[12..end]).into_owned())
}

/// Target of a symbolic link; error if `path` is not one.
pub fn read_link(path: &Path) -> io::Result<String> {
    read_link_handle(&open(path, FILE_READ_ATTRIBUTES)?)
}

/// Zeroes [off, off+n), returning the blocks to the disk. Fails on a mapped file.
pub fn punch(path: &Path, off: u64, n: u64) -> io::Result<()> {
    punch_open(&open(path, GENERIC_READ | GENERIC_WRITE)?, off, n)
}

/// Like `punch`, on a handle already opened for writing.
pub fn punch_open(f: &File, off: u64, n: u64) -> io::Result<()> {
    control(f, FSCTL_SET_SPARSE, &[], &mut [])?;
    let mut range = [0u8; 16];
    range[0..8].copy_from_slice(&off.to_le_bytes());
    range[8..16].copy_from_slice(&(off + n).to_le_bytes());
    control(f, FSCTL_SET_ZERO_DATA, &range, &mut []).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_for_the_kernel_is_the_one_windows_makes() {
        for (path, short) in [
            (r"C:\a\b.c\d e", true),
            ("d:\\a\\\u{e9}\\\u{1f600}", true),
            (r"C:\nul\console\a", true),
            (r"C:\", false),
            (r"C:", false),
            (r"C:a", false),
            (r"C:\a\", false),
            (r"C:\a\.\b", false),
            (r"C:\a\..\b", false),
            (r"C:\a.\b", false),
            (r"C:\a ", false),
            (r"C:\a/b", false),
            (r"C:\a\NUL", false),
            (r"C:\a\com1.txt", false),
            (r"\\server\share\a", false),
            (r"\\?\C:\a", false),
            ("a", false),
        ] {
            let path = Path::new(path);
            let made = kernel_name(path);
            assert_eq!(made.is_some(), short, "{path:?}");
            if short {
                assert_eq!(made, translated(path), "{path:?}");
            }
        }
    }

    #[test]
    fn the_one_call_stat_says_what_the_open_one_does() {
        let dir = Path::new("target/tmp/stat-by-name");
        std::fs::create_dir_all(dir).unwrap();
        let file = dir.join("file");
        std::fs::write(&file, b"1234").unwrap();
        for path in [dir, &file] {
            let path = std::path::absolute(path).unwrap();
            let quick = stat_by_name(&path).expect("answered").unwrap();
            let long =
                stat_handle(&open(&path, FILE_READ_ATTRIBUTES | FILE_READ_EA).unwrap()).unwrap();
            assert_eq!(
                (quick.mode, quick.size, quick.ino, quick.nlink),
                (long.mode, long.size, long.ino, long.nlink)
            );
        }
        for gone in ["nothing", "nothing/inside"] {
            assert!(missing(&std::path::absolute(dir.join(gone)).unwrap()));
        }
        assert!(!missing(&std::path::absolute(&file).unwrap()));
    }
}
