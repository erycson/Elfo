//! The loader's access to the host disk. Outside the AppContainer each call goes straight to Windows
//! (`std::fs`). Inside it, the guest's token has no access to any user folder, and
//! whoever opens is the broker, the loader's parent process: the child asks over a pair of inherited pipes, the
//! parent checks that the path is inside a declared volume, opens it and hands over the handle through
//! `DuplicateHandle`. From then on `ReadFile`/`WriteFile`/mapping belong to the child, directly, without
//! going through the parent.
//!
//! Volumes skip the broker: the parent gives each one an ACE for a capability in the guest's token
//! ([`crate::acl`]), so the child opens what is in them itself. It still asks the broker when Windows
//! says no (something moved into the volume, a file system without permissions); the broker then
//! adds the missing ACE, so the next access is direct.
//!
//! Each guest process has its own channel (its threads take turns on it). On fork the parent
//! asks the broker for a new channel before the clone and the child starts using it (`in_child`).

use crate::renames;
use std::cell::Cell;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE,
    HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateSymbolicLinkW, FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdType, GetFinalPathNameByHandleW, MoveFileExW,
    OpenFileById, SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE,
};
use windows_sys::Win32::System::IO::{DeviceIoControl, IO_STATUS_BLOCK};
use windows_sys::Win32::System::JobObjects::IsProcessInJob;
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessId, OpenProcess, PROCESS_DUP_HANDLE,
    PROCESS_QUERY_LIMITED_INFORMATION,
};

const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_PATH_NOT_FOUND: i32 = 3;
const ERROR_ACCESS: i32 = 5;
const ERROR_INVALID_PARAMETER: i32 = 87;
const ERROR_INVALID: i32 = 87;

const OP_OI: u8 = 1;
const OP_OPEN: u8 = 2;
const OP_CREATE_DIR: u8 = 3;
const OP_CREATE_DIR_ALL: u8 = 4;
const OP_REMOVE_FILE: u8 = 5;
const OP_REMOVE_DIR: u8 = 6;
const OP_RENAME: u8 = 7;
const OP_LINK: u8 = 8;
const OP_RENAME_NEW: u8 = 28;
const OP_FOLDER: u8 = 29;
const OP_FOLDER_NEW: u8 = 30;
const OP_FOLDER_IN_USE: u8 = 31;
const OP_FOLDER_IN_USE_NEW: u8 = 32;
const OP_EXCHANGE: u8 = 33;
const OP_ASIDE: u8 = 61;
const OP_RECOVER: u8 = 60;
const OP_NAME: u8 = 34;
const OP_SYMBOLIC: u8 = 9;
const OP_LE_DIR: u8 = 10;
const OP_CANONICAL: u8 = 11;
const OP_INFO: u8 = 12;
const OP_NEW_CHANNEL: u8 = 13;
const OP_SOCKET: u8 = 14;
const OP_MACHINE: u8 = 24;
const OP_GUI: u8 = 15;
const OP_SCANNED: u8 = 16;
const OP_CONTROL: u8 = 17;
const OP_AUDIO: u8 = 18;
const OP_INPUT: u8 = 19;
const OP_NFS: u8 = 20;
const OP_HOOK: u8 = 27;
const OP_ECHO: u8 = 25;
const OP_SOCKETS: u8 = 26;

/// The file system controls the broker does for a guest, which a less privileged AppContainer
/// is refused: reading and writing a link, marking a file sparse and freeing a range of it.
const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00A8;
const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
const FSCTL_SET_ZERO_DATA: u32 = 0x0009_80C8;
/// The only reparse point the broker writes: a WSL link, which Windows never follows.
const TAG_LX_SYMLINK: u32 = 0xA000_001D;
const ERROR_NOT_REPARSE: i32 = 4390;
const ERROR_LONG_NAME: i32 = 206;
const CONTROL_MAX: usize = 64 << 10;

// ───────────────────────────── guest side ─────────────────────────────

/// A guest process's channel to the broker.
struct Channel {
    req: File,
    rep: File,
    kept: Vec<u8>,
    /// Answers still to be read, of requests nobody waited for: the hello, and then the spare.
    hello: bool,
    asked: bool,
    /// A channel made ahead for the next child.
    spare: Option<(usize, usize)>,
}

impl Channel {
    /// Over two pipes the broker made, which no child is to inherit.
    ///
    /// # Safety
    /// The handles are open and belong to nobody else.
    unsafe fn new(req: usize, rep: usize) -> Channel {
        // SAFETY: the caller guarantees the handles.
        unsafe {
            SetHandleInformation(req as HANDLE, HANDLE_FLAG_INHERIT, 0);
            SetHandleInformation(rep as HANDLE, HANDLE_FLAG_INHERIT, 0);
            Channel {
                req: File::from_raw_handle(req as _),
                rep: File::from_raw_handle(rep as _),
                kept: Vec::new(),
                hello: false,
                asked: false,
                spare: None,
            }
        }
    }

    /// Says whose channel it is, which has to come first. The broker answers in order, so there is
    /// no need to wait.
    fn greet(&mut self) {
        let mut m = Msg::new(OP_OI);
        m.u32(std::process::id());
        self.hello = frame_write(&mut self.req, &m.0).is_ok();
    }

    /// Reads the answers that nobody waited for.
    fn settle(&mut self) -> io::Result<()> {
        if std::mem::take(&mut self.hello) {
            frame_le(&mut self.rep, &mut self.kept)?;
        }
        if std::mem::take(&mut self.asked) {
            self.spare = body(frame_le(&mut self.rep, &mut self.kept)?)
                .ok()
                .map(|r| handles(&r));
        }
        Ok(())
    }
}

/// The two handles in the answer to `OP_NEW_CHANNEL`.
fn handles(answer: &[u8]) -> (usize, usize) {
    let mut l = Reader::new(answer);
    (l.u64() as usize, l.u64() as usize)
}

static REMOTE: AtomicBool = AtomicBool::new(false);
static CHANNEL: Mutex<Option<Channel>> = Mutex::new(None);
/// The AppContainer profile folder: the token itself has access to it, without going through the broker.
static LOCAL: OnceLock<PathBuf> = OnceLock::new();

/// The volumes the token reaches by itself: the folder of anonymous volumes (empty if the
/// container has no capability for them), then the granted folders, separated by `|`.
pub const VAR_GRANTED: &str = "ELFO_GRANTED";
static GRANTED: OnceLock<(String, Vec<String>)> = OnceLock::new();

/// Turns on remote mode in the AppContainer child, with the channel inherited from the broker.
pub fn link_remote(req: usize, rep: usize, local: PathBuf) {
    // SAFETY: the handles were inherited from the broker into this process and are ours alone.
    let c = unsafe { Channel::new(req, rep) };
    let _ = LOCAL.set(local);
    let list = std::env::var(VAR_GRANTED).unwrap_or_default();
    let mut list = list.split('|');
    let anonymous = list.next().unwrap_or("").to_string();
    let folders = list.filter(|f| !f.is_empty()).map(str::to_string).collect();
    let _ = GRANTED.set((anonymous, folders));
    *CHANNEL.lock().expect("channel") = Some(c);
    REMOTE.store(true, Ordering::Release);
    let mut m = Msg::new(OP_OI);
    m.u32(std::process::id());
    let _ = call(&m);
}

pub fn remote() -> bool {
    REMOTE.load(Ordering::Acquire)
}

fn local(p: &Path) -> bool {
    !remote() || LOCAL.get().is_some_and(|d| p.starts_with(d))
}

/// Whether the token itself may reach `p`: the profile folder or a granted volume.
fn reach(p: &Path) -> bool {
    if local(p) {
        return true;
    }
    let Some((anonymous, folders)) = GRANTED.get() else {
        return false;
    };
    // `..` would leave the folder that the prefix shows.
    if p.components().any(|c| c == std::path::Component::ParentDir) {
        return false;
    }
    let p = key(p);
    folders.iter().any(|f| inside(&p, f))
        || !anonymous.is_empty() && anonymous_name(&p, anonymous).is_some()
}

/// Runs `f` in this process if the token may reach the paths. `None`: ask the broker.
fn direct<T>(reach: bool, f: impl FnOnce() -> io::Result<T>) -> Option<io::Result<T>> {
    if !reach {
        return None;
    }
    match f() {
        Err(e) if remote() && e.raw_os_error() == Some(ERROR_ACCESS) => None,
        r => Some(r),
    }
}

/// One call to the broker: returns the response body or the Windows error.
fn call(m: &Msg) -> io::Result<Vec<u8>> {
    let mut g = CHANNEL.lock().expect("channel");
    let c = g
        .as_mut()
        .ok_or_else(|| io::Error::from_raw_os_error(ERROR_ACCESS))?;
    let start = crate::trace::start();
    let r = call_on(c, m);
    crate::trace::request_done(m.0[0], start);
    r
}

fn call_on(c: &mut Channel, m: &Msg) -> io::Result<Vec<u8>> {
    c.settle()?;
    frame_write(&mut c.req, &m.0)?;
    body(frame_le(&mut c.rep, &mut c.kept)?)
}

/// What the broker answered: a body or a Windows error.
fn body(resp: Vec<u8>) -> io::Result<Vec<u8>> {
    match resp.split_first() {
        Some((0, body)) => Ok(body.to_vec()),
        Some((_, e)) if e.len() >= 4 => Err(io::Error::from_raw_os_error(i32::from_le_bytes([
            e[0], e[1], e[2], e[3],
        ]))),
        _ => Err(io::Error::from_raw_os_error(ERROR_INVALID)),
    }
}

/// Before the fork: a new channel for the child, the spare or one asked for now. Returns the
/// handles (already inheritable).
pub fn child_channel() -> Option<(usize, usize)> {
    if !remote() {
        return None;
    }
    let mut g = CHANNEL.lock().expect("channel");
    let c = g.as_mut()?;
    c.settle().ok()?;
    if let Some(spare) = c.spare.take() {
        return Some(spare);
    }
    call_on(c, &Msg::new(OP_NEW_CHANNEL))
        .ok()
        .map(|r| handles(&r))
}

/// The process forked before, so it is worth having the next child's channel ready.
static FORKED: AtomicBool = AtomicBool::new(false);

