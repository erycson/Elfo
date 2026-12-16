//! CUDA, NVML and `nvidia-smi` for containers started with `--gpus`, on a host with an NVIDIA
//! card: what Docker gets from the NVIDIA container toolkit.
//!
//! The libraries of the container (gpu/nvidia.c) call nvcuda.dll and nvml.dll of Windows through
//! the system call of the Vulkan driver. Two things need the host's help: a callback, which the
//! driver makes on a thread of its own and a thread of the program has to run, and
//! `nvidia-smi`, which is the one of Windows.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{Condvar, Mutex};
use std::time::Duration;
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ,
    PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
    VirtualQuery,
};

use super::ENOSYS;

const CUDA: &[u8] = include_bytes!("../../gpu/libcuda.so.1");
const NVML: &[u8] = include_bytes!("../../gpu/libnvidia-ml.so.1");
const SMI: &[u8] = include_bytes!("../../gpu/nvidia-smi");

/// The DLLs of the two libraries, in the order of the guest's `LIBRARY`.
const DLLS: [&str; 2] = ["nvcuda.dll", "nvml.dll"];
/// The modules of those DLLs, once loaded.
static MODULES: Mutex<[usize; 2]> = Mutex::new([0; 2]);

fn module(library: usize) -> usize {
    let mut modules = MODULES.lock().expect("modules");
    if modules[library] == 0 {
        let name: Vec<u16> = DLLS[library].encode_utf16().chain([0]).collect();
        // SAFETY: a NUL-terminated name, looked for only in System32.
        modules[library] = unsafe {
            LoadLibraryExW(
                name.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        } as usize;
    }
    modules[library]
}

fn region(address: usize) -> MEMORY_BASIC_INFORMATION {
    // SAFETY: only asks about the address; a zeroed answer if it fails.
    unsafe {
        let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        VirtualQuery(address as *const _, &mut info, size_of_val(&info));
        info
    }
}

/// What a function of the card answers in a forked child of a process that used it, if it is
/// one of these libraries: `CUDA_ERROR_NOT_INITIALIZED`, as on Linux, or
/// `NVML_ERROR_UNINITIALIZED`.
pub fn stale_answer(function: usize) -> Option<i64> {
    let base = match function {
        1 | 2 => return Some([3, 1][function - 1]),
        _ => region(function).AllocationBase as usize,
    };
    let modules = *MODULES.lock().expect("modules");
    (0..2)
        .find(|&i| modules[i] != 0 && base == modules[i])
        .map(|i| [3, 1][i])
}

/// The address of `name`; in a forked child, one `stale_answer` knows.
pub fn lookup(library: usize, name: u64, stale: bool) -> i64 {
    if library >= DLLS.len() {
        return 0;
    }
    if stale {
        return library as i64 + 1;
    }
    super::mark_loaded();
    let module = module(library);
    if module == 0 {
        return 0;
    }
    // SAFETY: a loaded module and the guest's C string.
    unsafe { GetProcAddress(module as _, name as *const u8).map_or(0, |f| f as usize as i64) }
}

pub fn set_variable(pair: u64) -> i64 {
    // SAFETY: the guest's C string.
    let pair = unsafe { crate::mem::cstr(pair, 4096) };
    if let Some((name, value)) = pair.split_once('=') {
        // SAFETY: on Windows the environment may be changed by any thread.
        unsafe { std::env::set_var(name, value) };
    }
    0
}

pub fn is_code(address: u64) -> i64 {
    let protect = region(address as usize).Protect;
    let code = PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY;
    i64::from(protect & code != 0)
}

// ---- Callbacks ----

#[derive(Default)]
struct Calls {
    /// Ticket, guest function and arguments.
    waiting: VecDeque<(u64, [u64; 5])>,
    done: Vec<u64>,
    last: u64,
}

static CALLS: Mutex<Calls> = Mutex::new(Calls {
    waiting: VecDeque::new(),
    done: Vec::new(),
    last: 0,
});
static ASKED: Condvar = Condvar::new();
static RETURNED: Condvar = Condvar::new();

/// What a thunk calls, on a thread of the driver: the program's thread runs `function`, and this
/// one waits for it.
extern "win64" fn called(a: u64, b: u64, c: u64, d: u64, function: u64) -> u64 {
    let mut calls = CALLS.lock().expect("calls");
    calls.last += 1;
    let ticket = calls.last;
    calls.waiting.push_back((ticket, [function, a, b, c, d]));
    ASKED.notify_one();
    while !calls.done.contains(&ticket) {
        calls = RETURNED.wait(calls).expect("calls");
    }
    calls.done.retain(|&t| t != ticket);
    0
}

/// The thunks made: by guest function, in the last of the pages for them.
#[derive(Default)]
struct Thunks {
    known: HashMap<u64, usize>,
    room: usize,
    used: usize,
}

/// A Windows function that stands for the guest's `function`.
pub fn thunk(function: u64) -> i64 {
    static MADE: Mutex<Option<Thunks>> = Mutex::new(None);
    const SIZE: usize = 64;
    const ROOM: usize = 64 << 10;
    let mut made = MADE.lock().expect("thunks");
    let made = made.get_or_insert_default();
    if let Some(&at) = made.known.get(&function) {
        return at as i64;
    }
    if made.room == 0 || made.used + SIZE > ROOM {
        // SAFETY: new pages of this process.
        let p = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                ROOM,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        if p.is_null() {
            return 0;
        }
        (made.room, made.used) = (p as usize, 0);
    }
    let called = called as *const () as u64;
    let mut code = Vec::with_capacity(SIZE);
    code.extend([0x48, 0x83, 0xec, 0x38]); // sub rsp, 0x38
    code.extend([0x48, 0xb8]); // mov rax, function
    code.extend(function.to_le_bytes());
    code.extend([0x48, 0x89, 0x44, 0x24, 0x20]); // mov [rsp+0x20], rax: the fifth argument
    code.extend([0x48, 0xb8]); // mov rax, called
    code.extend(called.to_le_bytes());
    code.extend([0xff, 0xd0, 0x48, 0x83, 0xc4, 0x38, 0xc3]); // call rax; add rsp, 0x38; ret
    let at = made.room + made.used;
    let mut old = 0;
    // SAFETY: room for one thunk in the pages above; the earlier ones keep being executable.
    unsafe {
        VirtualProtect(
            made.room as *const _,
            ROOM,
            PAGE_EXECUTE_READWRITE,
            &mut old,
        );
        std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len());
    }
    made.used += SIZE;
    made.known.insert(function, at);
    at as i64
}

