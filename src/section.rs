//! NT sections (NtCreateSection, NtMapViewOfSection, NtUnmapViewOfSection): native mapping
//! of disk files and of pagefile-backed memory (temp FS). Direct NT calls, without the
//! Win32 layer. NT status is translated to a Linux errno in `errno_of`.

use crate::shape::{Name, Shared};
use crate::sys::errno::{EACCES, EBADF, EINVAL, EIO, ENOMEM};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::OnceLock;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::atomic::{AtomicBool, AtomicU64};
use windows_sys::Wdk::Foundation::{NtClose, OBJECT_ATTRIBUTES};
use windows_sys::Wdk::Storage::FileSystem::{NtCreateSection, NtFlushVirtualMemory};
use windows_sys::Wdk::System::Memory::{NtMapViewOfSection, NtUnmapViewOfSection};
use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS, DuplicateHandle,
    ERROR_ALREADY_EXISTS, GetHandleInformation, GetLastError, HANDLE, HANDLE_FLAG_INHERIT,
    INVALID_HANDLE_VALUE, LUID, NTSTATUS, STATUS_NO_MORE_ENTRIES, SetHandleInformation,
};
use windows_sys::Win32::Security::{
    ACL, ACL_REVISION, AddAccessAllowedAce, AdjustTokenPrivileges, DACL_SECURITY_INFORMATION,
    GetTokenInformation, InitializeAcl, InitializeSecurityDescriptor, LUID_AND_ATTRIBUTES,
    SECURITY_DESCRIPTOR, SetKernelObjectSecurity, SetSecurityDescriptorDacl,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY, TokenAppContainerSid, TokenDefaultDacl,
};
use windows_sys::Win32::Storage::FileSystem::WRITE_DAC;
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_DECOMMIT,
    MEM_EXTENDED_PARAMETER, MEM_FREE, MEM_PRESERVE_PLACEHOLDER, MEM_PRIVATE, MEM_RELEASE,
    MEM_REPLACE_PLACEHOLDER, MEM_RESERVE, MEM_RESERVE_PLACEHOLDER, MEM_RESET,
    MEMORY_BASIC_INFORMATION, MemExtendedParameterAddressRequirements,
    MemExtendedParameterNumaNode, OpenFileMappingW, PAGE_EXECUTE_READWRITE, PAGE_NOACCESS,
    PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY, SEC_COMMIT, SEC_IMAGE, SEC_RESERVE,
    SECTION_ALL_ACCESS, SECTION_MAP_READ, VirtualProtect, VirtualQuery, VirtualUnlock,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION,
};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, GetProcessId, OpenProcess, OpenProcessToken,
    PROCESS_ALL_ACCESS, PROCESS_DUP_HANDLE, PROCESS_SET_INFORMATION,
    THREAD_QUERY_LIMITED_INFORMATION,
};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtAllocateVirtualMemory(
        process: HANDLE,
        base: *mut *mut c_void,
        zero_bits: usize,
        size: *mut usize,
        alloc_type: u32,
        protect: u32,
    ) -> NTSTATUS;
    fn NtAllocateVirtualMemoryEx(
        process: HANDLE,
        base: *mut *mut c_void,
        size: *mut usize,
        alloc_type: u32,
        protect: u32,
        params: *mut c_void,
        param_count: u32,
    ) -> NTSTATUS;
    fn NtFreeVirtualMemory(
        process: HANDLE,
        base: *mut *mut c_void,
        size: *mut usize,
        free_type: u32,
    ) -> NTSTATUS;
    fn NtGetNextThread(
        process: HANDLE,
        after: HANDLE,
        access: u32,
        attributes: u32,
        flags: u32,
        next: *mut HANDLE,
    ) -> NTSTATUS;
    fn NtCreateProcessEx(
        process: *mut HANDLE,
        access: u32,
        attributes: *const c_void,
        parent: HANDLE,
        flags: u32,
        section: HANDLE,
        debug_port: HANDLE,
        token: HANDLE,
        reserved: u32,
    ) -> NTSTATUS;
    fn NtUnmapViewOfSectionEx(process: HANDLE, base: *mut c_void, flags: u32) -> NTSTATUS;
    fn NtMapViewOfSectionEx(
        section: HANDLE,
        process: HANDLE,
        base: *mut *mut c_void,
        offset: *mut i64,
        view_size: *mut usize,
        alloc_type: u32,
        protect: u32,
        params: *mut c_void,
        param_count: u32,
    ) -> NTSTATUS;
}

/// `NtFreeVirtualMemory`: coalesces adjacent placeholders (value from winnt.h).
const MEM_COALESCE_PLACEHOLDERS: u32 = 1;
const MEM_WRITE_WATCH: u32 = 0x0020_0000;

/// The protection a watched reservation is made with, which tells it apart from a placeholder and
/// from an unwatched one (both `PAGE_NOACCESS`) in what Windows says of the address.
const WATCHED: u32 = PAGE_READWRITE;
/// This process has, or had, watched reservations.
static WATCHING: AtomicBool = AtomicBool::new(false);
/// How many watched reservations were rebuilt (`cut`): a thread that faulted meanwhile repeats
/// the access.
pub static CUTS: AtomicU64 = AtomicU64::new(0);

/// SECTION_INHERIT: the view is not inherited by child processes (ViewShare).
const VIEW_SHARE: i32 = 1;

/// Windows allocation granularity: a view's offset must be a multiple of this.
pub const GRAN: u64 = 0x10000;

/// Pseudo-handle of the current process for NT calls (-1).
const CURRENT_PROCESS: HANDLE = -1isize as HANDLE;

/// NT status (negative value = error) to Linux errno. A status outside the list becomes EIO.
pub fn errno_of(st: NTSTATUS) -> i64 {
    match st as u32 {
        0xC000_0017 | 0xC000_012D | 0xC000_0018 => -ENOMEM, // NO_MEMORY, COMMITMENT_LIMIT, CONFLICTING_ADDRESSES
        0xC000_000D => -EINVAL,                             // INVALID_PARAMETER
        0xC000_0022 => -EACCES,                             // ACCESS_DENIED
        0xC000_0008 => -EBADF,                              // INVALID_HANDLE
        0xC000_0046 => -EINVAL, // SECTION_TOO_SMALL: mapping beyond the section size
        _ => -EIO,
    }
}

fn check(st: NTSTATUS) -> Result<(), i64> {
    if st >= 0 { Ok(()) } else { Err(errno_of(st)) }
}

/// Section handle; closes on drop. Mapped views stay valid after it is closed.
pub struct Section(HANDLE);

// SAFETY: kernel object handle, usable from any thread.
unsafe impl Send for Section {}
unsafe impl Sync for Section {}

impl Section {
    pub fn handle(&self) -> u64 {
        self.0 as u64
    }

    /// The section that `process` knows by `handle`, to read.
    pub fn of(process: HANDLE, handle: u64) -> Option<Section> {
        let mut mine = std::ptr::null_mut();
        // SAFETY: a valid output; what is no handle there fails.
        let ok = unsafe {
            DuplicateHandle(
                process,
                handle as HANDLE,
                GetCurrentProcess(),
                &mut mine,
                SECTION_MAP_READ,
                0,
                0,
            )
        };
        (ok != 0).then_some(Section(mine))
    }
}

impl Drop for Section {
    fn drop(&mut self) {
        // SAFETY: handle created by `create_*` and not yet closed.
        unsafe { NtClose(self.0) };
    }
}