/// In the fork child: switches to the new channel and drops the parent's.
pub fn in_child(new: Option<(usize, usize)>) {
    let Some((req, rep)) = new else { return };
    // The mutex may have been left locked by a thread that no longer exists here.
    // SAFETY: only this thread exists in the child; the old contents are abandoned without closing the
    // parent's channel (`forget` stops Drop from closing handles the parent still uses).
    unsafe {
        let p = (&raw const CHANNEL).cast_mut();
        std::ptr::write(p, Mutex::new(None));
    }
    FORKED.store(false, Ordering::Relaxed);
    crate::trace::in_child();
    // SAFETY: handles created by the broker in this process (inherited by the clone).
    let mut c = unsafe { Channel::new(req, rep) };
    c.greet();
    *CHANNEL.lock().expect("channel") = Some(c);
}

/// In the parent, after the clone: the new channel already belongs to the child.
pub fn release_child_channel(new: Option<(usize, usize)>) {
    if let Some((a, b)) = new {
        // SAFETY: handles created for the child in this call; the parent does not use them.
        unsafe {
            CloseHandle(a as HANDLE);
            CloseHandle(b as HANDLE);
        }
        if FORKED.swap(true, Ordering::Relaxed)
            && let Some(c) = CHANNEL.lock().expect("channel").as_mut()
            && c.spare.is_none()
            && !c.asked
        {
            let m = Msg::new(OP_NEW_CHANNEL);
            c.asked = frame_write(&mut c.req, &m.0).is_ok();
        }
    }
}

/// A published socket made by the broker outside the AppContainer (see
/// [`crate::files::socket::socket_outside`]): a socket handle of this process.
pub fn socket_outside(at: &[u8], udp: bool, v6only: bool, shared: bool) -> io::Result<usize> {
    let mut m = Msg::new(OP_SOCKET);
    m.u8(u8::from(udp) | u8::from(v6only) << 1 | u8::from(shared) << 2);
    for &b in at {
        m.u8(b);
    }
    let r = call(&m)?;
    Ok(Reader::new(&r).u64() as usize)
}

/// A socket connected to a program of this machine at the host `sockaddr` `to`, made by the
/// broker: the AppContainer's own cannot leave its loopback isolation.
pub fn socket_to_machine(to: &[u8], udp: bool) -> io::Result<usize> {
    let mut m = Msg::new(OP_MACHINE);
    m.u8(u8::from(udp));
    for &b in to {
        m.u8(b);
    }
    let r = call(&m)?;
    Ok(Reader::new(&r).u64() as usize)
}

/// An echo request sent by the broker, since an AppContainer may not use Windows' ICMP
/// functions (see [`crate::files::socket::icmp`]). It waits for the answer on a channel of its
/// own, so that nothing else waits behind it.
pub fn echo(request: &[u8]) -> io::Result<Vec<u8>> {
    apart(OP_ECHO, request)
}

/// A request about an OCI hook (see [`crate::oci_hooks::serve`]). A Windows hook may take long,
/// so it too waits on a channel of its own.
pub fn hook(request: &[u8]) -> io::Result<Vec<u8>> {
    apart(OP_HOOK, request)
}

/// A request on a channel made for it alone.
fn apart(op: u8, request: &[u8]) -> io::Result<Vec<u8>> {
    let (req, rep) = child_channel().ok_or_else(|| io::Error::from_raw_os_error(ERROR_ACCESS))?;
    // SAFETY: handles the broker made in this process for this call alone.
    let mut c = unsafe { Channel::new(req, rep) };
    c.greet();
    let mut m = Msg::new(op);
    m.0.extend_from_slice(request);
    // The answer may be long in coming, and a fork must not wait for it.
    crate::threads::run_blocking(|| call_on(&mut c, &m))
}

/// Windows' sockets, for a container that shares the machine's network
/// (see [`crate::files::socket::table::packed`]).
pub fn windows_sockets() -> io::Result<Vec<u8>> {
    call(&Msg::new(OP_SOCKETS))
}

/// Says that the code at `at` of the image is not known, for the loader outside to scan it and keep
/// what is there ([`crate::scans::stored`]).
pub fn scanned(at: u64, len: u64, file_at: u64) {
    if remote() {
        let mut m = Msg::new(OP_SCANNED);
        m.u64(at);
        m.u64(len);
        m.u64(file_at);
        let _ = call(&m);
    }
}

/// A request of the compositor to the window server (see [`crate::gui::host`]).
pub fn gui(request: &[u8]) -> io::Result<Vec<u8>> {
    let mut m = Msg::new(OP_GUI);
    for &b in request {
        m.u8(b);
    }
    call(&m)
}

/// A request of the sound server to Windows (see [`crate::audio::host`]).
pub fn audio(request: &[u8]) -> io::Result<Vec<u8>> {
    let mut m = Msg::new(OP_AUDIO);
    for &b in request {
        m.u8(b);
    }
    call(&m)
}

/// A request about the game controllers (see [`crate::input::host`]).
pub fn input(request: &[u8]) -> io::Result<Vec<u8>> {
    let mut m = Msg::new(OP_INPUT);
    for &b in request {
        m.u8(b);
    }
    call(&m)
}

/// A request on a mounted NFS volume (see [`crate::nfs::host`]).
pub fn nfs(request: &[u8]) -> io::Result<Vec<u8>> {
    let mut m = Msg::new(OP_NFS);
    m.0.extend_from_slice(request);
    call(&m)
}

/// Like `OpenOptions` (with the Windows part), but opened by the broker when needed.
#[derive(Clone, Default)]
pub struct Open {
    read: bool,
    write: bool,
    append: bool,
    truncate: bool,
    create: bool,
    create_new: bool,
    access: Option<u32>,
    flags: u32,
    share: Option<u32>,
}

impl Open {
    /// Same name as the standard library's `OpenOptions`.
    pub fn new() -> Open {
        Open::default()
    }
    pub fn read(&mut self, v: bool) -> &mut Open {
        self.read = v;
        self
    }
    pub fn write(&mut self, v: bool) -> &mut Open {
        self.write = v;
        self
    }
    pub fn append(&mut self, v: bool) -> &mut Open {
        self.append = v;
        self
    }
    pub fn truncate(&mut self, v: bool) -> &mut Open {
        self.truncate = v;
        self
    }
    pub fn create(&mut self, v: bool) -> &mut Open {
        self.create = v;
        self
    }
    pub fn create_new(&mut self, v: bool) -> &mut Open {
        self.create_new = v;
        self
    }
    pub fn access_mode(&mut self, v: u32) -> &mut Open {
        self.access = Some(v);
        self
    }
    pub fn custom_flags(&mut self, v: u32) -> &mut Open {
        self.flags = v;
        self
    }
    pub fn share_mode(&mut self, v: u32) -> &mut Open {
        self.share = Some(v);
        self
    }

    fn std(&self) -> OpenOptions {
        let mut o = OpenOptions::new();
        o.read(self.read)
            .write(self.write)
            .append(self.append)
            .truncate(self.truncate)
            .create(self.create)
            .create_new(self.create_new)
            .custom_flags(self.flags);
        if let Some(a) = self.access {
            o.access_mode(a);
        }
        if let Some(s) = self.share {
            o.share_mode(s);
        }
        o
    }

    pub fn open<P: AsRef<Path>>(&self, p: P) -> io::Result<File> {
        let p = p.as_ref();
        if let Some(r) = direct(reach(p), || self.std().open(p)) {
            return r;
        }
        let mut m = Msg::new(OP_OPEN);
        m.u8(u8::from(self.read)
            | u8::from(self.write) << 1
            | u8::from(self.append) << 2
            | u8::from(self.truncate) << 3
            | u8::from(self.create) << 4
            | u8::from(self.create_new) << 5
            | u8::from(self.access.is_some()) << 6
            | u8::from(self.share.is_some()) << 7);
        m.u32(self.access.unwrap_or(0));
        m.u32(self.flags);
        m.u32(self.share.unwrap_or(0));
        m.path(p);
        let r = call(&m)?;
        let h = Reader::new(&r).u64();
        // SAFETY: the broker duplicated the handle into this process; it is ours alone.
        Ok(unsafe { File::from_raw_handle(h as usize as _) })
    }
}

/// Has the broker run a file system control on a file this process has open.
pub fn control(f: &File, code: u32, input: &[u8], output: &mut [u8]) -> io::Result<usize> {
    // Asked of every name on the way to a file: a plain one is answered here.
    if code == FSCTL_GET_REPARSE_POINT
        && f.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
    {
        return Err(io::Error::from_raw_os_error(ERROR_NOT_REPARSE));
    }
    let mut m = Msg::new(OP_CONTROL);
    m.u64(f.as_raw_handle() as usize as u64);
    m.u32(code);
    m.u32(output.len().min(CONTROL_MAX) as u32);
    m.0.extend_from_slice(input);
    let r = call(&m)?;
    let n = r.len().min(output.len());
    output[..n].copy_from_slice(&r[..n]);
    Ok(n)
}

fn simple(op: u8, p: &Path) -> io::Result<()> {
    let mut m = Msg::new(op);
    m.path(p);
    call(&m).map(|_| ())
}

pub fn create_dir(p: &Path) -> io::Result<()> {
    direct(reach(p), || std::fs::create_dir(p)).unwrap_or_else(|| simple(OP_CREATE_DIR, p))
}

pub fn create_dir_all(p: &Path) -> io::Result<()> {
    if !remote() || local(p) {
        return std::fs::create_dir_all(p);
    }
    // Refused parents come back as other errors than "access denied".
    if reach(p) && std::fs::create_dir_all(p).is_ok() {
        return Ok(());
    }
    simple(OP_CREATE_DIR_ALL, p)
}

/// Makes the folder of a volume, always through the broker: it is where it learns that this
/// container mounts an anonymous volume.
pub fn mount(p: &Path) -> io::Result<()> {
    if !remote() {
        return std::fs::create_dir_all(p);
    }
    simple(OP_CREATE_DIR_ALL, p)
}

pub fn remove_file(p: &Path) -> io::Result<()> {
    direct(reach(p), || std::fs::remove_file(p)).unwrap_or_else(|| simple(OP_REMOVE_FILE, p))
}