/// The next callback for the program's thread: its function and arguments at `out`, and its
/// ticket. 0 after a while with none, so the thread is never long in the host.
pub fn wait(out: u64) -> i64 {
    let mut calls = CALLS.lock().expect("calls");
    if calls.waiting.is_empty() {
        calls = ASKED
            .wait_timeout(calls, Duration::from_millis(100))
            .expect("calls")
            .0;
    }
    let Some((ticket, words)) = calls.waiting.pop_front() else {
        return 0;
    };
    // SAFETY: five words of the guest.
    unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), out as *mut u64, words.len()) };
    ticket as i64
}

pub fn done(ticket: u64) -> i64 {
    CALLS.lock().expect("calls").done.push(ticket);
    RETURNED.notify_all();
    0
}

// ---- nvidia-smi ----

/// Options that change the card or write files of Windows: a container has no right to them.
const FORBIDDEN: &[&str] = &[
    "-pm",
    "--persistence-mode",
    "-e",
    "--ecc-config",
    "-p",
    "--reset-ecc-errors",
    "-c",
    "--compute-mode",
    "-dm",
    "--driver-model",
    "-fdm",
    "--force-driver-model",
    "--gom",
    "-r",
    "--gpu-reset",
    "-vm",
    "--virt-mode",
    "-lgc",
    "--lock-gpu-clocks",
    "-rgc",
    "--reset-gpu-clocks",
    "-lmc",
    "--lock-memory-clocks",
    "-rmc",
    "--reset-memory-clocks",
    "-ac",
    "--applications-clocks",
    "-rac",
    "--reset-applications-clocks",
    "-acp",
    "--applications-clocks-permission",
    "-pl",
    "--power-limit",
    "-cc",
    "--cuda-clocks",
    "-am",
    "--accounting-mode",
    "-caa",
    "--clear-accounted-apps",
    "--auto-boost-default",
    "--auto-boost-permission",
    "-mig",
    "--multi-instance-gpu",
    "-gtt",
    "--gpu-target-temp",
    "-f",
    "--filename",
    "--debug",
    "drain",
    "mig",
    "power-smoothing",
    "boost-slider",
    "vgpu",
    "conf-compute",
];