impl Section {
    /// Gives another process (or this one) an inheritable handle to the section, which the caller
    /// then owns: returns its value in the destination. `None` if the process is already gone.
    pub fn delivery(&self, pid: u32) -> Option<u32> {
        with_process(pid, |p| {
            let mut h: HANDLE = std::ptr::null_mut();
            // SAFETY: valid handles; the destination receives an inheritable handle.
            let ok = unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    self.0,
                    p,
                    &mut h,
                    0,
                    1,
                    DUPLICATE_SAME_ACCESS,
                )
            };
            crate::ram::common::hand(pid);
            (ok != 0).then_some(h as u32)
        })
        .flatten()
    }
}

/// What a handle that only keeps a section alive is granted: enough to open and map it (query,
/// write, read, execute) and `READ_CONTROL`, which tells it apart from every other handle, so
/// that [`fork`](crate::process) does not give the clone a copy of it.
pub const KEPT_ACCESS: u32 = 0x0002_000F;

impl Section {
    /// Like [`Section::delivery`], but the handle only keeps the section alive: it is not
    /// inherited by the processes `pid` starts.
    pub fn keep_in(&self, pid: u32) -> Option<u32> {
        with_process(pid, |p| {
            let mut h: HANDLE = std::ptr::null_mut();
            // SAFETY: valid handles; the access is a subset of the source's.
            let ok = unsafe {
                DuplicateHandle(GetCurrentProcess(), self.0, p, &mut h, KEPT_ACCESS, 0, 0)
            };
            (ok != 0).then_some(h as u32)
        })
        .flatten()
    }

    /// Takes ownership of handle `h` of this process.
    pub fn owned(h: u32) -> Section {
        Section(h as usize as HANDLE)
    }
}

/// Whether a clone of this process got handle `h`.
pub fn inherited(h: u32) -> bool {
    let mut flags = 0;
    // SAFETY: any value; fails if it is not a handle.
    let ok = unsafe { GetHandleInformation(h as usize as HANDLE, &mut flags) };
    ok != 0 && flags & HANDLE_FLAG_INHERIT != 0
}

/// Own handle for the section that `h` (a handle of this process) refers to.
pub fn duplicate_local(h: u32) -> Result<Section, i64> {
    let mut new: HANDLE = std::ptr::null_mut();
    // SAFETY: `h` was delivered to this process and is still open.
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            h as usize as HANDLE,
            GetCurrentProcess(),
            &mut new,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if ok == 0 {
        Err(-ENOMEM)
    } else {
        Ok(Section(new))
    }
}

/// The process made by [`keeper`]: its pid and the handle that keeps it, which `fork` hands on.
static KEEPER: OnceLock<(u32, usize)> = OnceLock::new();

/// A process that only holds handles, for as long as this one or a clone of it runs. It is an
/// image without a single thread: it never runs, takes no time to end, and Windows drops it, with
/// all it holds, when the last handle to it closes, no matter how the processes that had one
/// ended. `None` if Windows refuses it.
pub fn keeper() -> Option<u32> {
    if let Some(k) = KEEPER.get() {
        return Some(k.0);
    }
    let file = std::fs::File::open(std::env::current_exe().ok()?).ok()?;
    let image = image_of(&file).ok()?;
    let mut made = None;
    for _ in 0..100 {
        made = with_no_thread(&image).ok()?;
        if made.is_some() {
            break;
        }
    }
    let process = made?;
    // SAFETY: the process just made.
    let pid = unsafe {
        SetHandleInformation(process, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
        GetProcessId(process)
    };
    Some(KEEPER.get_or_init(|| (pid, process as usize)).0)
}

/// The section a process is made from.
fn image_of(file: &std::fs::File) -> Result<Section, i64> {
    use std::os::windows::io::AsRawHandle;
    let mut image: HANDLE = null_mut();
    // SAFETY: valid pointers and file.
    check(unsafe {
        NtCreateSection(
            &mut image,
            SECTION_ALL_ACCESS,
            std::ptr::null(),
            std::ptr::null(),
            PAGE_READONLY,
            SEC_IMAGE,
            file.as_raw_handle(),
        )
    })?;
    Ok(Section(image))
}

/// A process of `image` with no thread. Windows ends one when the last handle to it closes, and
/// that can be the handle of whoever looks at the processes of the machine (the OOM killer does),
/// closed before the one asked for here is given. So nobody may look at it until then. Who may open
/// any process ([`only_what_is_ours`]), as an antivirus, still can: `Ok(None)`, and another is to
/// be made.
fn with_no_thread(image: &Section) -> Result<Option<HANDLE>, i64> {
    let mut process: HANDLE = null_mut();
    // Aligned for the list that it holds.
    let mut nobody = [0u32; 64];
    // SAFETY: valid pointers and section; the process starts with no thread. The list lets nobody
    // look at it, and the handle given here has all the access whatever the list says.
    unsafe {
        let nobody: *mut ACL = nobody.as_mut_ptr().cast();
        InitializeAcl(nobody, 256, ACL_REVISION);
        only_set_by_its_maker(nobody);
        let mut descriptor: SECURITY_DESCRIPTOR = std::mem::zeroed();
        let d: *mut c_void = (&raw mut descriptor).cast();
        InitializeSecurityDescriptor(d, 1); // SECURITY_DESCRIPTOR_REVISION
        SetSecurityDescriptorDacl(d, 1, nobody, 0);
        let mut object: OBJECT_ATTRIBUTES = std::mem::zeroed();
        object.Length = size_of::<OBJECT_ATTRIBUTES>() as u32;
        object.SecurityDescriptor = &raw const descriptor;
        check(NtCreateProcessEx(
            &mut process,
            PROCESS_ALL_ACCESS,
            (&raw const object).cast(),
            CURRENT_PROCESS,
            0,
            image.0,
            null_mut(),
            null_mut(),
            0,
        ))?;
        // One that ended takes no handle.
        let mut held: HANDLE = null_mut();
        let there = DuplicateHandle(
            CURRENT_PROCESS,
            image.0,
            process,
            &mut held,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        ) != 0;
        if !there || !open_to_the_usual(process) {
            NtClose(process);
            return Ok(None);
        }
    }
    Ok(Some(process))
}

/// Lets the creator of a process set what it runs with and who may open it, and no more. Under a Job that says on which
/// processors to run, Windows sets them as the process joins it, in the name of its creator and as
/// the list of the process allows: else it is not made (`STATUS_ACCESS_DENIED`).
///
/// # Safety
/// `list` is a valid list with room for two entries.
unsafe fn only_set_by_its_maker(list: *mut ACL) {
    const GIVEN: u32 = PROCESS_SET_INFORMATION | WRITE_DAC;
    // `OWNER RIGHTS` (S-1-3-4): with it the owner has nothing but what is given here.
    let owner: [u32; 3] = [0x0000_0101, 0x0300_0000, 4];
    let mut token: HANDLE = null_mut();
    // Aligned for the pointer it starts with, which points further into it.
    let mut package = [0u64; 16];
    let mut size = 0u32;
    // SAFETY: valid pointers and sizes; the identifiers outlive the calls.
    unsafe {
        AddAccessAllowedAce(list, ACL_REVISION, GIVEN, owner.as_ptr().cast_mut().cast());
        if OpenProcessToken(CURRENT_PROCESS, TOKEN_QUERY, &mut token) == 0 {
            return;
        }
        let known = GetTokenInformation(
            token,
            TokenAppContainerSid,
            package.as_mut_ptr().cast(),
            size_of_val(&package) as u32,
            &mut size,
        );
        NtClose(token);
        // In an AppContainer the list has to let that in too.
        let sid = package[0] as *mut c_void;
        if known != 0 && !sid.is_null() {
            AddAccessAllowedAce(list, ACL_REVISION, GIVEN, sid);
        }
    }
}

/// Gives up the privilege to open any process, and says whether it was there. A PowerShell run as
/// administrator turns it on, and what it starts has it. With it the OOM killer of the container
/// would open a process made by [`with_no_thread`] before its creator has it.
pub fn only_what_is_ours() -> bool {
    const SE_DEBUG_PRIVILEGE: i32 = 20;
    let mut token: HANDLE = null_mut();
    let off = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: LUID {
                LowPart: SE_DEBUG_PRIVILEGE as u32,
                HighPart: 0,
            },
            Attributes: 0,
        }],
    };
    let mut before = off;
    before.PrivilegeCount = 0;
    let mut size = 0u32;
    // SAFETY: valid pointers and sizes, and the token of this process, closed here.
    unsafe {
        let access = TOKEN_QUERY | TOKEN_ADJUST_PRIVILEGES;
        if OpenProcessToken(CURRENT_PROCESS, access, &mut token) == 0 {
            return false;
        }
        let room = size_of_val(&before) as u32;
        AdjustTokenPrivileges(token, 0, &off, room, &mut before, &mut size);
        NtClose(token);
    }
    // What it was is told only of what changed.
    before.PrivilegeCount == 1
}