pub fn remove_dir(p: &Path) -> io::Result<()> {
    direct(reach(p), || std::fs::remove_dir(p)).unwrap_or_else(|| simple(OP_REMOVE_DIR, p))
}

const VOLUME_NAME_NT: u32 = 2;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const OBJ_CASE_INSENSITIVE: u32 = 0x40;
const OBJ_DONT_REPARSE: u32 = 0x1000;
const STATUS_REPARSE_POINT_ENCOUNTERED: i32 = 0xC000_050Bu32 as i32;
const STATUS_OBJECT_NAME_NOT_FOUND: i32 = 0xC000_0034u32 as i32;
const STATUS_OBJECT_PATH_NOT_FOUND: i32 = 0xC000_003Au32 as i32;

/// `FILE_BASIC_INFORMATION`.
#[repr(C)]
#[derive(Default)]
struct BasicInformation {
    times: [i64; 4],
    attributes: u32,
}

use crate::files::disk::NtQueryInformationFile;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryAttributesFile(object: *const OBJECT_ATTRIBUTES, info: *mut BasicInformation) -> i32;
    fn NtQueryDirectoryFile(
        folder: HANDLE,
        event: HANDLE,
        apc: *const std::ffi::c_void,
        context: *const std::ffi::c_void,
        status: *mut windows_sys::Win32::System::IO::IO_STATUS_BLOCK,
        info: *mut std::ffi::c_void,
        length: u32,
        class: u32,
        single: u8,
        mask: *const UNICODE_STRING,
        restart: u8,
    ) -> i32;
}

const FILE_FULL_DIR_INFORMATION: u32 = 2;
const FILE_ID_FULL_DIR_INFORMATION: u32 = 38;
const STATUS_NO_SUCH_FILE: i32 = 0xC000_000F_u32 as i32;
const STATUS_NO_MORE_FILES: i32 = 0x8000_0006_u32 as i32;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const REPARSE_NAME_SURROGATE: u32 = 0x2000_0000;

const FILE_NORMALIZED_NAME_INFORMATION: u32 = 48;
const FILE_ID_INFORMATION: u32 = 59;

/// The volume (serial number) a file is on and its name from the volume's root, `\dir\file` in
/// lowercase, with every link and short name resolved. It is what `GetFinalPathNameByHandleW`
/// answers less the drive letter, which that call asks the mount manager for: four times the cost.
fn volume_name(file: &File) -> Option<(u64, String)> {
    let h = file.as_raw_handle() as HANDLE;
    // SAFETY: an output structure; zero is valid.
    let mut status = unsafe { std::mem::zeroed() };
    let mut id = [0u64; 3];
    // FILE_NAME_INFORMATION: the length in bytes, then the name.
    let mut name = [0u32; 1 + 1024];
    // SAFETY: valid handle; the outputs have the lengths given.
    let ok = unsafe {
        NtQueryInformationFile(
            h,
            &mut status,
            id.as_mut_ptr().cast(),
            24,
            FILE_ID_INFORMATION,
        ) >= 0
            && NtQueryInformationFile(
                h,
                &mut status,
                name.as_mut_ptr().cast(),
                size_of_val(&name) as u32,
                FILE_NORMALIZED_NAME_INFORMATION,
            ) >= 0
    };
    if !ok {
        return None;
    }
    // SAFETY: the kernel wrote `name[0]` bytes after the length, within the buffer.
    let text = unsafe {
        std::slice::from_raw_parts(name[1..].as_ptr().cast::<u16>(), name[0] as usize / 2)
    };
    Some((id[0], key(Path::new(&String::from_utf16_lossy(text)))))
}

/// A folder the guest may touch, as the volume knows it and as `D:\...`.
#[derive(Clone)]
struct Known {
    serial: u64,
    rel: String,
    dos: String,
}

impl Known {
    fn new(folder: &Path) -> Option<Known> {
        let dir = OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(folder)
            .ok()?;
        let (serial, rel) = volume_name(&dir)?;
        let dos = key(Path::new(&final_name(&dir)?));
        Some(Known { serial, rel, dos })
    }
}

/// The path `file` is at now, which a rename changes. None once it was removed: NTFS keeps a file
/// that is still open in `$Extend\$Deleted`.
pub fn current_name(file: &File) -> Option<PathBuf> {
    let name = final_name(file)?;
    if removed(&name) {
        return other_name(file);
    }
    Some(PathBuf::from(name))
}

/// Where NTFS keeps the files that were removed while open.
fn removed(name: &str) -> bool {
    name.contains("\\$Extend\\$Deleted")
}

/// A name that `file` still has when the one it was opened by was removed, which NTFS goes on
/// giving for it.
fn other_name(file: &File) -> Option<PathBuf> {
    const FILE_HARD_LINK_INFORMATION: u32 = 46;
    let mut info = [0u64; 512];
    // SAFETY: an output structure; zero is valid.
    let mut status: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: valid handle and buffer of the stated size. If not all fit, the ones that do come.
    unsafe {
        NtQueryInformationFile(
            file.as_raw_handle() as HANDLE,
            &mut status,
            info.as_mut_ptr().cast(),
            size_of_val(&info) as u32,
            FILE_HARD_LINK_INFORMATION,
        )
    };
    // The bytes of them all and how many came; then, for each, how far the next one is, its
    // folder at 8, and the length of its name at 16, before the name.
    let base = info.as_ptr().cast::<u8>();
    let mut at = 8;
    for _ in 0..(info[0] >> 32) {
        // SAFETY: the kernel wrote so many entries within the buffer.
        let (next, folder, name) = unsafe {
            let entry = base.add(at);
            let len = entry.add(16).cast::<u32>().read() as usize;
            (
                entry.cast::<u32>().read() as usize,
                entry.add(8).cast::<i64>().read(),
                std::slice::from_raw_parts(entry.add(20).cast::<u16>(), len),
            )
        };
        // The folder of the removed ones opens only for an administrator.
        if let Some(folder) = open_by_id(file, folder).and_then(|f| final_name(&f))
            && !removed(&folder)
        {
            return Some(Path::new(&folder).join(String::from_utf16_lossy(name)));
        }
        at += next;
    }
    None
}

/// The file of number `id` in the volume where `near` is, only to ask about it.
pub fn open_by_id(near: &File, id: i64) -> Option<File> {
    by_id(near, id)
        .inspect_err(|e| crate::trace!("open by file id: {e}"))
        .ok()
}

/// Whether no file of the volume where `near` is has the number `id`, for certain.
pub fn gone_by_id(near: &File, id: u64) -> bool {
    by_id(near, id as i64).is_err_and(|e| e.raw_os_error() == Some(ERROR_INVALID_PARAMETER))
}

fn by_id(near: &File, id: i64) -> io::Result<File> {
    let id = FILE_ID_DESCRIPTOR {
        dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
        Type: FileIdType,
        Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: id },
    };
    // SAFETY: a valid handle of the volume and a descriptor that lives across the call.
    let h = unsafe {
        OpenFileById(
            near.as_raw_handle() as HANDLE,
            &id,
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the handle just opened, owned by the File from here.
    Ok(unsafe { File::from_raw_handle(h.cast()) })
}

/// `GetFinalPathNameByHandleW`, as text. Some versions of Windows do not let an AppContainer ask
/// for the drive letter: the broker does it from then on.
fn final_name(file: &File) -> Option<String> {
    static REFUSED: AtomicBool = AtomicBool::new(false);
    if !remote() || !REFUSED.load(Ordering::Relaxed) {
        match own_final_name(file) {
            Err(e) if remote() && e.raw_os_error() == Some(ERROR_ACCESS) => {
                crate::trace!("names of open files come from the broker: {e}");
                REFUSED.store(true, Ordering::Relaxed);
            }
            r => {
                return r
                    .inspect_err(|e| crate::trace!("no name for a handle: {e}"))
                    .ok();
            }
        }
    }
    let mut m = Msg::new(OP_NAME);
    m.u64(file.as_raw_handle() as usize as u64);
    let name = call(&m)
        .inspect_err(|e| crate::trace!("no name for a handle, from the broker: {e}"))
        .ok()?;
    String::from_utf8(name).ok()
}

fn own_final_name(file: &File) -> io::Result<String> {
    name_of(file, 0).map(|name| String::from_utf16_lossy(&name))
}

/// `GetFinalPathNameByHandleW`, the volume named as `how` says.
fn name_of(file: &File, how: u32) -> io::Result<Vec<u16>> {
    let mut buf = [0u16; 1024];
    // SAFETY: valid handle and buffer of the stated size.
    let n = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle() as HANDLE,
            buf.as_mut_ptr(),
            buf.len() as u32,
            how,
        )
    } as usize;
    match n {
        0 => Err(io::Error::last_os_error()),
        n if n >= buf.len() => Err(io::Error::from_raw_os_error(ERROR_LONG_NAME)),
        n => Ok(buf[..n].to_vec()),
    }
}

/// Names of folders once resolved, `(folder, way of naming, name)`.
type RootNames = Vec<(PathBuf, u32, Arc<[u16]>)>;
static ROOT_NAMES: Mutex<RootNames> = Mutex::new(Vec::new());

/// The name of a folder with no link left in it: as `D:\...` (`how` 0) or, for `VOLUME_NAME_NT`,
/// as `\Device\HarddiskVolumeN\...` (`D:` itself is a link).
fn root_name(root: &Path, how: u32) -> Option<Arc<[u16]>> {
    let mut known = ROOT_NAMES.lock().expect("roots");
    if let Some((.., n)) = known.iter().find(|(r, h, _)| r == root && *h == how) {
        return Some(n.clone());
    }
    let dir = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(root)
        .ok()?;
    let name: Arc<[u16]> = match how {
        0 => final_name(&dir)?.encode_utf16().collect(),
        _ => name_of(&dir, how).ok()?.into(),
    };
    known.push((root.to_path_buf(), how, name.clone()));
    Some(name)
}

/// The real `D:\...` name of a folder, in the form [`key`] gives.
fn dos_root(root: &Path) -> Option<String> {
    let name = root_name(root, 0)?;
    Some(key(Path::new(&String::from_utf16_lossy(&name))))
}