/// Leaves out of the output the processes on the card, which are those of Windows.
#[derive(Default)]
struct Filter {
    /// `--query-compute-apps` and the like: only the header is left.
    query: bool,
    header: bool,
    pmon: bool,
    /// Inside the processes of the table, of `-q` or of `-x`.
    table: bool,
    details: Option<usize>,
    xml: bool,
    lines: usize,
}

impl Filter {
    fn new(args: &[String]) -> Filter {
        let query = args
            .iter()
            .any(|a| a.starts_with("--query-compute-apps") || a.starts_with("--query-accounted"));
        Filter {
            query,
            header: !args.iter().any(|a| a.contains("noheader")),
            pmon: args.first().is_some_and(|a| a == "pmon"),
            ..Filter::default()
        }
    }

    fn line(&mut self, line: &str) -> Option<String> {
        self.lines += 1;
        let same = || Some(line.to_string());
        if self.query {
            return (self.header && self.lines == 1).then(|| line.to_string());
        }
        if self.pmon {
            return line.starts_with('#').then(|| line.to_string());
        }
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if let Some(of) = self.details {
            if trimmed.is_empty() || indent > of {
                return None;
            }
            self.details = None;
        }
        if self.xml {
            self.xml = trimmed != "</processes>";
            return (!self.xml).then(|| line.to_string());
        }
        if trimmed == "<processes>" {
            self.xml = true;
            return same();
        }
        if trimmed.starts_with("Processes ") && trimmed.contains(':') {
            self.details = Some(indent);
            let name = line.split(':').next().unwrap_or_default();
            return Some(format!("{name}: None"));
        }
        if line.starts_with("| Processes:") {
            self.table = true;
            return same();
        }
        if self.table {
            if line.starts_with("|===") {
                let width = line.chars().count().saturating_sub(2);
                let none = "  No running processes found";
                return Some(format!("{line}\n|{none:<width$}|"));
            }
            if line.starts_with('+') {
                self.table = false;
                return same();
            }
            // The two lines of titles stay.
            return (line.contains("GPU Memory") || line.contains(" Usage ")).then(|| line.into());
        }
        same()
    }
}

struct Smi {
    child: Child,
    out: BufReader<ChildStdout>,
    filter: Filter,
    /// Filtered, not read yet.
    ready: Vec<u8>,
}

static SMI_RUN: Mutex<Option<Smi>> = Mutex::new(None);
/// The exit code when nothing was run.
static REFUSED: Mutex<i64> = Mutex::new(0);

/// Starts `nvidia-smi` of Windows with the arguments of the program.
pub fn smi_start(argv: u64, argc: u64) -> i64 {
    let args: Vec<String> = (0..argc.min(256))
        // SAFETY: the guest's vector of C strings.
        .map(|i| unsafe { crate::mem::cstr(crate::mem::read(argv + 8 * i, 8), 4096) })
        .collect();
    let mut run = SMI_RUN.lock().expect("smi");
    let mut refused = REFUSED.lock().expect("smi");
    (*run, *refused) = (None, 0);
    let forbidden = args
        .iter()
        .any(|a| FORBIDDEN.contains(&a.split('=').next().unwrap_or_default()));
    let exe = std::env::var_os("SystemRoot")
        .map(|w| std::path::Path::new(&w).join("System32/nvidia-smi.exe"));
    let child = match exe {
        Some(exe) if !forbidden => Command::new(exe)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok(),
        _ => None,
    };
    let Some(mut child) = child else {
        // NVML_ERROR_NO_PERMISSION, or NVML_ERROR_DRIVER_NOT_LOADED.
        *refused = if forbidden { 4 } else { 9 };
        return -1;
    };
    let Some(out) = child.stdout.take() else {
        return -1;
    };
    *run = Some(Smi {
        child,
        out: BufReader::new(out),
        filter: Filter::new(&args),
        ready: Vec::new(),
    });
    0
}