/// Lets in who Windows would have let into a process made by this one: the list of its token.
fn open_to_the_usual(process: HANDLE) -> bool {
    let mut token: HANDLE = null_mut();
    // Aligned for the pointer it starts with, which points further into it.
    let mut list = [0u64; 512];
    let mut size = 0u32;
    // SAFETY: valid pointers and sizes; the list outlives the calls.
    unsafe {
        if OpenProcessToken(CURRENT_PROCESS, TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let known = GetTokenInformation(
            token,
            TokenDefaultDacl,
            list.as_mut_ptr().cast(),
            size_of_val(&list) as u32,
            &mut size,
        );
        NtClose(token);
        let mut descriptor: SECURITY_DESCRIPTOR = std::mem::zeroed();
        let d: *mut c_void = (&raw mut descriptor).cast();
        known != 0
            && InitializeSecurityDescriptor(d, 1) != 0
            && SetSecurityDescriptorDacl(d, 1, list[0] as *const ACL, 0) != 0
            && SetKernelObjectSecurity(process, DACL_SECURITY_INFORMATION, d) != 0
    }
}

/// Whether the process has any thread, which one made by [`keeper`] does not. `h` can query it.
pub fn has_threads(h: HANDLE) -> bool {
    let mut thread: HANDLE = null_mut();
    // SAFETY: a valid pointer; the handle is closed here.
    unsafe {
        let st = NtGetNextThread(
            h,
            null_mut(),
            THREAD_QUERY_LIMITED_INFORMATION,
            0,
            0,
            &mut thread,
        );
        if st >= 0 {
            CloseHandle(thread);
        }
        st != STATUS_NO_MORE_ENTRIES
    }
}

/// A handle of this process to the section that process `pid` holds as `h`.
pub fn take_from(pid: u32, h: u32) -> Option<u32> {
    with_process(pid, |p| {
        let mut new: HANDLE = std::ptr::null_mut();
        // SAFETY: the kernel validates both processes and the source handle.
        let ok = unsafe {
            DuplicateHandle(
                p,
                h as usize as HANDLE,
                GetCurrentProcess(),
                &mut new,
                0,
                1,
                DUPLICATE_SAME_ACCESS,
            )
        };
        (ok != 0).then_some(new as u32)
    })
    .flatten()
}

/// Closes handle `h` of process `pid` (delivered by `delivery`).
pub fn close_in(pid: u32, h: u32) {
    with_process(pid, |p| {
        // SAFETY: handle delivered to `p` and closed only here.
        unsafe {
            DuplicateHandle(
                p,
                h as usize as HANDLE,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
                0,
                DUPLICATE_CLOSE_SOURCE,
            )
        };
        crate::ram::common::hand(pid);
    });
}

fn with_process<R>(pid: u32, f: impl FnOnce(HANDLE) -> R) -> Option<R> {
    if pid == std::process::id() {
        // SAFETY: pseudo-handle.
        return Some(f(unsafe { GetCurrentProcess() }));
    }
    if let Some(&(_, h)) = KEEPER.get().filter(|k| k.0 == pid) {
        return Some(f(h as HANDLE));
    }
    // SAFETY: handle closed below.
    let p = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, pid) };
    if p.is_null() {
        return None;
    }
    let r = f(p);
    // SAFETY: opened above.
    unsafe { CloseHandle(p) };
    Some(r)
}

/// Section over a disk file, with the same size as the file (without growing the file).
/// `file` needs read access (and write access if `prot` is PAGE_READWRITE).
pub fn create_for_file(file: HANDLE, prot: u32) -> Result<Section, i64> {
    let mut h: HANDLE = null_mut();
    // SAFETY: valid pointers; a null MaximumSize uses the file's current size.
    let st = unsafe {
        NtCreateSection(
            &mut h,
            SECTION_ALL_ACCESS,
            std::ptr::null(),
            std::ptr::null(),
            prot,
            SEC_COMMIT,
            file,
        )
    };
    check(st).map(|()| Section(h))
}

/// Image files mapped whole by the loader: (address, bytes, section over the file).
static IMAGES: std::sync::Mutex<Vec<(u64, u64, std::sync::Arc<Section>)>> =
    std::sync::Mutex::new(Vec::new());

/// Registers the read-only view of `len` bytes at `base` over the image section `h`, which is
/// kept open (and inheritable, for `fork`) so private mappings of its files can be views of it.
pub fn keep_image(base: u64, len: u64, h: HANDLE) {
    // SAFETY: a handle of this process, owned from here on.
    unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
    let mut all = IMAGES.lock().expect("image sections mutex poisoned");
    all.push((base, len, std::sync::Arc::new(Section(h))));
}

/// The image views: `(address, bytes, handle of the section)`.
pub fn images() -> Vec<(u64, u64, u64)> {
    let all = IMAGES.lock().expect("image sections mutex poisoned");
    all.iter()
        .map(|(at, len, sec)| (*at, *len, sec.handle()))
        .collect()
}

/// Maps the image views again, at the same addresses, to drop their page tables: indexing the
/// image touched pages all over it, and every fork would copy those tables (1.4 ms each for an
/// 800 MB image). Called before the guest starts, while no other thread reads the views.
pub fn refresh_images() {
    for (base, len, sec) in IMAGES.lock().expect("image sections mutex poisoned").iter() {
        unmap(*base);
        // The slices handed out keep pointing here: without the view, nothing can go on.
        if map(sec, 0, *len, PAGE_READONLY, Some(*base)).is_err() {
            eprintln!("[loader] the image could not be mapped again");
            std::process::abort();
        }
    }
}