/// One query that refuses to go through links: the status and the attributes of the last name
/// asked about. `None`: there is no name to ask about, or the folder is unknown.
fn query_links(root: &Path, rest: &Path, follow: bool) -> Option<(i32, u32)> {
    let mut parts: Vec<_> = rest.components().map(|c| c.as_os_str()).collect();
    if !follow {
        parts.pop();
    }
    if parts.is_empty() {
        return None;
    }
    let root = root_name(root, VOLUME_NAME_NT)?;
    let mut name = root.to_vec();
    for p in parts {
        if name.last() != Some(&u16::from(b'\\')) {
            name.push(u16::from(b'\\'));
        }
        name.extend(p.encode_wide());
    }
    let bytes = u16::try_from(name.len() * 2).ok()?;
    let text = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: name.as_mut_ptr(),
    };
    let object = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: std::ptr::null_mut(),
        ObjectName: &text,
        Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        SecurityDescriptor: std::ptr::null(),
        SecurityQualityOfService: std::ptr::null(),
    };
    let (status, attributes) =
        crate::files::disk::attributes_by_name(&object).unwrap_or_else(|| {
            // A share does not know that query. On a local disk this one costs more: with a filter
            // over the disk it becomes a whole open.
            let mut info = BasicInformation::default();
            // SAFETY: the name, the attributes and the output live across the call.
            let status = unsafe { NtQueryAttributesFile(&object, &mut info) };
            (status, info.attributes)
        });
    ABSENT.set(status == STATUS_OBJECT_NAME_NOT_FOUND);
    Some((status, attributes))
}

fn query_crosses(root: &Path, rest: &Path, follow: bool) -> bool {
    query_links(root, rest, follow).is_some_and(|(status, attributes)| {
        status == STATUS_REPARSE_POINT_ENCOUNTERED
            // The last name asked about is followed, even when it is the parent of the one meant.
            || (status >= 0 && attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0)
    })
}

/// What one query tells of the names that lead to something.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// One of them is a link, or this process cannot tell.
    Unsure,
    /// None of them is a link.
    Clear,
    /// The same, and the last one is a directory.
    Directory,
}

/// Whether a name of `rest` inside `root` is a link (with `follow`, the last one counts). Unlike
/// [`crosses_link`] it looks at the loader's own folders too, where the guest makes links.
pub fn way(root: &Path, rest: &Path, follow: bool) -> Way {
    if rest.components().count() < if follow { 1 } else { 2 } {
        return Way::Clear;
    }
    if !reach(root) {
        return Way::Unsure;
    }
    match query_links(root, rest, follow) {
        Some((STATUS_OBJECT_NAME_NOT_FOUND | STATUS_OBJECT_PATH_NOT_FOUND, _)) => Way::Clear,
        Some((0.., attributes)) if attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 => {
            if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
                Way::Directory
            } else {
                Way::Clear
            }
        }
        _ => Way::Unsure,
    }
}

/// Folders only the loader and the guest fill (images, containers, named volumes): no link
/// made on the Windows side can be in them, so they are not looked at.
pub fn own(root: &Path) -> bool {
    static KNOWN: Mutex<Vec<(PathBuf, bool)>> = Mutex::new(Vec::new());
    static HOME: OnceLock<Option<String>> = OnceLock::new();
    // Another thread may have had it when this process was forked: then nobody lets go of it.
    let mut known = KNOWN.try_lock().ok();
    if let Some((_, own)) = known.iter().flat_map(|k| k.iter()).find(|(r, _)| r == root) {
        return *own;
    }
    let own = HOME
        .get_or_init(|| {
            std::path::absolute(crate::store::home())
                .ok()
                .map(|h| key(&h))
        })
        .as_deref()
        .is_some_and(|home| inside(&key(root), home));
    // Asked with each path, of the few folders there are.
    if let Some(known) = known.as_mut().filter(|k| k.len() < 64) {
        known.push((root.to_path_buf(), own));
    }
    own
}

thread_local! {
    static ABSENT: Cell<bool> = const { Cell::new(false) };
}

/// Did the last [`crosses_link`] of this thread find no such name? Only a hint (it saves asking
/// again before a creation): whoever trusts it must cope with the name being there after all.
pub fn found_absent() -> bool {
    ABSENT.replace(false)
}

/// Whether reaching `rest` inside `root` goes through a link (with `follow`, the last name
/// counts). Windows would follow it by itself, possibly out of the folder. Only answers for
/// the folders this process opens itself: for the others the broker refuses (see `guard`).
pub fn crosses_link(root: &Path, rest: &Path, follow: bool) -> bool {
    reach(root) && !own(root) && query_crosses(root, rest, follow)
}

fn two(op: u8, a: &Path, b: &Path) -> io::Result<()> {
    let mut m = Msg::new(op);
    m.path(a);
    m.path(b);
    call(&m).map(|_| ())
}

pub fn rename(a: &Path, b: &Path) -> io::Result<()> {
    direct(reach(a) && reach(b), || std::fs::rename(a, b)).unwrap_or_else(|| two(OP_RENAME, a, b))
}

/// Like [`rename`], only if nothing has the new name, in one step.
pub fn rename_new(a: &Path, b: &Path) -> io::Result<()> {
    direct(reach(a) && reach(b), || move_new(a, b)).unwrap_or_else(|| two(OP_RENAME_NEW, a, b))
}

/// Renames a directory in one step. With `replace`, an empty one may have the new name.
pub fn rename_folder(a: &Path, b: &Path, replace: bool) -> io::Result<()> {
    let op = if replace { OP_FOLDER } else { OP_FOLDER_NEW };
    direct(reach(a) && reach(b), || renames::folder(a, b, replace)).unwrap_or_else(|| two(op, a, b))
}

/// The same with files open in it, which takes more than one step: in a container the broker does
/// it, so that the end of this process does not leave it half done. `top`: that of the volume.
pub fn rename_folder_in_use(a: &Path, b: &Path, replace: bool, top: &Path) -> io::Result<()> {
    if !remote() {
        return renames::folder_in_use(a, b, replace, top);
    }
    let op = if replace {
        OP_FOLDER_IN_USE
    } else {
        OP_FOLDER_IN_USE_NEW
    };
    three(op, a, b, top)
}

/// Finishes or undoes what the journal `at` says, see [`renames::recover_journal`].
pub fn recover(at: &Path) -> bool {
    if !remote() {
        return renames::recover_journal(at);
    }
    let mut m = Msg::new(OP_RECOVER);
    m.path(at);
    call(&m).is_ok()
}

/// `path` was not found: whether a journal says that its name, or that of a folder on the way, was
/// on its way somewhere when the process moving it ended. What it says has been done then.
/// Asked for every name that is not there: a folder where many are asked for is looked through
/// once for them all.
pub fn recover_missing(path: &Path) -> bool {
    let known = Asked::now();
    let mut asked = [0; 8];
    let mut levels = 0;
    let mut p = path;
    while let Some(folder) = p.parent() {
        let place = Asked::place(folder);
        match known.of(place) {
            Some(true) => break,
            // The second name in a row that is not there.
            Some(false) => match journals(folder) {
                Ok(found) if found.is_empty() => {
                    known.set(place, true);
                    break;
                }
                Ok(found) => {
                    return found
                        .iter()
                        .fold(false, |done, j| recover(&folder.join(&j.name)) | done);
                }
                // The folder is not there either.
                Err(e) if e.raw_os_error() == Some(ERROR_PATH_NOT_FOUND) => {}
                Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND) => {}
                Err(_) => break,
            },
            // About the journal of this name alone, without opening anything.
            None => {
                let Some(at) = renames::journal_of(p) else {
                    break;
                };
                match crate::files::disk::stat(&at) {
                    Ok(_) => return recover(&at),
                    Err(e) if e.raw_os_error() == Some(ERROR_PATH_NOT_FOUND) => {}
                    Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND) => {
                        known.set(place, false);
                        break;
                    }
                    Err(_) => break,
                }
            }
        }
        // Nothing is in a folder that is not there.
        if let Some(a) = asked.get_mut(levels) {
            *a = place;
            levels += 1;
        }
        p = folder;
    }
    asked[..levels].iter().for_each(|&a| known.set(a, true));
    false
}

/// What this process knows of the journals in the folders it asked about: that there was none for
/// the name asked for, or none at all. A journal that any process starts makes it all unknown, and
/// so does time, for those of another store.
struct Asked(u64);

static ASKED: [AtomicU64; 256] = [const { AtomicU64::new(0) }; 256];

impl Asked {
    /// Before looking, so that a journal started meanwhile is seen the next time.
    fn now() -> Asked {
        // SAFETY: a function without arguments.
        let second =
            unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() } >> 10;
        let started = crate::ram::common::journals().load(Ordering::SeqCst);
        Asked(second << 32 ^ started)
    }

    fn place(folder: &Path) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        folder.as_os_str().hash(&mut h);
        h.finish()
    }

    fn word(&self, place: u64, all: bool) -> u64 {
        // An odd multiplier takes no two moments to the same word.
        (place ^ self.0.wrapping_mul(0x9e37_79b9_7f4a_7c15)) & !1 | u64::from(all)
    }

    fn of(&self, place: u64) -> Option<bool> {
        let now = ASKED[place as usize % ASKED.len()].load(Ordering::Relaxed);
        [false, true]
            .into_iter()
            .find(|&all| self.word(place, all) == now)
    }

    fn set(&self, place: u64, all: bool) {
        ASKED[place as usize % ASKED.len()].store(self.word(place, all), Ordering::Relaxed);
    }
}

/// The journals in `folder`, asked of the kernel by their name.
fn journals(folder: &Path) -> io::Result<Vec<Item>> {
    let list = || {
        let open = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(folder)?;
        list_as(
            &open,
            FILE_FULL_DIR_INFORMATION,
            &format!("{}*", renames::JOURNAL),
        )
    };
    direct(reach(folder), list).unwrap_or_else(|| Err(io::ErrorKind::PermissionDenied.into()))
}

/// `a` and `b` trade names, see [`renames::exchange`]. Done by the broker as well.
pub fn exchange(a: &Path, b: &Path, top: &Path) -> io::Result<()> {
    if !remote() {
        return renames::exchange(a, b, top);
    }
    three(OP_EXCHANGE, a, b, top)
}

