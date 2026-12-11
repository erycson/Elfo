//! /proc virtual: arquivos gerados na abertura a partir do estado do processo e do host.
//! Entradas suportadas: self/exe (link e conteúdo), self/cmdline, self/maps, self/status,
//! meminfo, cpuinfo e uptime. `self` e o pid real do processo são equivalentes.

use crate::mm;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use windows_sys::Win32::System::SystemInformation::{
    GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;

struct Process {
    host_exe: PathBuf,
    guest_name: String,
    argv: Vec<String>,
}

static PROCESS: Mutex<Option<Process>> = Mutex::new(None);

fn lock() -> MutexGuard<'static, Option<Process>> {
    PROCESS.lock().expect("mutex de procfs envenenado")
}

/// Registra o executável e o argv do convidado (chamado uma vez pelo loader).
pub fn set_process(host_exe: PathBuf, guest_name: String, argv: Vec<String>) {
    *lock() = Some(Process {
        host_exe,
        guest_name,
        argv,
    });
}

/// Componentes depois de "/proc", com `self` e o pid real normalizados para "self".
fn parts(guest: &str) -> Option<Vec<String>> {
    let rest = guest.strip_prefix("/proc")?.trim_start_matches('/');
    let mut v: Vec<String> = rest
        .split('/')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    if let Some(first) = v.first_mut() {
        // SAFETY: GetCurrentProcessId não tem pré-condições.
        if first.parse::<u32>().ok() == Some(unsafe { GetCurrentProcessId() }) {
            *first = "self".into();
        }
    }
    Some(v)
}

/// Conteúdo do arquivo virtual `guest`, ou None se não existe.
pub fn content(guest: &str) -> Option<Vec<u8>> {
    let p = parts(guest)?;
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    let g = lock();
    let proc_ = g.as_ref()?;
    let text = match p.as_slice() {
        ["self", "exe"] => return std::fs::read(&proc_.host_exe).ok(),
        ["self", "cmdline"] => {
            let mut v = Vec::new();
            for a in &proc_.argv {
                v.extend_from_slice(a.as_bytes());
                v.push(0);
            }
            return Some(v);
        }
        ["self", "maps"] => mm::maps_text(),
        ["self", "status"] => status(proc_),
        ["meminfo"] => meminfo(),
        ["cpuinfo"] => cpuinfo(),
        ["uptime"] => uptime(),
        _ => return None,
    };
    Some(text.into_bytes())
}

/// Destino de readlink para entradas que são links em /proc.
pub fn link(guest: &str) -> Option<String> {
    let p = parts(guest)?;
    let g = lock();
    let proc_ = g.as_ref()?;
    match p.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["self", "exe"] => Some(format!("/{}", proc_.guest_name)),
        _ => None,
    }
}

fn status(p: &Process) -> String {
    // SAFETY: GetCurrentProcessId não tem pré-condições.
    let pid = unsafe { GetCurrentProcessId() };
    format!(
        "Name:\t{}\nState:\tR (running)\nTgid:\t{pid}\nPid:\t{pid}\nPPid:\t1\nUid:\t0\t0\t0\t0\nGid:\t0\t0\t0\t0\nThreads:\t1\n",
        p.guest_name
    )
}

fn meminfo() -> String {
    let mut m = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: m tem dwLength correto; a chamada só preenche a estrutura.
    let ok = unsafe { GlobalMemoryStatusEx(&mut m) };
    if ok == 0 {
        return String::new();
    }
    let kb = |b: u64| b / 1024;
    format!(
        "MemTotal:\t{} kB\nMemFree:\t{} kB\nMemAvailable:\t{} kB\n",
        kb(m.ullTotalPhys),
        kb(m.ullAvailPhys),
        kb(m.ullAvailPhys)
    )
}

fn cpuinfo() -> String {
    let n = std::thread::available_parallelism().map_or(1, |n| n.get());
    let mut out = String::new();
    for i in 0..n {
        out.push_str(&format!(
            "processor\t: {i}\nmodel name\t: Elfo (x86-64 via loader)\n\n"
        ));
    }
    out
}

fn uptime() -> String {
    // SAFETY: GetTickCount64 não tem pré-condições.
    let ms = unsafe { GetTickCount64() };
    format!("{}.{:02} 0.00\n", ms / 1000, (ms % 1000) / 10)
}