/// The image section holding the byte at `ptr`, and its offset there.
pub fn image_at(ptr: u64) -> Option<(std::sync::Arc<Section>, u64)> {
    let all = IMAGES.lock().expect("image sections mutex poisoned");
    all.iter()
        .find(|(base, len, _)| (*base..base + len).contains(&ptr))
        .map(|(base, _, sec)| (std::sync::Arc::clone(sec), ptr - base))
}

/// Size of the image file `sec` is over, or `None` if it is not an image section.
pub fn image_size(sec: &std::sync::Arc<Section>) -> Option<u64> {
    let all = IMAGES.lock().expect("image sections mutex poisoned");
    all.iter()
        .find(|(_, _, s)| std::sync::Arc::ptr_eq(s, sec))
        .map(|&(_, len, _)| len)
}

/// Pagefile-backed memory section of `size` bytes (temp FS). The contents vanish when the last
/// reference closes.
#[cfg(test)]
pub fn create_anon(size: u64) -> Result<Section, i64> {
    let max = size as i64;
    let mut h: HANDLE = null_mut();
    // SAFETY: valid pointers; with no backing file, the section lives in the pagefile.
    let st = unsafe {
        NtCreateSection(
            &mut h,
            SECTION_ALL_ACCESS,
            std::ptr::null(),
            &max,
            PAGE_READWRITE,
            SEC_COMMIT,
            null_mut(),
        )
    };
    check(st).map(|()| Section(h))
}

/// Named pagefile section of a `T`, plus the mutex of the same name: memory that all
/// Elfo processes share (the lock table). Starts zeroed and vanishes with the last process.
pub fn with_name<T: Shared>(name: &Name<T>) -> Option<(Section, HANDLE)> {
    let (h, _) = create_whole(name)?;
    // SAFETY: a name that ends in zero.
    let m = unsafe { CreateMutexW(std::ptr::null(), 0, name.with("-m").as_ptr()) };
    (!m.is_null()).then_some((h, m))
}

/// Creates or opens the section of a `T` called `name`, and tells whether it was there.
fn create_whole<T: Shared>(name: &Name<T>) -> Option<(Section, bool)> {
    let size = size_of::<T>() as u64;
    let section = name.wide();
    // SAFETY: zero-terminated names; no backing file.
    let h = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            PAGE_READWRITE,
            (size >> 32) as u32,
            size as u32,
            section.as_ptr(),
        )
    };
    // SAFETY: no preconditions.
    let there = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    (!h.is_null()).then(|| (Section(h), there))
}

/// The `T` that all who know `name` share, zeroed for the first, and whether it was there. The
/// name lasts, and the view, until the process ends.
pub fn share<T: Shared>(name: &Name<T>) -> Option<(*const T, bool)> {
    let (section, there) = create_whole(name)?;
    let view = map(&section, 0, size_of::<T>() as u64, PAGE_READWRITE, None).ok()?;
    std::mem::forget(section);
    Some((view.base as *const T, there))
}

/// The same of one that somebody has; its name does not last for it.
pub fn shared<T: Shared>(name: &Name<T>) -> Option<*const T> {
    // SAFETY: a name that ends in zero; the view holds the section after the handle is closed.
    unsafe {
        let h = OpenFileMappingW(FILE_MAP_ALL_ACCESS, 0, name.wide().as_ptr());
        if h.is_null() {
            return None;
        }
        let view = map(&Section(h), 0, size_of::<T>() as u64, PAGE_READWRITE, None).ok()?;
        Some(view.base as *const T)
    }
}

/// Reserve-only pagefile section: `size` bytes of address space, with no memory charged. Pages
/// come into existence with `commit` on a view of it, and apply to all views of the section.
pub fn create_reserve(size: u64) -> Result<Section, i64> {
    let max = size as i64;
    let mut h: HANDLE = null_mut();
    // SAFETY: valid pointers; no backing file.
    let st = unsafe {
        NtCreateSection(
            &mut h,
            SECTION_ALL_ACCESS,
            std::ptr::null(),
            &max,
            PAGE_READWRITE,
            SEC_RESERVE,
            null_mut(),
        )
    };
    check(st).map(|()| Section(h))
}

/// [`create_reserve`] for code: its views may be executable, and `fork` children inherit it.
pub fn create_code(size: u64) -> Result<Section, i64> {
    let max = size as i64;
    let mut h: HANDLE = null_mut();
    // SAFETY: valid pointers; no backing file. The handle is a new one of this process.
    let st = unsafe {
        let st = NtCreateSection(
            &mut h,
            SECTION_ALL_ACCESS,
            std::ptr::null(),
            &max,
            PAGE_EXECUTE_READWRITE,
            SEC_RESERVE,
            null_mut(),
        );
        if st >= 0 {
            SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
        }
        st
    };
    check(st).map(|()| Section(h))
}

/// Commits `parts`, one after the other, at `off` of a section made by [`create_code`].
pub fn write_code(sec: &Section, off: u64, parts: [&[u8]; 2]) -> Result<(), i64> {
    let len = parts.iter().map(|p| p.len() as u64).sum();
    // The protection of the commit bounds that of every view, and that of this one bounds it.
    let view = map(sec, off, len, PAGE_EXECUTE_READWRITE, None)?;
    let done = commit_as(view.user, len, PAGE_EXECUTE_READWRITE);
    if done.is_ok() {
        let mut at = view.user;
        for p in parts {
            // SAFETY: just committed, inside the view.
            unsafe { crate::mem::slice_mut(at, p.len()) }.copy_from_slice(p);
            at += p.len() as u64;
        }
    }
    unmap(view.base);
    done
}

/// Creates or opens the reserve-only section called `name`, that begins with a `T`.
pub fn create_named<T: Shared>(size: u64, name: &Name<T>) -> Result<Section, i64> {
    // SAFETY: valid pointers; no backing file.
    let h = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            PAGE_READWRITE | SEC_RESERVE,
            (size >> 32) as u32,
            size as u32,
            name.wide().as_ptr(),
        )
    };
    if h.is_null() {
        Err(-ENOMEM)
    } else {
        Ok(Section(h))
    }
}

/// Commits [addr, addr+len) inside a view of a reserve-only section. Pages already committed are
/// left as they are (the contents do not change).
pub fn commit(addr: u64, len: u64) -> Result<(), i64> {
    commit_as(addr, len, PAGE_READWRITE)
}

fn commit_as(addr: u64, len: u64, prot: u32) -> Result<(), i64> {
    let mut base = addr as *mut c_void;
    let mut size = len as usize;
    // SAFETY: the kernel validates the range; it only acts on the given view.
    let st = unsafe {
        NtAllocateVirtualMemory(CURRENT_PROCESS, &mut base, 0, &mut size, MEM_COMMIT, prot)
    };
    check(st)
}

/// Applies `prot` (Win32) to [addr, addr+len), already committed.
pub fn protect(addr: u64, len: u64, prot: u32) -> Result<(), i64> {
    let mut before = 0u32;
    // SAFETY: the kernel validates the range; failure has no effect.
    let ok = unsafe { VirtualProtect(addr as *const c_void, len as usize, prot, &mut before) };
    if ok == 0 { Err(-ENOMEM) } else { Ok(()) }
}