/// Renames the file `a` over `b`, which cannot be replaced where it is: see [`renames::replace_aside`].
pub fn replace_aside(a: &Path, b: &Path, top: &Path) -> io::Result<()> {
    if !remote() {
        return renames::replace_aside(a, b, top);
    }
    three(OP_ASIDE, a, b, top)
}

fn three(op: u8, a: &Path, b: &Path, top: &Path) -> io::Result<()> {
    let mut m = Msg::new(op);
    m.path(a);
    m.path(b);
    m.path(top);
    call(&m).map(|_| ())
}

fn move_new(a: &Path, b: &Path) -> io::Result<()> {
    // `std` does this by itself; past MAX_PATH only a whole path with this prefix works.
    let w = |p: &Path| -> io::Result<Vec<u16>> {
        let mut p = std::path::absolute(p)?.into_os_string();
        if p.len() >= 240 && !p.to_string_lossy().starts_with(r"\\") {
            let mut long = OsString::from(r"\\?\");
            long.push(p);
            p = long;
        }
        Ok(p.encode_wide().chain(Some(0)).collect())
    };
    let (a, b) = (w(a)?, w(b)?);
    // SAFETY: both strings are zero-terminated UTF-16.
    if unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn hard_link<A: AsRef<Path>, B: AsRef<Path>>(a: A, b: B) -> io::Result<()> {
    let (a, b) = (a.as_ref(), b.as_ref());
    let r = direct(reach(a) && reach(b), || std::fs::hard_link(a, b))
        .unwrap_or_else(|| two(OP_LINK, a, b));
    if let Err(e) = &r {
        crate::trace!("second name for {}: {e}", a.display());
    }
    r
}

/// Native symbolic link (the target is Windows text, relative to the link).
pub fn symlink_native(link: &Path, target: &str, dir: bool) -> io::Result<()> {
    if let Some(r) = direct(reach(link), || symbolic(link, target, dir))
        && (!remote()
            || r.as_ref()
                .map_or_else(|e| e.kind() == io::ErrorKind::AlreadyExists, |()| true))
    {
        return r;
    }
    let mut m = Msg::new(OP_SYMBOLIC);
    m.u8(u8::from(dir));
    m.path(link);
    m.path(Path::new(target));
    call(&m).map(|_| ())
}

fn symbolic(link: &Path, target: &str, dir: bool) -> io::Result<()> {
    let w = |s: &std::ffi::OsStr| -> Vec<u16> { s.encode_wide().chain(Some(0)).collect() };
    let (l, a) = (w(link.as_os_str()), w(std::ffi::OsStr::new(target)));
    let flags = SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE | if dir { 1 } else { 0 };
    // SAFETY: both strings are zero-terminated UTF-16.
    if unsafe { CreateSymbolicLinkW(l.as_ptr(), a.as_ptr(), flags) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A directory entry: name, type and number (0: the file system did not tell it).
pub struct Item {
    pub name: OsString,
    pub ino: u64,
    pub dir: bool,
    pub link: bool,
}

/// The entries of a folder, read by this process.
fn list_here(p: &Path) -> io::Result<Vec<Item>> {
    let folder = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(p)?;
    list_open(&folder)
}

/// The entries of a folder open to read, asked of the kernel in large pieces.
pub fn list_open(folder: &File) -> io::Result<Vec<Item>> {
    // Not every file system numbers its files.
    list_as(folder, FILE_ID_FULL_DIR_INFORMATION, "*")
        .or_else(|_| list_as(folder, FILE_FULL_DIR_INFORMATION, "*"))
}

/// Those whose name fits `mask`.
fn list_as(folder: &File, class: u32, mask: &str) -> io::Result<Vec<Item>> {
    let mut mask: Vec<u16> = mask.encode_utf16().collect();
    let bytes = size_of_val(&mask[..]) as u16;
    let mask = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: mask.as_mut_ptr(),
    };
    // Next entry, index, 4 times, 2 sizes, attributes, bytes of the name, size of the EAs (the
    // tag, in a reparse point), the number in the class that has it, and the name.
    const ATTRIBUTES: usize = 56;
    const NAME_BYTES: usize = 60;
    const TAG: usize = 64;
    const INO: usize = 72;
    let numbered = class == FILE_ID_FULL_DIR_INFORMATION;
    let begin = if numbered { 80 } else { 68 };
    let mut buf = vec![0u64; 8 << 10];
    let size = size_of_val(&buf[..]);
    let mut items = Vec::new();
    let mut first = 1;
    loop {
        // SAFETY: an output structure; zero is valid.
        let mut status = unsafe { std::mem::zeroed() };
        // SAFETY: a synchronous handle and a buffer of the given size, alive across the call.
        let st = unsafe {
            NtQueryDirectoryFile(
                folder.as_raw_handle() as HANDLE,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                &mut status,
                buf.as_mut_ptr().cast(),
                size as u32,
                class,
                0,
                &mask,
                std::mem::take(&mut first),
            )
        };
        if st == STATUS_NO_MORE_FILES || st == STATUS_NO_SUCH_FILE {
            return Ok(items);
        }
        if st < 0 {
            // SAFETY: pure code conversion.
            let e = unsafe { windows_sys::Win32::Foundation::RtlNtStatusToDosError(st) };
            return Err(io::Error::from_raw_os_error(e as i32));
        }
        // SAFETY: the same memory, as bytes.
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), size) };
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"));
        let mut at = 0;
        loop {
            let attributes = word(at + ATTRIBUTES);
            let length = word(at + NAME_BYTES) as usize;
            let name: Vec<u16> = bytes[at + begin..at + begin + length]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            if name != [u16::from(b'.')] && name != [u16::from(b'.'); 2] {
                // As the standard library tells: a reparse point that stands for another name.
                let link = attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
                    && word(at + TAG) & REPARSE_NAME_SURROGATE != 0;
                let ino = if numbered {
                    u64::from(word(at + INO)) | u64::from(word(at + INO + 4)) << 32
                } else {
                    0
                };
                items.push(Item {
                    name: OsString::from_wide(&name),
                    // All ones: it does not fit in 64 bits.
                    ino: if ino == u64::MAX { 0 } else { ino },
                    dir: attributes & FILE_ATTRIBUTE_DIRECTORY != 0 && !link,
                    link,
                });
            }
            match word(at) {
                0 => break,
                next => at += next as usize,
            }
        }
    }
}

pub fn read_dir(p: &Path) -> io::Result<Vec<Item>> {
    if let Some(r) = direct(reach(p), || list_here(p)) {
        return r;
    }
    let mut m = Msg::new(OP_LE_DIR);
    m.path(p);
    let r = call(&m)?;
    let mut l = Reader::new(&r);
    let n = l.u32();
    Ok((0..n)
        .map(|_| {
            let t = l.u8();
            Item {
                ino: l.u64(),
                name: l.text(),
                dir: t & 1 != 0,
                link: t & 2 != 0,
            }
        })
        .collect())
}

pub fn canonicalize(p: &Path) -> io::Result<PathBuf> {
    if let Some(r) = direct(reach(p), || std::fs::canonicalize(p)) {
        return r;
    }
    let mut m = Msg::new(OP_CANONICAL);
    m.path(p);
    let r = call(&m)?;
    Ok(PathBuf::from(Reader::new(&r).text()))
}

/// `(exist, is directory, size)` following links, like `std::fs::metadata`.
fn info(p: &Path) -> Option<(bool, u64)> {
    if let Some(r) = direct(reach(p), || std::fs::metadata(p)) {
        return r.ok().map(|m| (m.is_dir(), m.len()));
    }
    let mut m = Msg::new(OP_INFO);
    m.path(p);
    let r = call(&m).ok()?;
    let mut l = Reader::new(&r);
    Some((l.u8() != 0, l.u64()))
}

pub fn is_dir(p: &Path) -> bool {
    info(p).is_some_and(|(d, _)| d)
}

/// File size, or `None` if it does not exist.
pub fn size(p: &Path) -> Option<u64> {
    info(p).map(|(_, n)| n)
}

// ───────────────────────────── protocol ─────────────────────────────

struct Msg(Vec<u8>);

impl Msg {
    fn new(op: u8) -> Msg {
        Msg(vec![op])
    }
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn text(&mut self, s: &std::ffi::OsStr) {
        let w: Vec<u16> = s.encode_wide().collect();
        self.u32(w.len() as u32);
        for u in w {
            self.0.extend_from_slice(&u.to_le_bytes());
        }
    }
    fn path(&mut self, p: &Path) {
        self.text(p.as_os_str());
    }
}

struct Reader<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Reader<'a> {
    fn new(b: &'a [u8]) -> Reader<'a> {
        Reader { b, i: 0 }
    }
    fn get(&mut self, n: usize) -> &'a [u8] {
        let r = self.b.get(self.i..self.i + n).unwrap_or(&[]);
        self.i += n;
        r
    }
    fn u8(&mut self) -> u8 {
        self.get(1).first().copied().unwrap_or(0)
    }
    fn u32(&mut self) -> u32 {
        let b = self.get(4);
        u32::from_le_bytes(b.try_into().unwrap_or([0; 4]))
    }
    fn u64(&mut self) -> u64 {
        let b = self.get(8);
        u64::from_le_bytes(b.try_into().unwrap_or([0; 8]))
    }
    fn text(&mut self) -> OsString {
        let n = self.u32() as usize;
        let b = self.get(n * 2);
        let w: Vec<u16> = b
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        OsString::from_wide(&w)
    }
    fn path(&mut self) -> PathBuf {
        PathBuf::from(self.text())
    }
}

fn frame_write(f: &mut File, body: &[u8]) -> io::Result<()> {
    let mut b = Vec::with_capacity(4 + body.len());
    b.extend_from_slice(&(body.len() as u32).to_le_bytes());
    b.extend_from_slice(body);
    f.write_all(&b)
}

