//! The graphics card of the host, for containers started with `--gpus`.
//!
//! The container gets a Vulkan driver of Elfo's (gpu/icd.c, built into gpu/libvulkan_elfo.so).
//! The guest runs in this process, so the driver calls the `vulkan-1.dll` of Windows through one
//! system call that only changes the calling convention: the structures are the same on both
//! sides, and mapped memory of the card is already in the program's address space. A sandboxed
//! container needs the `lpacMedia` capability for the driver of the card to load.

pub mod dxg;
mod nvidia;
mod wsl;

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

/// What makes Mesa draw its OpenGL with Vulkan.
pub const ZINK: &str = "GALLIUM_DRIVER=zink";

/// The system call of the driver, a number Linux does not use.
pub const SYS_ELFO_VULKAN: u64 = 0x454c_4601;
const ENOSYS: i64 = -38;
/// `VK_ERROR_INITIALIZATION_FAILED`.
const NO_DRIVER: i64 = -3;

/// The process that loaded the Vulkan of Windows.
static LOADED: AtomicU32 = AtomicU32::new(0);
/// The modules the process had before that, by the address of their entry in the loader's list.
static BEFORE: OnceLock<Vec<usize>> = OnceLock::new();

const DRIVER: &[u8] = include_bytes!("../gpu/libvulkan_elfo.so");
const DRIVER_PATH: &str = "/usr/lib/elfo/libvulkan_elfo.so";
const MANIFEST: &str = concat!(
    r#"{"file_format_version":"1.0.1","ICD":{"library_path":""#,
    "/usr/lib/elfo/libvulkan_elfo.so",
    r#"","api_version":"1.4.0"}}"#
);
const MANIFEST_PATH: &str = "/usr/share/vulkan/icd.d/elfo.json";