/// Up to `length` bytes of the output at `buffer`; 0 at its end.
pub fn smi_read(buffer: u64, length: u64) -> i64 {
    let mut run = SMI_RUN.lock().expect("smi");
    let Some(smi) = run.as_mut() else {
        return 0;
    };
    while smi.ready.is_empty() {
        let mut line = Vec::new();
        if smi.out.read_until(b'\n', &mut line).unwrap_or(0) == 0 {
            return 0;
        }
        let line = String::from_utf8_lossy(&line);
        if let Some(mut kept) = smi.filter.line(line.trim_end_matches(['\r', '\n'])) {
            kept.push('\n');
            smi.ready = kept.into_bytes();
        }
    }
    let n = smi.ready.len().min(length as usize);
    // SAFETY: the guest's buffer of `length` bytes.
    unsafe { std::ptr::copy_nonoverlapping(smi.ready.as_ptr(), buffer as *mut u8, n) };
    smi.ready.drain(..n);
    n as i64
}

pub fn smi_exit() -> i64 {
    match SMI_RUN.lock().expect("smi").take() {
        Some(mut smi) => smi
            .child
            .wait()
            .ok()
            .and_then(|s| s.code())
            .map_or(255, i64::from),
        None => *REFUSED.lock().expect("smi"),
    }
}

/// The operations of the system call that are of these libraries and programs.
pub fn syscall(operation: u64, a: u64, b: u64, stale: bool) -> i64 {
    match operation {
        2 => lookup(a as usize, b, stale),
        3 => set_variable(a),
        4 => thunk(a),
        5 => wait(a),
        6 => done(a),
        7 => is_code(a),
        8 => smi_start(a, b),
        9 => smi_read(a, b),
        10 => smi_exit(),
        _ => ENOSYS,
    }
}

/// Puts the libraries and `nvidia-smi` where the NVIDIA container toolkit puts them.
pub fn install() -> Result<(), String> {
    let system = std::env::var_os("SystemRoot").unwrap_or_default();
    if !std::path::Path::new(&system)
        .join("System32/nvcuda.dll")
        .is_file()
    {
        return Ok(());
    }
    super::seed_folders(&["/usr", "/usr/lib", "/usr/lib/elfo", "/usr/bin"])?;
    let libraries = [("libcuda.so.1", CUDA), ("libnvidia-ml.so.1", NVML)];
    for (name, data) in libraries {
        crate::files::seed_mapped(&format!("/usr/lib/elfo/{name}"), 0o100755, 0, 0, data)?;
    }
    // Where the loader of the image looks without being told: it has no cache of these.
    let mut folders: Vec<&str> = ["/usr/lib/x86_64-linux-gnu", "/usr/lib64"]
        .into_iter()
        .filter(|f| crate::files::present(f))
        .collect();
    if folders.is_empty() {
        folders.push("/usr/lib");
    }
    for folder in folders {
        for (name, target) in [
            ("libcuda.so.1", "libcuda.so.1"),
            ("libcuda.so", "libcuda.so.1"),
            ("libnvidia-ml.so.1", "libnvidia-ml.so.1"),
        ] {
            let link = format!("{folder}/{name}");
            let target = format!("/usr/lib/elfo/{target}");
            crate::files::seed(&link, 0o120777, 0, 0, &[], Some(&target))?;
        }
    }
    crate::files::seed_mapped("/usr/bin/nvidia-smi", 0o100755, 0, 0, SMI)
}

#[cfg(test)]
mod tests {
    use super::Filter;

    fn filtered(args: &[&str], text: &str) -> String {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let mut filter = Filter::new(&args);
        text.lines()
            .filter_map(|l| filter.line(l))
            .map(|l| l + "\n")
            .collect()
    }

    #[test]
    fn nvidia_smi_lists_no_process_of_windows() {
        let table = "+------+\n| Processes:   |\n|  GPU  PID  GPU Memory |\n\
                     |        ID   Usage |\n|==============================|\n\
                     |    0  4242  explorer.exe |\n+------+\n";
        let out = filtered(&[], table);
        assert!(out.contains("No running processes found"), "{out}");
        assert!(!out.contains("explorer"), "{out}");
        let details = "    Processes                             : \n\
                       \x20       GPU instance ID : N/A\n\
                       \x20           Name : explorer.exe\n\nGPU 1\n";
        assert_eq!(
            filtered(&["-q"], details),
            "    Processes                             : None\nGPU 1\n"
        );
        let apps = "pid, process_name\n4242, explorer.exe\n";
        assert_eq!(
            filtered(&["--query-compute-apps=pid,name", "--format=csv"], apps),
            "pid, process_name\n"
        );
    }
}