/// The next message. `kept` is what an earlier read brought of the ones after it.
fn frame_le(f: &mut File, kept: &mut Vec<u8>) -> io::Result<Vec<u8>> {
    // Messages are written whole and most are short: nearly always one read brings all of it.
    const SHORT: usize = 512;
    loop {
        let have = kept.len();
        let missing = match kept.first_chunk::<4>() {
            Some(len) => {
                let end = 4 + u32::from_le_bytes(*len) as usize;
                if have >= end {
                    let after = kept.split_off(end);
                    let mut v = std::mem::replace(kept, after);
                    v.drain(..4);
                    return Ok(v);
                }
                end - have
            }
            None => 0,
        };
        kept.resize(have + missing.max(SHORT), 0);
        let read = f.read(&mut kept[have..]);
        kept.truncate(have + read.as_ref().copied().unwrap_or(0));
        if read? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
}

// ───────────────────────────── broker (parent side) ─────────────────────────────

/// What the broker lets the guest touch and who the guest is.
/// Where the image places a guest names are sent, shared by the brokers of its processes.
type ScansTo = Arc<Mutex<Option<Sender<(u64, u64, u64)>>>>;

pub struct Broker {
    roots: Vec<String>,
    /// The roots (and the volumes folder) by their names inside their volumes.
    known: Vec<Known>,
    job: AtomicUsize,
    /// The published ports `(host port, udp)` the guest may ask a socket for; `None` is every
    /// port (`network_mode: host`).
    ports: Option<Vec<(u16, bool)>>,
    /// Which programs of the machine the container's network reaches.
    network: std::sync::OnceLock<crate::compose::Network>,
    /// The folders that have the guest's ACE, as `(folder key, capability, read-only)`.
    grants: Vec<(String, String, bool)>,
    /// The capability of this container's anonymous volumes; `None` without a container name.
    container: Option<String>,
    /// Anonymous volumes (`volumes\<64 hex>`) the container may touch, as `(folder key, noted)`.
    anon: (String, std::sync::Mutex<std::collections::HashSet<String>>),
    /// Where the places of the image the guest disassembled go.
    scans: ScansTo,
    /// Whether the guest was given the desktop (`--gui`) and what of the sound.
    devices: std::sync::OnceLock<(bool, Option<crate::audio::Access>, bool)>,
}

/// `\?\D:\a\b` in lowercase, without the prefix, for comparing paths.
fn key(p: &Path) -> String {
    let s = p.to_string_lossy().to_lowercase().replace('/', "\\");
    let s = match s.strip_prefix(r"\\?\unc\") {
        Some(share) => format!(r"\\{share}"),
        None => s.strip_prefix(r"\\?\").unwrap_or(&s).to_string(),
    };
    s.trim_end_matches('\\').to_string()
}

/// The name of the anonymous volume that `p` is in, if `p` is in one under `volumes`.
fn anonymous_name<'a>(p: &'a str, volumes: &str) -> Option<&'a str> {
    let rest = p.strip_prefix(volumes)?.strip_prefix('\\')?;
    let name = rest.split(['\\', ':']).next().unwrap_or("");
    (name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit())).then_some(name)
}

/// `p` is in `root` (or is it); after the root only `\` or `:` is valid (alternate stream).
fn inside(p: &str, root: &str) -> bool {
    p.strip_prefix(root)
        .is_some_and(|r| r.is_empty() || r.starts_with('\\') || r.starts_with(':'))
}

impl Broker {
    /// `folders`: the host folders the guest may touch (volumes and the cache's), and whether
    /// each is read-only. Each one gets the guest's ACE, which may take a while the first time
    /// on a large folder (Windows passes it on to everything inside).
    pub fn new(folders: &[(PathBuf, bool)], ports: Option<Vec<(u16, bool)>>) -> Arc<Broker> {
        let mut grants = Vec::new();
        let roots: Vec<String> = folders
            .iter()
            .filter_map(|(r, only_read)| {
                let a = std::path::absolute(r).ok()?;
                let new_volume = !a.exists() && a.starts_with(crate::store::home().join("volumes"));
                let _ = std::fs::create_dir_all(&a);
                if new_volume {
                    crate::store::case_sensitive(&a);
                }
                let real = std::fs::canonicalize(&a).unwrap_or_else(|_| a.clone());
                let root = key(&real);
                // Not a whole drive: that would rewrite the permissions of everything on it.
                // Nor the permissions of a share: the broker opens what is on it.
                if real.parent().is_some() && !root.starts_with(r"\\") {
                    let capability = crate::acl::volume_capability(&root, *only_read);
                    if crate::acl::open(&real)
                        .is_some_and(|f| crate::acl::grant(&f, &capability, *only_read))
                    {
                        // The guest may name the folder as it was given.
                        if key(&a) != root {
                            grants.push((key(&a), capability.clone(), *only_read));
                        }
                        grants.push((root.clone(), capability, *only_read));
                    }
                }
                Some(root)
            })
            .collect();
        let container = std::env::var("ELFO_NAME")
            .ok()
            .map(|n| crate::acl::container_capability(&n));
        let base = key(&crate::store::home().join("volumes"));
        let known = roots
            .iter()
            .chain([&base])
            .filter_map(|r| Known::new(Path::new(r)))
            .collect();
        Arc::new(Broker {
            roots,
            known,
            job: AtomicUsize::new(0),
            scans: Arc::default(),
            ports,
            network: std::sync::OnceLock::new(),
            grants,
            container,
            anon: (base, Default::default()),
            devices: Default::default(),
        })
    }

    /// The capabilities the guest's token needs to reach the granted folders.
    pub fn capabilities(&self) -> Vec<String> {
        let mut c: Vec<String> = self.grants.iter().map(|g| g.1.clone()).collect();
        c.extend(self.container.clone());
        c.sort_unstable();
        c.dedup();
        c
    }

    /// The value of [`VAR_GRANTED`].
    pub fn granted(&self) -> String {
        let anonymous = self.container.as_ref().map_or("", |_| self.anon.0.as_str());
        let folders = self.grants.iter().map(|g| g.0.as_str());
        [anonymous]
            .into_iter()
            .chain(folders)
            .collect::<Vec<_>>()
            .join("|")
    }

    /// The guest asks only when Windows refused it: puts the volume's ACE on whatever lacks it
    /// on the way to `p` (moved in from elsewhere), so that the next time it gets there itself.
    fn heal(&self, p: &Path) {
        let full = key(p);
        let volume = self
            .grants
            .iter()
            .filter(|g| inside(&full, &g.0))
            .max_by_key(|g| g.0.len());
        let (root, capability, only_read) = match (volume, &self.container) {
            (Some(g), _) => (g.0.clone(), g.1.as_str(), g.2),
            (None, Some(c)) => {
                let Some(name) = anonymous_name(&full, &self.anon.0) else {
                    return;
                };
                (format!("{}\\{name}", self.anon.0), c.as_str(), false)
            }
            (None, None) => return,
        };
        let mut parts = p
            .components()
            .filter(|c| !matches!(c, std::path::Component::CurDir));
        let mut at: PathBuf = parts
            .by_ref()
            .take(Path::new(&root).components().count())
            .collect();
        for part in parts {
            // Without the name of an alternate stream.
            let name = part.as_os_str().to_string_lossy();
            at.push(name.split(':').next().unwrap_or(""));
            // A link is never followed out: the file that was opened has to be in the volume.
            let Some(file) = crate::acl::open(&at) else {
                break;
            };
            if !self.end_of(&file).is_some_and(|real| inside(&real, &root))
                || !crate::acl::grant(&file, capability, only_read)
            {
                break;
            }
        }
    }

    /// What the guest may use of the desktop, of the sound and of the game controllers of
    /// Windows: nothing until said.
    pub fn allow(&self, gui: bool, audio: Option<crate::audio::Access>, input: bool) {
        let _ = self.devices.set((gui, audio, input));
    }

    pub fn network(&self, network: crate::compose::Network) {
        let _ = self.network.set(network);
    }

    /// The guest's Job: only its processes receive handles.
    pub fn with_job(&self, job: HANDLE) {
        self.job.store(job as usize, Ordering::Release);
    }

    fn root_ok(&self, c: &str) -> bool {
        self.roots.iter().any(|r| inside(c, r)) || self.anonymous(c)
    }

    /// `volumes\<64 hex>`: the container's anonymous volumes (`-v /data`, `VOLUME`), whose
    /// folders only exist once something is mounted. The first touch records the volume in the
    /// container, so that `rm -v` removes it.
    fn anonymous(&self, c: &str) -> bool {
        let Some(name) = anonymous_name(c, &self.anon.0) else {
            return false;
        };
        if let Ok(mut seen) = self.anon.1.lock()
            && seen.insert(name.to_string())
        {
            // Here, in the parent: the guest's process cannot set the folder's case sensitivity.
            let dir = crate::store::home().join("volumes").join(name);
            if std::fs::create_dir(&dir).is_ok() {
                crate::store::case_sensitive(&dir);
            }
            if let Some(capability) = &self.container
                && let Some(f) = crate::acl::open(&dir)
            {
                crate::acl::grant(&f, capability, false);
            }
            // The registry has the name a renamed container goes by now.
            let container = crate::status::current_id()
                .and_then(|id| crate::status::get(id, "name"))
                .or_else(|| std::env::var("ELFO_NAME").ok());
            if let Some(n) = container {
                crate::containers::note_anonymous(&n, name);
            }
        }
        true
    }