/// `vkGetInstanceProcAddr` of Windows; 0 on a host with no Vulkan.
fn entry() -> usize {
    static ENTRY: OnceLock<usize> = OnceLock::new();
    *ENTRY.get_or_init(|| {
        mark_loaded();
        let name: Vec<u16> = "vulkan-1.dll\0".encode_utf16().collect();
        // SAFETY: a NUL-terminated name, looked for only in System32.
        let library = unsafe {
            LoadLibraryExW(
                name.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if library.is_null() {
            return 0;
        }
        // SAFETY: a loaded module and a NUL-terminated name.
        unsafe { GetProcAddress(library, c"vkGetInstanceProcAddr".as_ptr().cast()) }
            .map_or(0, |f| f as usize)
    })
}

/// Before a library of the card is loaded: which modules the process had, and that it has it.
fn mark_loaded() {
    BEFORE.get_or_init(|| modules().collect());
    LOADED.store(std::process::id(), Ordering::Release);
}

/// Whether this is a forked child of a process that used the card. The driver of Windows it
/// inherited has lost its threads and what it shared with the graphics subsystem, so it faults:
/// the child gets no card, as if the host had none.
fn stale() -> bool {
    let loaded = LOADED.load(Ordering::Acquire);
    loaded != 0 && loaded != std::process::id()
}

/// The loaded modules, as `LDR_DATA_TABLE_ENTRY` addresses, in the order they were loaded.
fn modules() -> impl Iterator<Item = usize> {
    let peb: usize;
    // SAFETY: the thread block of x86-64 Windows keeps the address of the process block at 0x60.
    unsafe { std::arch::asm!("mov {}, gs:[0x60]", out(reg) peb, options(nostack, readonly)) };
    // SAFETY: `PEB.Ldr` is at 0x18, and its `InLoadOrderModuleList` at 0x10 of that.
    let head = unsafe { *((peb + 0x18) as *const usize) } + 0x10;
    // SAFETY: a circular list of links that starts and ends at `head`.
    let next = move |link: usize| Some(unsafe { *(link as *const usize) }).filter(|&n| n != head);
    std::iter::successors(next(head), move |&link| next(link))
}

/// In a forked child, while it has one thread: the graphics libraries it inherited fault when
/// Windows tells them about a new thread, so they are no longer told.
pub fn in_child() {
    let Some(before) = BEFORE.get().filter(|_| stale()) else {
        return;
    };
    for module in modules().filter(|m| !before.contains(m)) {
        // SAFETY: `EntryPoint` of the entry is at 0x38; a null one is not called.
        unsafe { *((module + 0x38) as *mut usize) = 0 };
    }
}

/// The environment of a program that such a process executes: the OpenGL that was sent over
/// the card goes back to the CPU.
pub fn inherited_environment(envp: &mut Vec<String>) {
    if stale() {
        envp.retain(|e| e != ZINK);
    }
}

/// Whether the host can give its card to a container. Nothing of the card is loaded here: a process
/// that has it counts as one that used the card, and its forked children get none.
pub fn available() -> bool {
    std::env::var_os("SystemRoot").is_some_and(|windows| {
        std::path::Path::new(&windows)
            .join("System32/vulkan-1.dll")
            .is_file()
    })
}

/// Calls the Windows function at `function` with the 16 words at `args`.
///
/// # Safety
/// `function` is a function of the Windows Vulkan loader and `args` are its arguments. The guest
/// is native code of this process, so it could call it by itself.
unsafe fn call(function: usize, args: &[u64; 16]) -> u64 {
    // Declared variadic: a `f64` then goes in both the integer and the vector register, which is
    // where a `float` parameter is read from (its bits are the low half).
    type Function = unsafe extern "C" fn(u64, ...) -> u64;
    // SAFETY: the caller's contract.
    unsafe {
        let f: Function = std::mem::transmute::<usize, Function>(function);
        let v = f64::from_bits;
        let a = args;
        f(
            a[0],
            v(a[1]),
            v(a[2]),
            v(a[3]),
            a[4],
            a[5],
            a[6],
            a[7],
            a[8],
            a[9],
            a[10],
            a[11],
            a[12],
            a[13],
            a[14],
            a[15],
        )
    }
}

/// The system call: operation 0 gives `vkGetInstanceProcAddr`, 1 calls a function, the others
/// are of the NVIDIA libraries (see `nvidia`).
pub fn syscall(operation: u64, a: u64, b: u64) -> i64 {
    if crate::limits::get("gpu").is_none() {
        return ENOSYS;
    }
    let stale = stale();
    if stale && operation == 0 {
        return 0;
    }
    if stale && operation == 1 {
        return nvidia::stale_answer(a as usize).unwrap_or(NO_DRIVER);
    }
    // Loading and calling the driver, and starting `nvidia-smi` (8), need the connection to the
    // Windows subsystem.
    if (operation < 3 && !stale || operation == 8) && !csr::ready() {
        return ENOSYS;
    }
    match operation {
        0 => entry() as i64,
        // SAFETY: the guest passes a function it got from Windows and 16 words of arguments.
        1 => unsafe { call(a as usize, &*(b as *const [u64; 16])) as i64 },
        _ => nvidia::syscall(operation, a, b, stale),
    }
}

/// A forked process is an NT clone, which the Windows subsystem (CSRSS) does not know: loading a
/// library there faults. Before the driver is used in one, the inherited connection state of
/// ntdll is cleared and the process connects again.
mod csr {
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn CsrClientConnectToServer(
            directory: *const u16,
            server: u32,
            info: *mut u8,
            length: u32,
            from_server: *mut u8,
        ) -> i32;
        fn RtlRegisterThreadWithCsrss() -> i32;
    }

    /// The process that is connected.
    static CONNECTED: AtomicU32 = AtomicU32::new(0);

    /// Records that the current process was started by Windows, so it is connected.
    pub fn started() {
        // SAFETY: no preconditions.
        CONNECTED.store(unsafe { GetCurrentProcessId() }, Ordering::Release);
    }

    pub fn ready() -> bool {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        // SAFETY: no preconditions.
        let pid = unsafe { GetCurrentProcessId() };
        if CONNECTED.load(Ordering::Acquire) == pid {
            return true;
        }
        let _one = LOCK.lock();
        if CONNECTED.load(Ordering::Acquire) == pid {
            return true;
        }
        // SAFETY: a clone that did not connect yet; only this function uses the subsystem.
        let connected = unsafe { connect(pid) };
        if connected {
            CONNECTED.store(pid, Ordering::Release);
        }
        connected
    }

    /// The CSR client data in ntdll's `.data`, found from `CsrGetProcessId`, which returns the
    /// member at offset 0x20.
    unsafe fn block() -> Option<*mut u8> {
        // SAFETY: ntdll is always loaded; the function is read within its few bytes.
        unsafe {
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
            let f = GetProcAddress(ntdll, c"CsrGetProcessId".as_ptr().cast())? as *const u8;
            let code = std::slice::from_raw_parts(f, 8);
            let (start, length) = match code {
                [0x8b, 0x05, ..] => (2, 6),
                [0x48, 0x8b, 0x05, ..] => (3, 7),
                _ => return None,
            };
            let displacement = i32::from_le_bytes(code[start..start + 4].try_into().ok()?);
            let member = f.offset(length + displacement as isize);
            Some(member.sub(0x20).cast_mut())
        }
    }

    unsafe fn connect(pid: u32) -> bool {
        // SAFETY: the caller's contract; the block is ntdll's writable data.
        unsafe {
            let Some(block) = block() else {
                return false;
            };
            std::ptr::write_bytes(block, 0, 0x78);
            let mut session = 0;
            ProcessIdToSessionId(pid, &mut session);
            let directory: Vec<u16> = format!("\\Sessions\\{session}\\Windows\0")
                .encode_utf16()
                .collect();
            let kernelbase = GetModuleHandleA(c"kernelbase.dll".as_ptr().cast());
            let mut control = GetProcAddress(kernelbase, c"CtrlRoutine".as_ptr().cast())
                .map_or(0, |f| f as usize);
            let mut from_server = 0;
            let base = CsrClientConnectToServer(
                directory.as_ptr(),
                1,
                (&raw mut control).cast(),
                8,
                &mut from_server,
            );
            let thread = RtlRegisterThreadWithCsrss();
            crate::trace!("csr reconnect: {base:#x} {thread:#x}");
            base >= 0 && thread >= 0
        }
    }
}

/// Puts the driver in the container's filesystem.
pub fn install() -> Result<(), String> {
    crate::limits::put("gpu", "1");
    csr::started();
    seed_folders(&[
        "/usr",
        "/usr/lib",
        "/usr/lib/elfo",
        "/usr/share",
        "/usr/share/vulkan",
        "/usr/share/vulkan/icd.d",
    ])?;
    if wsl::install()? {
        dxg::preload();
    } else {
        nvidia::install()?;
    }
    crate::files::seed_mapped(DRIVER_PATH, 0o100755, 0, 0, DRIVER)?;
    crate::files::seed(MANIFEST_PATH, 0o100644, 0, 0, MANIFEST.as_bytes(), None)
}

fn seed_folders(folders: &[&str]) -> Result<(), String> {
    for folder in folders {
        if !crate::files::present(folder) {
            crate::files::seed(folder, 0o040755, 0, 0, &[], None)?;
        }
    }
    Ok(())
}