/// Walks the regions of [addr, addr+len): (start, bytes, kernel information).
pub fn regions(
    addr: u64,
    len: u64,
    mut f: impl FnMut(u64, u64, &MEMORY_BASIC_INFORMATION) -> Result<(), i64>,
) -> Result<(), i64> {
    let end = addr + len;
    let mut a = addr;
    while a < end {
        // SAFETY: the structure is only integers and pointers; zeroed is valid as an output.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: correct pointer and size of the output structure.
        let n = unsafe {
            VirtualQuery(
                a as *const c_void,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if n == 0 {
            return Err(-ENOMEM);
        }
        let end = (info.BaseAddress as u64 + info.RegionSize as u64).min(end);
        f(a, end - a, &info)?;
        a = end;
    }
    Ok(())
}

/// Takes [addr, addr+len) out of the working set: the pages come back when touched.
pub fn trim(addr: u64, len: u64) {
    // SAFETY: unlocking pages that are not locked only removes them from the working set; the
    // "not locked" error it returns for that is expected.
    unsafe { VirtualUnlock(addr as *const c_void, len as usize) };
}

/// Signals that the contents of [addr, addr+len) no longer matter (`MEM_RESET`): the whole pages
/// of the range can leave RAM without going to the pagefile.
pub fn discard(addr: u64, len: u64) {
    let begin = addr.next_multiple_of(4096);
    let end = (addr + len) & !4095;
    if begin >= end {
        return;
    }
    let mut base = begin as *mut c_void;
    let mut size = (end - begin) as usize;
    // SAFETY: range committed by the caller; MEM_RESET changes neither protection nor commit.
    unsafe {
        NtAllocateVirtualMemory(
            CURRENT_PROCESS,
            &mut base,
            0,
            &mut size,
            MEM_RESET,
            PAGE_READWRITE,
        );
        // Unlocking a page that is not locked removes it from the working set.
        VirtualUnlock(begin as *const c_void, (end - begin) as usize);
    }
}

/// Maps `len` bytes of `sec` into the placeholder that starts at `addr` (of the same size).
pub fn fill(addr: u64, sec: &Section, off: u64, len: u64, prot: u32) -> Result<(), i64> {
    let mut base = addr as *mut c_void;
    let mut off = off as i64;
    let mut size = len as usize;
    // SAFETY: `addr` is a placeholder of `len` bytes, replaced by the view.
    let st = unsafe {
        NtMapViewOfSectionEx(
            sec.0,
            CURRENT_PROCESS,
            &mut base,
            &mut off,
            &mut size,
            MEM_REPLACE_PLACEHOLDER,
            prot,
            null_mut(),
            0,
        )
    };
    check(st)
}

/// Undoes the view at `addr`, leaving a placeholder: the address stays reserved and access faults.
pub fn empty(addr: u64) {
    // SAFETY: `addr` is the base of a view that replaced a placeholder.
    unsafe {
        NtUnmapViewOfSectionEx(
            CURRENT_PROCESS,
            addr as *mut c_void,
            MEM_PRESERVE_PLACEHOLDER,
        )
    };
    // Only now: the killer may look in between.
    crate::charge::no_longer_mapped(addr);
}

/// Reserves `len` bytes of address space as a placeholder (`at`: requested address, multiple of 64 KB).
pub fn reserve_placeholder(at: Option<u64>, len: u64) -> Result<u64, i64> {
    let mut base: *mut c_void = at.map_or(null_mut(), |a| a as *mut c_void);
    let mut size = len as usize;
    // SAFETY: reserves address space without memory; failure has no effect.
    let st = unsafe {
        NtAllocateVirtualMemoryEx(
            CURRENT_PROCESS,
            &mut base,
            &mut size,
            MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
            PAGE_NOACCESS,
            null_mut(),
            0,
        )
    };
    check(st).map(|()| base as u64)
}

/// `len` bytes for reading and writing anywhere in [from, to), both multiples of 64 KB, as low as
/// there is room or, with `top`, as high.
pub fn commit_within(len: u64, from: u64, to: u64, top: bool) -> Option<u64> {
    if from >= to || to - from < len {
        return None;
    }
    let mut bounds = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: from as *mut c_void,
        HighestEndingAddress: (to - 1) as *mut c_void,
        Alignment: 0,
    };
    // SAFETY: plain data.
    let mut parameter: MEM_EXTENDED_PARAMETER = unsafe { std::mem::zeroed() };
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut bounds).cast();
    let mut base: *mut c_void = null_mut();
    let mut size = len as usize;
    const MEM_TOP_DOWN: u32 = 0x10_0000;
    let extra = if top { MEM_TOP_DOWN } else { 0 };
    // SAFETY: a new range, chosen by the kernel; `parameter` and what it points to outlive the call.
    let st = unsafe {
        NtAllocateVirtualMemoryEx(
            CURRENT_PROCESS,
            &mut base,
            &mut size,
            MEM_RESERVE | MEM_COMMIT | extra,
            PAGE_READWRITE,
            (&raw mut parameter).cast(),
            1,
        )
    };
    check(st).ok().map(|()| base as u64)
}

/// Splits or coalesces (`mode`) placeholders in [addr, addr+len).
fn adjust_placeholder(addr: u64, len: u64, mode: u32) -> Result<(), i64> {
    let mut b = addr as *mut c_void;
    let mut l = len as usize;
    // SAFETY: the kernel validates that the range is made of placeholders (or part of just one).
    let st = unsafe { NtFreeVirtualMemory(CURRENT_PROCESS, &mut b, &mut l, MEM_RELEASE | mode) };
    check(st)
}