    /// Checks the path before anything else: absolute, no `..`, inside a root.
    fn check(&self, p: &Path) -> io::Result<()> {
        let denied = || io::Error::from_raw_os_error(ERROR_ACCESS);
        if !p.is_absolute()
            || p.components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(denied());
        }
        if self.root_ok(&key(p)) {
            self.heal(p);
            Ok(())
        } else {
            Err(denied())
        }
    }

    /// The real `d:\...` name of an open file, in the form [`key`] gives. Under a folder the
    /// guest may touch, which is where nearly all are, it is built from the name inside the
    /// volume; elsewhere Windows is asked for the whole of it.
    fn end_of(&self, file: &File) -> Option<String> {
        if let Some((serial, rel)) = volume_name(file) {
            let under = self
                .known
                .iter()
                .filter(|k| k.serial == serial && inside(&rel, &k.rel))
                .max_by_key(|k| k.rel.len());
            if let Some(k) = under {
                return Some([&k.dos, &rel[k.rel.len()..]].concat());
            }
        }
        let name = final_name(file)?.to_lowercase();
        Some(name.strip_prefix(r"\\?\").unwrap_or(&name).to_string())
    }

    /// The innermost root containing `p`.
    fn root_of(&self, p: &str) -> Option<&str> {
        self.roots
            .iter()
            .filter(|r| inside(p, r))
            .max_by_key(|r| r.len())
            .map(String::as_str)
    }

    /// Whether the file opened for `p`, whose real name is `end`, is somewhere else: then a
    /// link of the folder was followed on the way.
    fn went_through_link(&self, p: &Path, end: &str) -> bool {
        let full = key(p);
        let Some(root) = self.root_of(&full) else {
            return false;
        };
        let folder = Path::new(root);
        if own(folder) {
            return false;
        }
        let Some(real) = dos_root(folder) else {
            return false;
        };
        // Without the name of an alternate stream, as `end`.
        let rest = full[root.len()..].split(':').next().unwrap_or("");
        let expected = [real.as_str(), rest].concat();
        expected.trim_end_matches('\\') != end.trim_end_matches('\\')
    }

    /// Refuses a path that goes through a link inside its folder. The guest then walks it name by
    /// name and follows the link as Linux does, without ever leaving its own tree.
    fn guard(&self, p: &Path, follow: bool) -> io::Result<()> {
        let full = key(p);
        let Some(root) = self.root_of(&full) else {
            return Ok(());
        };
        let root = Path::new(root);
        // The names keep their case: a folder may be case-sensitive.
        let skip = root.components().count();
        let rest: PathBuf = p
            .components()
            .filter(|c| !matches!(c, std::path::Component::CurDir))
            .skip(skip)
            .collect();
        if !own(root) && query_crosses(root, &rest, follow) {
            return Err(io::Error::from_raw_os_error(ERROR_ACCESS));
        }
        Ok(())
    }

    /// Whether one `NtQueryAttributesFile` can show that no link leads to `folder`, under a root.
    fn free_of_links(&self, folder: &Path) -> bool {
        let full = key(folder);
        let Some(root) = self.root_of(&full).map(PathBuf::from) else {
            return false;
        };
        let rest: PathBuf = folder
            .components()
            .filter(|c| !matches!(c, std::path::Component::CurDir))
            .skip(root.components().count())
            .collect();
        root_name(&root, VOLUME_NAME_NT).is_some() && !query_crosses(&root, &rest, true)
    }

    /// Checks the real target after resolving links: the path's parent (which must exist).
    fn check_real(&self, p: &Path) -> io::Result<()> {
        self.check(p)?;
        let parent = p
            .parent()
            .ok_or_else(|| io::Error::from_raw_os_error(ERROR_ACCESS))?;
        // With no link on the way, the real folder is the one named: nothing has to be opened.
        if self.free_of_links(parent) {
            return Ok(());
        }
        let dir = OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(parent)?;
        if self.end_of(&dir).is_some_and(|real| self.root_ok(&real)) {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(ERROR_ACCESS))
        }
    }

    /// Sends where the guest disassembled the image to `to`, until called with `None`.
    pub fn scans_to(&self, to: Option<Sender<(u64, u64, u64)>>) {
        *self.scans.lock().expect("scans") = to;
    }

    /// Starts serving a channel. `proc` is the guest, if it is already known who it is.
    pub fn serve(self: &Arc<Broker>, req: File, rep: File, proc: Option<HANDLE>) {
        let b = self.clone();
        let proc = proc.map(|h| h as usize);
        std::thread::spawn(move || b.iteration(req, rep, proc));
    }

    fn iteration(self: Arc<Broker>, mut req: File, mut rep: File, mut proc: Option<usize>) {
        let mut kept = Vec::new();
        while let Ok(q) = frame_le(&mut req, &mut kept) {
            let r = self.handle_request(&q, &mut proc);
            let mut output = Vec::new();
            match r {
                Ok(c) => {
                    output.push(0);
                    output.extend_from_slice(&c);
                }
                Err(e) => {
                    output.push(1);
                    output
                        .extend_from_slice(&e.raw_os_error().unwrap_or(ERROR_ACCESS).to_le_bytes());
                }
            }
            if frame_write(&mut rep, &output).is_err() {
                break;
            }
        }
        if let Some(p) = proc {
            // SAFETY: handle opened by this loop (or passed to it by the launcher).
            unsafe { CloseHandle(p as HANDLE) };
        }
    }

    fn handle_request(&self, q: &[u8], proc: &mut Option<usize>) -> io::Result<Vec<u8>> {
        let denied = || io::Error::from_raw_os_error(ERROR_ACCESS);
        let mut l = Reader::new(q);
        let op = l.u8();
        if op == OP_OI {
            let pid = l.u32();
            if proc.is_none() {
                // SAFETY: OpenProcess with minimal rights; the result is checked.
                let h = unsafe {
                    OpenProcess(
                        PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION,
                        0,
                        pid,
                    )
                };
                if h.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let mut inside = 0;
                // SAFETY: valid handles.
                let ok = unsafe {
                    IsProcessInJob(h, self.job.load(Ordering::Acquire) as HANDLE, &mut inside)
                };
                if ok == 0 || inside == 0 {
                    // SAFETY: handle opened above.
                    unsafe { CloseHandle(h) };
                    return Err(denied());
                }
                *proc = Some(h as usize);
            }
            return Ok(Vec::new());
        }
        let target = proc.ok_or_else(denied)? as HANDLE;
        let mut r = Msg(Vec::new());
        match op {
            OP_OPEN => {
                let f = l.u8();
                let (access, flags, share) = (l.u32(), l.u32(), l.u32());
                let p = l.path();
                self.check(&p)?;
                // A truncation or a creation must not happen on the other side of a link, so it
                // is asked before opening. Otherwise the name of what was opened tells, for free.
                let changes = f & (8 | 16 | 32) != 0;
                if changes {
                    self.guard(&p, flags & FILE_FLAG_OPEN_REPARSE_POINT == 0)?;
                }
                let a = Open {
                    read: f & 1 != 0,
                    write: f & 2 != 0,
                    append: f & 4 != 0,
                    truncate: f & 8 != 0,
                    create: f & 16 != 0,
                    create_new: f & 32 != 0,
                    access: (f & 64 != 0).then_some(access),
                    flags,
                    share: (f & 128 != 0).then_some(share),
                };
                let file = a.std().open(&p)?;
                // The real target, after following links, must also be in a root.
                let end = self.end_of(&file).ok_or_else(denied)?;
                let end = end.as_str();
                // Cuts off the alternate stream name (`D:\folder:stream:$DATA`).
                let end = match end.get(2..).and_then(|r| r.find(':')) {
                    Some(i) => &end[..i + 2],
                    None => end,
                };
                if !self.root_ok(end) || (!changes && self.went_through_link(&p, end)) {
                    return Err(denied());
                }
                let h = file.as_raw_handle() as HANDLE;
                let mut new: HANDLE = std::ptr::null_mut();
                // SAFETY: the source handle is ours; the target is the verified guest.
                let ok = unsafe {
                    DuplicateHandle(
                        GetCurrentProcess(),
                        h,
                        target,
                        &mut new,
                        0,
                        0,
                        DUPLICATE_SAME_ACCESS,
                    )
                };
                if ok == 0 {
                    return Err(io::Error::last_os_error());
                }
                drop(file);
                r.u64(new as usize as u64);
            }
            OP_CREATE_DIR => {
                let p = l.path();
                self.check_real(&p)?;
                self.guard(&p, false)?;
                std::fs::create_dir(&p)?;
            }
            OP_CREATE_DIR_ALL => {
                let p = l.path();
                self.check(&p)?;
                self.guard(&p, false)?;
                std::fs::create_dir_all(&p)?;
            }
            OP_REMOVE_FILE => {
                let p = l.path();
                self.check_real(&p)?;
                self.guard(&p, false)?;
                std::fs::remove_file(&p)?;
            }
            OP_REMOVE_DIR => {
                let p = l.path();
                self.check_real(&p)?;
                self.guard(&p, false)?;
                std::fs::remove_dir(&p)?;
            }
            OP_RENAME | OP_RENAME_NEW | OP_LINK | OP_FOLDER | OP_FOLDER_NEW => {
                let (a, b) = (l.path(), l.path());
                self.check_real(&a)?;
                self.check_real(&b)?;
                self.guard(&a, false)?;
                self.guard(&b, false)?;
                match op {
                    OP_LINK => std::fs::hard_link(&a, &b)?,
                    OP_RENAME_NEW => move_new(&a, &b)?,
                    OP_FOLDER | OP_FOLDER_NEW => renames::folder(&a, &b, op == OP_FOLDER)?,
                    _ => std::fs::rename(&a, &b)?,
                }
            }
            OP_RECOVER => {
                let at = l.path();
                self.check_real(&at)?;
                self.guard(&at, false)?;
                if !renames::recover_journal(&at) {
                    return Err(io::ErrorKind::NotFound.into());
                }
            }
            OP_FOLDER_IN_USE | OP_FOLDER_IN_USE_NEW | OP_EXCHANGE | OP_ASIDE => {
                let (a, b, top) = (l.path(), l.path(), l.path());
                for p in [&a, &b, &top.join("x")] {
                    self.check_real(p)?;
                    self.guard(p, false)?;
                }
                match op {
                    OP_EXCHANGE => renames::exchange(&a, &b, &top)?,
                    OP_ASIDE => renames::replace_aside(&a, &b, &top)?,
                    _ => renames::folder_in_use(&a, &b, op == OP_FOLDER_IN_USE, &top)?,
                }
            }
            OP_SYMBOLIC => {
                let dir = l.u8() != 0;
                let (link, target_p) = (l.path(), l.path());
                self.check_real(&link)?;
                self.guard(&link, false)?;
                // Links are not looked for in there.
                if own(&link) {
                    return Err(denied());
                }
                // The link's target (relative to its parent) must stay inside a root.
                let parent = link.parent().ok_or_else(denied)?;
                let real = std::fs::canonicalize(parent.join(&target_p))?;
                if !self.root_ok(&key(&real)) {
                    return Err(denied());
                }
                symbolic(&link, &target_p.to_string_lossy(), dir)?;
            }
            OP_LE_DIR => {
                let p = l.path();
                self.check_real(&p.join("x"))?;
                self.guard(&p, true)?;
                let items = list_here(&p)?;
                r.u32(items.len() as u32);
                for e in items {
                    r.u8(u8::from(e.dir) | u8::from(e.link) << 1);
                    r.u64(e.ino);
                    r.text(&e.name);
                }
            }
            OP_CANONICAL => {
                let p = l.path();
                self.check(&p)?;
                let c = std::fs::canonicalize(&p)?;
                if !self.root_ok(&key(&c)) {
                    return Err(denied());
                }
                r.path(&c);
            }
            OP_INFO => {
                let p = l.path();
                self.check(&p)?;
                self.guard(&p, true)?;
                let m = std::fs::metadata(&p)?;
                r.u8(u8::from(m.is_dir()));
                r.u64(m.len());
            }
            OP_NEW_CHANNEL => {
                let (req_r, req_w) = pipe()?;
                let (rep_r, rep_w) = pipe()?;
                // The guest's endpoints, in its process, already inheritable.
                let a = duplicate_for(req_w.as_raw_handle() as HANDLE, target)?;
                let b = duplicate_for(rep_r.as_raw_handle() as HANDLE, target)?;
                drop(req_w);
                drop(rep_r);
                // This end stays with the broker.
                let broker = Arc::new(Broker {
                    roots: self.roots.clone(),
                    known: self.known.clone(),
                    ports: self.ports.clone(),
                    network: self.network.clone(),
                    grants: self.grants.clone(),
                    container: self.container.clone(),
                    anon: (self.anon.0.clone(), Default::default()),
                    scans: self.scans.clone(),
                    devices: self.devices.clone(),
                    job: AtomicUsize::new(self.job.load(Ordering::Acquire)),
                });
                broker.serve(req_r, rep_w, None);
                r.u64(a as usize as u64);
                r.u64(b as usize as u64);
            }
            OP_SOCKET => {
                let flags = l.u8();
                let udp = flags & 1 != 0;
                let at = q.get(2..).unwrap_or_default();
                if !(16..=28).contains(&at.len()) {
                    return Err(io::Error::from_raw_os_error(ERROR_INVALID));
                }
                let port = u16::from_be_bytes([at[2], at[3]]);
                // Port 0 is a port of its choosing: what a published SCTP port listens on.
                if port != 0
                    && self
                        .ports
                        .as_ref()
                        .is_some_and(|p| !p.contains(&(port, udp)))
                {
                    return Err(denied());
                }
                let s =
                    crate::files::socket::socket_outside(at, udp, flags & 2 != 0, flags & 4 != 0)?;
                let h = duplicate_for(s as HANDLE, target);
                // SAFETY: the guest has its own handle now; this one is ours to close.
                unsafe { windows_sys::Win32::Networking::WinSock::closesocket(s) };
                r.u64(h? as usize as u64);
            }
            OP_MACHINE => {
                use crate::compose::Network;
                let udp = l.u8() != 0;
                let to = q.get(2..).unwrap_or_default();
                if !(16..=28).contains(&to.len()) {
                    return Err(io::Error::from_raw_os_error(ERROR_INVALID));
                }
                let network = *self.network.get().unwrap_or(&Network::Bridge);
                if network == Network::None {
                    return Err(denied());
                }
                let s = crate::files::socket::socket_to_machine(to, udp, network == Network::Host)?;
                let h = duplicate_for(s as HANDLE, target);
                // SAFETY: the guest has its own handle now; this one is ours to close.
                unsafe { windows_sys::Win32::Networking::WinSock::closesocket(s) };
                r.u64(h? as usize as u64);
            }
            OP_ECHO => {
                if self.network.get() == Some(&crate::compose::Network::None) {
                    return Err(denied());
                }
                let request = q.get(1..).unwrap_or_default();
                return Ok(crate::files::socket::icmp::echo_here(request));
            }
            OP_SOCKETS => {
                if self.network.get() != Some(&crate::compose::Network::Host) {
                    return Err(denied());
                }
                return Ok(crate::files::socket::table::packed());
            }
            OP_NAME => {
                let file = file_of(target, l.u64())?;
                return Ok(own_final_name(&file)?.into_bytes());
            }
            OP_CONTROL => {
                let (handle, code, room) = (l.u64(), l.u32(), l.u32() as usize);
                let input = q.get(17..).unwrap_or_default();
                let allowed = match code {
                    FSCTL_GET_REPARSE_POINT | FSCTL_SET_SPARSE | FSCTL_SET_ZERO_DATA => true,
                    FSCTL_SET_REPARSE_POINT => input.starts_with(&TAG_LX_SYMLINK.to_le_bytes()),
                    _ => false,
                };
                if !allowed || input.len() > CONTROL_MAX {
                    return Err(denied());
                }
                let file = file_of(target, handle)?;
                let end = self.end_of(&file).ok_or_else(denied)?;
                let end = match end.get(2..).and_then(|r| r.find(':')) {
                    Some(i) => &end[..i + 2],
                    None => end.as_str(),
                };
                if !self.root_ok(end) {
                    return Err(denied());
                }
                let mut output = vec![0u8; room.min(CONTROL_MAX)];
                let mut n = 0u32;
                // SAFETY: a synchronous handle and buffers of the sizes passed.
                let ok = unsafe {
                    DeviceIoControl(
                        file.as_raw_handle() as HANDLE,
                        code,
                        input.as_ptr().cast(),
                        input.len() as u32,
                        output.as_mut_ptr().cast(),
                        output.len() as u32,
                        &mut n,
                        std::ptr::null_mut(),
                    )
                };
                if ok == 0 {
                    return Err(io::Error::last_os_error());
                }
                output.truncate(n as usize);
                return Ok(output);
            }
            OP_SCANNED => {
                let at = (l.u64(), l.u64(), l.u64());
                if let Some(to) = self.scans.lock().expect("scans").as_ref() {
                    let _ = to.send(at);
                }
            }
            OP_GUI if self.devices.get().is_some_and(|d| d.0) => {
                let give = |h: HANDLE| duplicate_for(h, target);
                return crate::gui::host::request(q.get(1..).unwrap_or_default(), &give);
            }
            OP_AUDIO => {
                let access = self.devices.get().and_then(|d| d.1);
                let request = q.get(1..).unwrap_or_default();
                // SAFETY: the handle of the verified guest.
                let caller = unsafe { GetProcessId(target) };
                return crate::audio::host::guest(request, access, caller).ok_or_else(denied);
            }
            OP_NFS => return Ok(crate::nfs::host::request(q.get(1..).unwrap_or_default())),
            OP_HOOK => {
                // SAFETY: a valid process handle.
                let pid = unsafe { GetProcessId(target) };
                let ctl = crate::status::current_id()
                    .and_then(|id| crate::status::get(id, "ctl_dir"))
                    .ok_or_else(denied)?;
                let request = q.get(1..).unwrap_or_default();
                return Ok(crate::oci_hooks::serve(request, pid, Path::new(&ctl)));
            }
            OP_INPUT if self.devices.get().is_some_and(|d| d.2) => {
                let give = |h: HANDLE| duplicate_for(h, target);
                return crate::input::host::request(q.get(1..).unwrap_or_default(), &give);
            }
            _ => return Err(io::Error::from_raw_os_error(ERROR_INVALID)),
        }
        Ok(r.0)
    }
}

/// Anonymous pipe: `(read, write)`, neither inheritable.
pub fn pipe() -> io::Result<(File, File)> {
    let (mut r, mut w): (HANDLE, HANDLE) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: valid outputs; no security attributes.
    if unsafe { CreatePipe(&mut r, &mut w, std::ptr::null(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: newly created handles, only ours.
    Ok(unsafe { (File::from_raw_handle(r as _), File::from_raw_handle(w as _)) })
}

/// A copy, in the broker, of a file the guest has open, with the access it has there.
fn file_of(guest: HANDLE, handle: u64) -> io::Result<File> {
    let mut own: HANDLE = std::ptr::null_mut();
    // SAFETY: the source is a handle of the verified guest.
    let ok = unsafe {
        DuplicateHandle(
            guest,
            handle as usize as HANDLE,
            GetCurrentProcess(),
            &mut own,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new handle of this process, owned from here on.
    Ok(unsafe { File::from_raw_handle(own.cast()) })
}

/// Copies a handle from the broker to the guest, inheritable (the next fork carries it).
fn duplicate_for(h: HANDLE, target: HANDLE) -> io::Result<HANDLE> {
    let mut new: HANDLE = std::ptr::null_mut();
    // SAFETY: source handle is ours; target is the verified guest.
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            h,
            target,
            &mut new,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(new)
}

#[allow(dead_code)]
const _: u32 = DUPLICATE_CLOSE_SOURCE;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_checks_limits() {
        assert!(inside(r"d:\vol\a", r"d:\vol"));
        assert!(inside(r"d:\vol", r"d:\vol"));
        assert!(inside(r"d:\vol:elfo.perms", r"d:\vol"));
        assert!(!inside(r"d:\volume", r"d:\vol"));
        assert!(!inside(r"d:\other", r"d:\vol"));
    }

    #[test]
    fn message_round_trip() {
        let mut m = Msg::new(7);
        m.path(Path::new(r"D:\a\b ç.txt"));
        m.u64(99);
        let mut l = Reader::new(&m.0);
        assert_eq!(l.u8(), 7);
        assert_eq!(l.path(), PathBuf::from(r"D:\a\b ç.txt"));
        assert_eq!(l.u64(), 99);
    }

    #[test]
    fn messages_that_arrive_together_stay_apart() {
        let (mut r, mut w) = pipe().expect("pipe");
        let long: Vec<u8> = (0..9000u32).map(|i| i as u8).collect();
        let sent = [&b"hello"[..], b"", &long, b"x", &[7; 600], b"end"];
        let messages = sent.map(<[u8]>::to_vec);
        let writer = std::thread::spawn(move || {
            for m in &messages {
                frame_write(&mut w, m).expect("write");
            }
        });
        let mut kept = Vec::new();
        for m in sent {
            assert_eq!(frame_le(&mut r, &mut kept).expect("read"), m);
        }
        writer.join().expect("writer");
        assert!(kept.is_empty() && frame_le(&mut r, &mut kept).is_err());
    }
}