/// Allocation (reserve, placeholder or view) containing `addr`: (start, end, is it a watched
/// reservation).
fn allocation(addr: u64) -> Result<(u64, u64, bool), i64> {
    let query = |a: u64| {
        // SAFETY: the structure is only integers and pointers; zeroed is valid as an output.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: correct pointer and size of the output structure.
        let n = unsafe {
            VirtualQuery(
                a as *const c_void,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        (n != 0 && info.State != MEM_FREE).then(|| {
            (
                info.AllocationBase as u64,
                info.BaseAddress as u64 + info.RegionSize as u64,
                info.Type == MEM_PRIVATE && info.AllocationProtect == WATCHED,
            )
        })
    };
    let (base, mut end, watched) = query(addr).ok_or(-ENOMEM)?;
    // Without `--memory`, what `allocate_committed` made looks the same and can be split.
    let watched = watched && WATCHING.load(SeqCst);
    while let Some((b, f, _)) = query(end) {
        if b != base {
            break;
        }
        end = f;
    }
    Ok((base, end, watched))
}

/// Turns [addr, addr+len), entirely free (placeholders and what `return_private` held), into a
/// single placeholder.
pub fn isolate(addr: u64, len: u64) -> Result<(), i64> {
    let end = addr + len;
    let mut a = addr;
    let mut pieces = 0;
    while a < end {
        let (base, top, watched) = allocation(a)?;
        let b = top.min(end);
        if watched && (base < a || top > b) {
            cut(base, top, a, b)?;
        } else if watched || base < a || top > b {
            adjust_placeholder(a, b - a, MEM_PRESERVE_PLACEHOLDER)?;
        }
        pieces += 1;
        a = b;
    }
    if pieces > 1 {
        adjust_placeholder(addr, len, MEM_COALESCE_PLACEHOLDERS)?;
    }
    Ok(())
}

/// Pages of [addr, addr+len), committed and readable, that have content: `(address, bytes)`. The
/// others are not read, which would make Windows give them memory.
fn contents(addr: u64, len: u64) -> Result<Vec<(u64, Vec<u8>)>, i64> {
    const PAGE: usize = 4096;
    let mut found: Vec<(u64, Vec<u8>)> = Vec::new();
    let pages: Vec<u64> = (addr..addr + len).step_by(PAGE).collect();
    for batch in pages.chunks(4096) {
        let mut info: Vec<PSAPI_WORKING_SET_EX_INFORMATION> = batch
            .iter()
            .map(|&p| {
                // SAFETY: plain data.
                let mut i: PSAPI_WORKING_SET_EX_INFORMATION = unsafe { std::mem::zeroed() };
                i.VirtualAddress = p as *mut c_void;
                i
            })
            .collect();
        let bytes = size_of_val(info.as_slice()) as u32;
        // SAFETY: the array of the size passed.
        if unsafe { K32QueryWorkingSetEx(CURRENT_PROCESS, info.as_mut_ptr().cast(), bytes) } == 0 {
            return Err(-ENOMEM);
        }
        for (i, &p) in info.iter().zip(batch) {
            // SAFETY: the flags word of the union.
            let v = unsafe { i.VirtualAttributes.Flags };
            // Neither in memory nor anywhere else: never touched.
            if v & 1 == 0 && (v >> 22) & 3 == 0 {
                continue;
            }
            // SAFETY: committed and readable, as the caller promises.
            let page = unsafe { crate::mem::slice(p, PAGE) };
            match found.last_mut() {
                Some((at, data)) if *at + data.len() as u64 == p => data.extend_from_slice(page),
                _ => found.push((p, page.to_vec())),
            }
        }
    }
    Ok(found)
}

/// Takes the free range [a, b) out of the watched reservation [base, top), as a placeholder.
/// Windows only releases a watched reservation whole, so what is left on each side is made again
/// with what it had. Another thread that touches it meanwhile faults and repeats the access (see
/// `mm::missing`).
fn cut(base: u64, top: u64, a: u64, b: u64) -> Result<(), i64> {
    let here = 0u8;
    if (base..top).contains(&(&raw const here as u64)) {
        // The stack this runs on cannot go away.
        return Err(-ENOMEM);
    }
    let sides = [(base, a - base), (b, top - b)];
    let mut committed = Vec::new();
    for (at, len) in sides {
        regions(at, len, |r, n, info| {
            if info.State == MEM_COMMIT {
                committed.push((r, n, info.Protect));
            }
            Ok(())
        })?;
    }
    // Read-only first: nobody writes to what was already copied.
    let saved = committed
        .iter()
        .map(|&(r, n, _)| protect(r, n, PAGE_READONLY).and_then(|()| contents(r, n)))
        .collect::<Result<Vec<_>, _>>()
        .and_then(|s| {
            release(base, top - base)?;
            Ok(s)
        });
    let saved = match saved {
        Ok(s) => s,
        Err(e) => {
            for (r, n, prot) in committed {
                let _ = protect(r, n, prot);
            }
            CUTS.fetch_add(1, SeqCst);
            return Err(e);
        }
    };
    for (at, len) in sides {
        if len != 0 {
            adjust_placeholder(at, len, MEM_PRESERVE_PLACEHOLDER)?;
            reserve(at, len, true)?;
        }
    }
    put_back(&committed, &saved)?;
    CUTS.fetch_add(1, SeqCst);
    Ok(())
}

/// Commits each region of `committed` again, with the pages of `saved`. Once committed it can be
/// written, and reads as zeros until it has its contents: no other thread may run in between, or
/// what it writes there is lost.
fn put_back(committed: &[(u64, u64, u32)], saved: &[Vec<(u64, Vec<u8>)>]) -> Result<(), i64> {
    if committed.is_empty() {
        return Ok(());
    }
    let _turn = crate::others::turn();
    let stopped = crate::others::stop();
    // Nothing here allocates or takes a lock: a stopped thread may have it.
    let mut result = Ok(());
    for (&(r, n, prot), pages) in committed.iter().zip(saved) {
        result = commit(r, n).and_then(|()| {
            for (at, data) in pages {
                // SAFETY: just committed as read-write, with the lock of the memory map held.
                unsafe {
                    std::ptr::copy_nonoverlapping(data.as_ptr(), *at as *mut u8, data.len());
                }
            }
            protect(r, n, prot)
        });
        if result.is_err() {
            break;
        }
    }
    if stopped {
        crate::others::go_on();
    }
    result
}

/// Turns the private reservation [addr, addr+len), whole, back into a placeholder.
pub fn release(addr: u64, len: u64) -> Result<(), i64> {
    adjust_placeholder(addr, len, MEM_PRESERVE_PLACEHOLDER)
}

/// End of the first watched reservation in the free range [addr, addr+len) that also has memory
/// in use, outside the free range [lo, hi): a view there would make it be cut.
pub fn in_use(addr: u64, len: u64, lo: u64, hi: u64) -> Option<u64> {
    if !WATCHING.load(SeqCst) {
        return None;
    }
    let mut a = addr;
    while a < addr + len {
        let (base, top, watched) = allocation(a).ok()?;
        if watched && (base < lo || top > hi) {
            return Some(top);
        }
        a = top;
    }
    None
}

/// Makes the free range [addr, addr+len) private memory, reserved without commit.
pub fn allocate_private(addr: u64, len: u64) -> Result<(), i64> {
    let watch = crate::charge::on();
    if watch {
        WATCHING.store(true, SeqCst);
    }
    if !WATCHING.load(SeqCst) {
        isolate(addr, len)?;
        return reserve(addr, len, false);
    }
    let end = addr + len;
    let mut a = addr;
    while a < end {
        let from = a;
        let mut held = false;
        while a < end && !held {
            let (_, top, watched) = allocation(a)?;
            held = watched;
            if !held {
                a = top.min(end);
            }
        }
        if a > from {
            isolate(from, a - from)?;
            reserve(from, a - from, watch)?;
        }
        if held {
            // Already reserved, and without pages.
            a = allocation(a)?.1;
        }
    }
    Ok(())
}

/// [`allocate_private`] with the pages committed for reading and writing, in a single call to
/// Windows, for what most programs ask: a range inside one placeholder. False, with nothing
/// allocated, when it is not that, or Windows refuses.
pub fn allocate_committed(addr: u64, len: u64) -> bool {
    let watch = crate::charge::on();
    if watch {
        WATCHING.store(true, SeqCst);
    }
    let end = addr + len;
    // SAFETY: the structure is only integers and pointers; zeroed is valid as an output.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: correct pointer and size of the output structure.
    let n = unsafe {
        VirtualQuery(
            addr as *const c_void,
            &mut info,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    // The kernel looks at no more than this region: what follows it can take long to query.
    let (base, top) = (
        info.AllocationBase as u64,
        info.BaseAddress as u64 + info.RegionSize as u64,
    );
    if n == 0
        || info.State != MEM_RESERVE
        || info.Type != MEM_PRIVATE
        || info.AllocationProtect != PAGE_NOACCESS
        || top < end
    {
        return false;
    }
    if (base < addr || top > end)
        && adjust_placeholder(addr, len, MEM_PRESERVE_PLACEHOLDER).is_err()
    {
        return false;
    }
    let extra = MEM_COMMIT | if watch { MEM_WRITE_WATCH } else { 0 };
    replace(addr, len, extra, PAGE_READWRITE).is_ok()
}

/// Replaces the placeholder [addr, addr+len) with a private reservation, without commit. While
/// memory plus swap is bounded, Windows also notes which pages are written (`watch`): a trimmed
/// page of zeros looks never touched, but stays in that note, which the OOM killer reads.
fn reserve(addr: u64, len: u64, watch: bool) -> Result<(), i64> {
    if watch {
        replace(addr, len, MEM_WRITE_WATCH, WATCHED)
    } else {
        replace(addr, len, 0, PAGE_NOACCESS)
    }
}

/// Replaces the placeholder [addr, addr+len) with a private reservation made with `extra`
/// allocation flags and `protect`.
fn replace(addr: u64, len: u64, extra: u32, protect: u32) -> Result<(), i64> {
    let mut base = addr as *mut c_void;
    let mut size = len as usize;
    // `cpuset_mems` on a machine with several memory nodes: the pages come from these.
    let node = crate::limits::memory_node();
    let mut preferred = node.map(|n| {
        // SAFETY: plain data.
        let mut p: MEM_EXTENDED_PARAMETER = unsafe { std::mem::zeroed() };
        p.Anonymous1._bitfield = MemExtendedParameterNumaNode as u64;
        p.Anonymous2.ULong = n;
        p
    });
    let (parameters, count) = preferred
        .as_mut()
        .map_or((null_mut(), 0), |p| (std::ptr::from_mut(p), 1));
    // SAFETY: `addr` is a placeholder of exactly `len` bytes; `parameters` holds `count`.
    let st = unsafe {
        NtAllocateVirtualMemoryEx(
            CURRENT_PROCESS,
            &mut base,
            &mut size,
            MEM_RESERVE | MEM_REPLACE_PLACEHOLDER | extra,
            protect,
            parameters.cast(),
            count,
        )
    };
    check(st)
}

/// Turns the range [addr, addr+len) of private reservations back into a placeholder. NT allows releasing a
/// piece from the middle, and the rest keeps its contents. Not so if the reservation is watched:
/// the piece only loses its pages, and the reservation (start, end) is returned, for the caller to
/// `release` once all of it is free.
pub fn return_private(addr: u64, len: u64) -> Result<Vec<(u64, u64)>, i64> {
    // One reservation, or a piece of an unwatched one: Windows refuses anything else untouched.
    // Asking it first what is there takes longer than this, next to a large free range.
    if release(addr, len).is_ok() {
        return Ok(Vec::new());
    }
    let end = addr + len;
    let mut a = addr;
    let mut held = Vec::new();
    while a < end {
        let (base, top, watched) = allocation(a)?;
        let b = top.min(end);
        if watched && (base < a || top > b) {
            decommit(a, b - a)?;
            held.push((base, top));
        } else {
            release(a, b - a)?;
        }
        a = b;
    }
    Ok(held)
}

/// Drops the pages of [addr, addr+len), inside one private reservation.
fn decommit(addr: u64, len: u64) -> Result<(), i64> {
    let mut base = addr as *mut c_void;
    let mut size = len as usize;
    // SAFETY: the kernel validates the range; the caller gives memory nobody uses any more.
    check(unsafe { NtFreeVirtualMemory(CURRENT_PROCESS, &mut base, &mut size, MEM_DECOMMIT) })
}

/// Mapped view of a section. `user` is the address the guest receives (base + offset
/// within the granularity). `size` is the real size of the mapped view.
pub struct View {
    pub base: u64,
    #[cfg_attr(not(test), allow(dead_code))]
    pub user: u64,
}

/// Maps `len` bytes of the section starting at `off` (any page alignment).
/// `at` requests a fixed address (used to remap in the same place after growth).
pub fn map(sec: &Section, off: u64, len: u64, prot: u32, at: Option<u64>) -> Result<View, i64> {
    let aligned = off & !(GRAN - 1);
    let delta = off - aligned;
    let size = len + delta;
    let mut base: *mut c_void = at.map_or(null_mut(), |a| (a - delta) as *mut c_void);
    let mut sec_off = aligned as i64;
    let mut vsize = size as usize;
    // SAFETY: valid pointers; the kernel validates address, protection and range.
    let st = unsafe {
        NtMapViewOfSection(
            sec.0,
            CURRENT_PROCESS,
            &mut base,
            0,
            0,
            &mut sec_off,
            &mut vsize,
            VIEW_SHARE,
            0,
            prot,
        )
    };
    check(st)?;
    let base = base as u64;
    Ok(View {
        base,
        user: base + delta,
    })
}

/// Where the loader maps the files that are cache on Linux (see `RamNode::define_cached`), and only
/// them: the OOM killer, which sees the process from outside, knows by the address that nobody is
/// to be killed for these pages.
pub const CACHE: std::ops::Range<u64> = 0x3000_0000_0000..0x4000_0000_0000;

/// And here the other files in memory. They are charged, but by what was written to them
/// (`ram::written`), and not again in each process that has a view of them.
pub const FILES: std::ops::Range<u64> = 0x2800_0000_0000..0x3000_0000_0000;

/// Maps the first `len` bytes of the section, to read and write, in `place`.
pub fn map_in(place: std::ops::Range<u64>, sec: &Section, len: u64) -> Result<u64, i64> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let size = len.next_multiple_of(GRAN);
    let room = place.end - place.start;
    // It takes long to come round to what is still in use; what is long-lived is jumped over.
    for _ in 0..1024 {
        let at = NEXT.fetch_add(size, SeqCst) % room;
        if at + size > room {
            continue;
        }
        if let Ok(v) = map(sec, 0, len, PAGE_READWRITE, Some(place.start + at)) {
            return Ok(v.base);
        }
    }
    // Anywhere, and charged.
    map(sec, 0, len, PAGE_READWRITE, None).map(|v| v.base)
}

/// Undoes a view mapped by `map`.
pub fn unmap(base: u64) {
    // SAFETY: `base` came from `map`; undoing an already-undone view fails with no effect.
    unsafe { NtUnmapViewOfSection(CURRENT_PROCESS, base as *const c_void) };
}

/// Writes the range [addr, addr+len) of a view back to the file (msync).
pub fn flush(addr: u64, len: u64) -> Result<(), i64> {
    let mut a = addr as *mut c_void;
    let mut l = len as usize;
    let mut iosb: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: valid pointers; the kernel validates the range.
    let st = unsafe { NtFlushVirtualMemory(CURRENT_PROCESS, &mut a, &mut l, &mut iosb) };
    check(st)
}

/// Section and view protection for a file mapping.
/// Private uses copy-on-write (PAGE_WRITECOPY); shared uses direct read/write.
pub fn file_prot(shared: bool, writable: bool) -> u32 {
    if !shared {
        PAGE_WRITECOPY
    } else if writable {
        PAGE_READWRITE
    } else {
        PAGE_READONLY
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawHandle;

    /// Another process that looks at each new one, as the OOM killer does, does not take it away.
    #[test]
    fn a_process_without_threads_is_kept_while_others_look() {
        #[link(name = "ntdll")]
        unsafe extern "system" {
            fn NtGetNextProcess(
                after: HANDLE,
                access: u32,
                attributes: u32,
                flags: u32,
                next: *mut HANDLE,
            ) -> NTSTATUS;
        }
        // As the killer does.
        let any = only_what_is_ours();
        crate::trace::print(&format!("this process could open any other: {any}\n"));
        assert!(!only_what_is_ours());
        const LAST_FIRST: u32 = 1;
        const QUERY: u32 = 0x1000;
        let file = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
        let image = image_of(&file).unwrap();
        let done = AtomicBool::new(false);
        std::thread::scope(|s| {
            for _ in 0..2 {
                s.spawn(|| {
                    while !done.load(SeqCst) {
                        let mut h: HANDLE = null_mut();
                        // SAFETY: a valid pointer; the handle is closed here.
                        unsafe {
                            if NtGetNextProcess(null_mut(), QUERY, 0, LAST_FIRST, &mut h) >= 0 {
                                NtClose(h);
                            }
                        }
                    }
                });
            }
            let mut wrong = None;
            for turn in 0..500 {
                let made = match with_no_thread(&image) {
                    Ok(made) => made,
                    Err(e) => {
                        wrong = Some((turn, "not made", e));
                        break;
                    }
                };
                if let Some(process) = made {
                    let mut h: HANDLE = null_mut();
                    // SAFETY: valid handles; closing the process drops what it holds.
                    let took = unsafe {
                        let me = CURRENT_PROCESS;
                        let same = DUPLICATE_SAME_ACCESS;
                        DuplicateHandle(me, image.0, process, &mut h, 0, 0, same)
                    };
                    if took == 0 {
                        let e = std::io::Error::last_os_error().raw_os_error();
                        wrong = Some((turn, "ended", i64::from(e.unwrap_or(0))));
                    }
                    // SAFETY: made above.
                    unsafe { NtClose(process) };
                }
            }
            done.store(true, SeqCst);
            assert_eq!(wrong, None);
        });
    }

    #[test]
    fn two_views_of_the_same_section_share_memory() {
        let sec = create_anon(4096).expect("anonymous section");
        let a = map(&sec, 0, 4096, PAGE_READWRITE, None).expect("view A");
        let b = map(&sec, 0, 4096, PAGE_READWRITE, None).expect("view B");
        // SAFETY: 4096-byte views mapped above and still alive.
        unsafe {
            *(a.user as *mut u8) = 42;
            assert_eq!(*(b.user as *const u8), 42);
        }
        unmap(a.base);
        unmap(b.base);
    }

    #[test]
    fn placeholder_accepts_view_and_private_memory_at_4k() {
        const P: u64 = 4096;
        let base = reserve_placeholder(None, 0x20000).expect("placeholder");
        let sec = create_anon(0x4000).expect("anonymous section");
        // Two views of the same range on adjacent pages, and private memory next to them.
        for a in [base + P, base + 2 * P] {
            isolate(a, P).expect("isolate");
            fill(a, &sec, P, P, PAGE_READWRITE).expect("4 KB view");
        }
        allocate_private(base + 3 * P, 2 * P).expect("private");
        commit(base + 3 * P, 2 * P).expect("commit");
        // SAFETY: pages mapped and committed above.
        unsafe {
            *((base + P) as *mut u8) = 7;
            assert_eq!(*((base + 2 * P) as *const u8), 7);
            *((base + 4 * P) as *mut u8) = 9;
        }
        // Releasing only the first private page leaves its neighbor alone; afterwards everything coalesces.
        return_private(base + 3 * P, P).expect("return");
        // SAFETY: the second private page is still committed.
        assert_eq!(unsafe { *((base + 4 * P) as *const u8) }, 9);
        return_private(base + 4 * P, P).expect("return");
        empty(base + P);
        empty(base + 2 * P);
        isolate(base, 0x20000).expect("everything back into one placeholder");
    }

    /// Windows does not split a watched reservation (what `--memory` uses): the rest of it has to
    /// survive a piece being freed, reserved again and replaced by a view.
    #[test]
    fn a_piece_of_a_watched_reservation_can_be_replaced() {
        const P: u64 = 4096;
        let base = reserve_placeholder(None, 0x20000).expect("placeholder");
        reserve(base, 0x20000, true).expect("watched");
        WATCHING.store(true, SeqCst);
        commit(base, 0x10000).expect("commit");
        for i in 0..4 {
            // SAFETY: pages committed above.
            unsafe { *((base + i * P) as *mut u8) = 1 + i as u8 };
        }
        protect(base, P, PAGE_READONLY).expect("protect");
        let whole = vec![(base, base + 0x20000)];
        assert_eq!(return_private(base + P, 2 * P).expect("return"), whole);
        // As anonymous memory it is the same reservation, with new pages.
        allocate_private(base + P, P).expect("private");
        commit(base + P, P).expect("commit");
        // SAFETY: just committed.
        assert_eq!(unsafe { *((base + P) as *const u8) }, 0);
        assert_eq!(return_private(base + P, P).expect("return"), whole);
        // As a view it leaves two reservations.
        let sec = create_anon(P).expect("anonymous section");
        isolate(base + P, P).expect("isolate");
        fill(base + P, &sec, 0, P, PAGE_READWRITE).expect("view");
        // SAFETY: the view and the pages that were not freed.
        unsafe {
            *((base + P) as *mut u8) = 9;
            assert_eq!(*(base as *const u8), 1);
            assert_eq!(*((base + 3 * P) as *const u8), 4);
        }
        regions(base, 0x20000, |at, _, info| {
            let state = match (at - base) / P {
                0 => (MEM_COMMIT, PAGE_READONLY),
                1 => (MEM_COMMIT, PAGE_READWRITE),
                2 => (MEM_RESERVE, 0),
                3 => (MEM_COMMIT, PAGE_READWRITE),
                _ => (MEM_RESERVE, 0),
            };
            assert_eq!((info.State, info.Protect), state, "0x{:x}", at - base);
            Ok(())
        })
        .expect("regions");
        empty(base + P);
        release(base, P).expect("before the view");
        release(base + 2 * P, 0x20000 - 2 * P).expect("after the view");
        isolate(base, 0x20000).expect("everything back into one placeholder");
    }

    #[test]
    fn file_view_sees_write_made_through_handle() {
        let dir = std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/target/tmp"))
            .join(format!("elfo_sec_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("v.bin");
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)
                .unwrap();
            f.write_all(&[0u8; 8192]).unwrap();
        }
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let sec = create_for_file(f.as_raw_handle() as HANDLE, file_prot(true, true))
            .expect("file section");
        let v = map(&sec, 4096, 4096, file_prot(true, true), None).expect("view");
        {
            use std::os::windows::fs::FileExt;
            f.seek_write(b"hi", 4096).unwrap();
        }
        // SAFETY: live 4096-byte view.
        let read = unsafe { std::slice::from_raw_parts(v.user as *const u8, 2) }.to_vec();
        assert_eq!(read, b"hi");
        unmap(v.base);
        drop(sec);
        drop(f);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// `NtMapViewOfSection` only places a view at an address that is a multiple of 64 KB. Inside a placeholder
    /// (`fill`) 4 KB is enough.
    #[test]
    fn view_requires_64k_addressing() {
        let sec = create_anon(0x20000).expect("anonymous section");
        // Between releasing an address and requesting it again, another test in the same process may take it.
        let base = (0..32)
            .find_map(|_| {
                let a = map(&sec, 0, 0x10000, PAGE_READWRITE, None).expect("test view");
                unmap(a.base);
                let v = map(&sec, 0, 0x1000, PAGE_READWRITE, Some(a.base)).ok()?;
                unmap(v.base);
                Some(a.base)
            })
            .expect("view at an address that is a multiple of 64 KB");
        assert!(
            map(&sec, 0, 0x1000, PAGE_READWRITE, Some(base + 0x1000)).is_err(),
            "a view at an address aligned only to 4 KB should fail"
        );
    }
}
