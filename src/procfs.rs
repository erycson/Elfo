//! /proc virtual: entradas geradas na consulta a partir do estado real do processo, dos
//! descritores abertos (files.rs) e da memória (mm.rs). Nada é guardado em disco.
//!
//! Árvore: /proc/{self,<pid>}/{cmdline,comm,cwd,environ,exe,fd/,maps,mountinfo,root,stat,status,task/}
//! e /proc/{meminfo,cpuinfo,uptime}. As entradas do processo valem também para task/<pid>: o
//! convidado tem uma thread só (threads reais chegam no degrau 9).
//! Campos de `stat` que o loader não modela (pgrp, session, tty, falhas de página, tempos de
//! filhos, sinais, etc.) saem em zero, como um processo sem essas informações.

use crate::threads;
use crate::{files, mm};
use std::ffi::c_void;
use std::sync::{Mutex, MutexGuard};
use windows_sys::Wdk::System::SystemServices::{KERNEL_USER_TIMES, VM_COUNTERS_EX};
use windows_sys::Wdk::System::Threading::{
    NtQueryInformationProcess, ProcessBasicInformation, ProcessTimes, ProcessVmCounters,
};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows_sys::Win32::System::SystemInformation::{
    GetSystemTimeAsFileTime, GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetExitCodeProcess, OpenProcess, PROCESS_BASIC_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION,
};

/// Pseudo-handle do processo atual (-1) para as consultas NT.
const CURRENT_PROCESS: HANDLE = -1isize as HANDLE;
/// Código de GetExitCodeProcess de processo ainda em execução.
const STILL_ACTIVE: u32 = 259;
/// Tamanho de página do convidado (x86-64 Linux).
const PAGE: u64 = 4096;
/// Unidades de tempo de /proc/<pid>/stat: USER_HZ = 100, ou seja 10 ms por tick.
const USER_HZ_100NS: i64 = 100_000;
/// Campos de /proc/<pid>/stat do Linux (até exit_code).
const STAT_FIELDS: usize = 52;
/// Tamanho máximo do nome de processo em /proc (TASK_COMM_LEN - 1).
const COMM_MAX: usize = 15;

struct Process {
    /// Bytes do executável, para ler /proc/self/exe.
    exe: Vec<u8>,
    /// Caminho dele no convidado.
    caminho: String,
    guest_name: String,
    argv: Vec<String>,
    envp: Vec<String>,
}

static PROCESS: Mutex<Option<Process>> = Mutex::new(None);

fn lock() -> MutexGuard<'static, Option<Process>> {
    PROCESS.lock().expect("mutex de procfs envenenado")
}

/// Registra o executável, o nome, o argv e o envp do convidado (na carga e a cada execve).
pub fn set_process(
    exe: Vec<u8>,
    caminho: String,
    guest_name: String,
    argv: Vec<String>,
    envp: Vec<String>,
) {
    let mut g = lock();
    // execve de /proc/self/exe: o caminho continua sendo o do executável.
    let caminho = match &*g {
        Some(p) if caminho.starts_with("/proc/") => p.caminho.clone(),
        _ => caminho,
    };
    *g = Some(Process {
        exe,
        caminho,
        guest_name,
        argv,
        envp,
    });
}

/// Resultado de uma entrada de /proc.
pub enum Entry {
    /// Arquivo com o conteúdo gerado na consulta.
    File(Vec<u8>),
    /// Diretório: (nome, é diretório) de cada entrada.
    Dir(Vec<(String, bool)>),
    /// Link cujo destino é um caminho do convidado (cwd, root).
    Link(String),
    /// Link para um descritor aberto (/proc/<pid>/fd/N).
    Fd(u64),
}

/// Pid real deste processo, em texto.
fn pid_text() -> String {
    // SAFETY: GetCurrentProcessId não tem pré-condições.
    unsafe { GetCurrentProcessId() }.to_string()
}

/// Componentes depois de "/proc". O pid real vira "self" no primeiro componente e em task/<pid>.
fn parts(guest: &str) -> Option<Vec<String>> {
    let rest = guest.strip_prefix("/proc")?.trim_start_matches('/');
    let mut v: Vec<String> = rest
        .split('/')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    let me = pid_text();
    if let Some(first) = v.first_mut()
        && *first == me
    {
        *first = "self".into();
    }
    if v.len() >= 3 && v[0] == "self" && v[1] == "task" && e_thread(&v[2]) {
        v[2] = "self".into();
    }
    Some(v)
}

/// Tids das threads vivas; a líder (tid == pid) sempre aparece.
fn tids() -> Vec<String> {
    let mut v: Vec<String> = threads::tids().iter().map(u32::to_string).collect();
    if v.is_empty() {
        v.push(pid_text());
    }
    v
}

fn e_thread(t: &str) -> bool {
    tids().iter().any(|x| x == t)
}

/// Consulta o nó de /proc para o caminho do convidado.
pub fn lookup(guest: &str) -> Option<Entry> {
    let p = parts(guest)?;
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    match p.as_slice() {
        [] => Some(Entry::Dir(root_entries())),
        ["meminfo"] => Some(Entry::File(meminfo().into_bytes())),
        ["cpuinfo"] => Some(Entry::File(cpuinfo().into_bytes())),
        ["uptime"] => Some(Entry::File(uptime().into_bytes())),
        ["mounts"] => Some(Entry::File(mounts().into_bytes())),
        ["self"] => Some(Entry::Dir(process_entries(true))),
        ["self", rest @ ..] => {
            let g = lock();
            let proc_ = g.as_ref()?;
            process_node(proc_, rest)
        }
        _ => None,
    }
}

/// Destino de readlink para entradas que são links em /proc.
pub fn link(guest: &str) -> Option<String> {
    let p = parts(guest)?;
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    match p.as_slice() {
        ["self", "exe"] => {
            let g = lock();
            let proc_ = g.as_ref()?;
            Some(proc_.caminho.clone())
        }
        ["self", "cwd"] => Some(files::ops::cwd()),
        ["self", "root"] => Some("/".into()),
        ["mounts"] => Some("self/mounts".into()),
        ["self", "fd", n] => files::fd_guest_name(n.parse().ok()?),
        _ => None,
    }
}

/// Entradas de /proc na raiz: o próprio processo (self e pid), e os arquivos do sistema.
fn root_entries() -> Vec<(String, bool)> {
    vec![
        ("self".into(), true),
        (pid_text(), true),
        ("meminfo".into(), false),
        ("cpuinfo".into(), false),
        ("uptime".into(), false),
        ("mounts".into(), false),
    ]
}

/// Entradas de /proc/self. `task` não se repete dentro de task/<tid>.
fn process_entries(leader: bool) -> Vec<(String, bool)> {
    let mut v: Vec<(String, bool)> = [
        "cmdline",
        "comm",
        "cwd",
        "environ",
        "exe",
        "fd",
        "maps",
        "mountinfo",
        "mounts",
        "root",
        "stat",
        "status",
    ]
    .iter()
    .map(|n| ((*n).to_string(), matches!(*n, "fd")))
    .collect();
    if leader {
        v.push(("task".into(), true));
    }
    v
}

/// Nó dentro de /proc/self (ou de task/<pid>, sem `task`).
fn process_node(proc_: &Process, rest: &[&str]) -> Option<Entry> {
    Some(match rest {
        [] => Entry::Dir(process_entries(true)),
        ["cmdline"] => {
            let mut v = Vec::new();
            for a in &proc_.argv {
                v.extend_from_slice(a.as_bytes());
                v.push(0);
            }
            Entry::File(v)
        }
        ["comm"] => Entry::File(format!("{}\n", comm(proc_)).into_bytes()),
        ["environ"] => {
            let mut v = Vec::new();
            for e in &proc_.envp {
                v.extend_from_slice(e.as_bytes());
                v.push(0);
            }
            Entry::File(v)
        }
        ["exe"] => Entry::File(proc_.exe.clone()),
        ["maps"] => Entry::File(mm::maps_text().into_bytes()),
        ["mountinfo"] => Entry::File(mountinfo().into_bytes()),
        ["status"] => Entry::File(status(proc_).into_bytes()),
        ["stat"] => Entry::File(stat(proc_).into_bytes()),
        ["cwd"] => Entry::Link(files::ops::cwd()),
        ["root"] => Entry::Link("/".into()),
        ["mounts"] => Entry::File(mounts().into_bytes()),
        ["fd"] => Entry::Dir(
            files::fd_numbers()
                .into_iter()
                .map(|n| (n.to_string(), false))
                .collect(),
        ),
        ["fd", n] => {
            let n: u64 = n.parse().ok()?;
            files::fd_guest_name(n)?;
            Entry::Fd(n)
        }
        ["task"] => Entry::Dir(tids().into_iter().map(|t| (t, true)).collect()),
        // Toda thread mostra o mesmo processo.
        ["task", t] if *t == "self" || e_thread(t) => Entry::Dir(process_entries(false)),
        ["task", t, rest @ ..] if (*t == "self" || e_thread(t)) && !rest.is_empty() => {
            return process_node(proc_, rest);
        }
        _ => return None,
    })
}

/// Nome do processo como o Linux mostra em comm: primeiros 15 bytes do nome.
fn comm(p: &Process) -> &str {
    let mut end = p.guest_name.len().min(COMM_MAX);
    while !p.guest_name.is_char_boundary(end) {
        end -= 1;
    }
    &p.guest_name[..end]
}

/// Consulta de estruturas NT do próprio processo. None se a consulta falhar.
fn query<T>(class: i32) -> Option<T> {
    // SAFETY: a struct é preenchida pela consulta; `len` é o tamanho exato de T.
    let mut v: T = unsafe { std::mem::zeroed() };
    let mut len = 0u32;
    // SAFETY: ponteiro e tamanho da struct T; o NT escreve no máximo esse tamanho.
    let st = unsafe {
        NtQueryInformationProcess(
            CURRENT_PROCESS,
            class,
            (&mut v as *mut T).cast::<c_void>(),
            std::mem::size_of::<T>() as u32,
            &mut len,
        )
    };
    (st >= 0).then_some(v)
}

/// Instante de criação do processo (FILETIME) e tempos de CPU em unidades de 100 ns.
fn times() -> Option<KERNEL_USER_TIMES> {
    query::<KERNEL_USER_TIMES>(ProcessTimes)
}

/// Pai real do processo (InheritedFromUniqueProcessId). Se o pai já terminou, devolve 1: é o que o
/// Linux faz com órfãos (reparenta para o init). Um pai com outro instante de criação é um pid
/// reaproveitado e também conta como terminado.
pub fn ppid() -> u32 {
    let Some(info) = query::<PROCESS_BASIC_INFORMATION>(ProcessBasicInformation) else {
        return 1;
    };
    let pai = info.InheritedFromUniqueProcessId as u32;
    let (Some(eu), true) = (times(), pai != 0) else {
        return 1;
    };
    // SAFETY: OpenProcess sem pré-condições; o handle é fechado logo depois.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pai) };
    if h.is_null() {
        return 1;
    }
    let mut code = 0u32;
    // SAFETY: handle aberto acima; `code` recebe o código de saída.
    let ok = unsafe { GetExitCodeProcess(h, &mut code) } != 0;
    // SAFETY: handle aberto acima, fechado uma vez.
    unsafe { CloseHandle(h) };
    if !ok || code != STILL_ACTIVE {
        return 1;
    }
    // O pai tem de ter sido criado antes do filho; se não, o pid foi reaproveitado.
    let Some(pai_ft) = pai_criacao(pai) else {
        return 1;
    };
    if pai_ft <= eu.CreateTime { pai } else { 1 }
}

/// Instante de criação de outro processo, pelo pid (None se não puder consultar).
fn pai_criacao(pid: u32) -> Option<i64> {
    // SAFETY: OpenProcess sem pré-condições; handle fechado abaixo.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return None;
    }
    let mut criado = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut sair = criado;
    let mut kern = criado;
    let mut user = criado;
    // SAFETY: handle aberto acima; ponteiros para FILETIME locais.
    let ok = unsafe {
        windows_sys::Win32::System::Threading::GetProcessTimes(
            h,
            &mut criado,
            &mut sair,
            &mut kern,
            &mut user,
        )
    } != 0;
    // SAFETY: handle aberto acima, fechado uma vez.
    unsafe { CloseHandle(h) };
    ok.then(|| ft_para_i64(criado))
}

fn ft_para_i64(ft: FILETIME) -> i64 {
    (i64::from(ft.dwHighDateTime) << 32) | i64::from(ft.dwLowDateTime)
}

fn agora_ft() -> i64 {
    let mut ft = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    // SAFETY: ponteiro para FILETIME local.
    unsafe { GetSystemTimeAsFileTime(&mut ft) };
    ft_para_i64(ft)
}

/// Memória do processo: (memória virtual, memória residente) em bytes. None se a consulta falhar.
fn memoria() -> Option<(u64, u64)> {
    let vm = query::<VM_COUNTERS_EX>(ProcessVmCounters)?;
    Some((vm.VirtualSize as u64, vm.WorkingSetSize as u64))
}

/// Conteúdo de /proc/self/status (sem tempos de CPU, que ficam em stat).
fn status(p: &Process) -> String {
    let pid = pid_text();
    let (vsize, rss) = memoria().unwrap_or((0, 0));
    format!(
        "Name:\t{}\nState:\tR (running)\nTgid:\t{pid}\nPid:\t{pid}\nPPid:\t{}\nUid:\t0\t0\t0\t0\nGid:\t0\t0\t0\t0\nVmSize:\t{} kB\nVmRSS:\t{} kB\nThreads:\t{}\n",
        comm(p),
        ppid(),
        vsize / 1024,
        rss / 1024,
        tids().len()
    )
}

/// /proc/self/stat no formato do Linux (52 campos). Campos não modelados ficam em zero.
fn stat(p: &Process) -> String {
    let mut f: Vec<String> = vec!["0".into(); STAT_FIELDS];
    let set = |f: &mut Vec<String>, n: usize, v: String| f[n - 1] = v;
    set(&mut f, 1, pid_text());
    set(&mut f, 2, format!("({})", comm(p)));
    set(&mut f, 3, "R".into());
    set(&mut f, 4, ppid().to_string());
    if let Some(t) = times() {
        let ticks = |x: i64| (x / USER_HZ_100NS).to_string();
        set(&mut f, 14, ticks(t.UserTime));
        set(&mut f, 15, ticks(t.KernelTime));
        // starttime: ticks desde o boot. Idade = agora - criação; boot = agora_ms - idade.
        let idade_ms = (agora_ft() - t.CreateTime).max(0) / 10_000;
        let boot_ms = unsafe { GetTickCount64() } as i64 - idade_ms;
        set(&mut f, 22, (boot_ms.max(0) / 10).to_string());
    }
    set(&mut f, 18, "20".into()); // prioridade do nice 0 (PRI = 20 + nice)
    set(&mut f, 19, "0".into()); // nice: processo normal
    set(&mut f, 20, "1".into()); // uma thread
    if let Some((vsize, rss)) = memoria() {
        set(&mut f, 23, vsize.to_string());
        set(&mut f, 24, (rss / PAGE).to_string());
    }
    let mut s = f.join(" ");
    s.push('\n');
    s
}

/// /proc/self/mountinfo: a raiz do convidado (pasta do host), /proc e os prefixos em RAM
/// (ELFO_TMPFS, com o mesmo comportamento de tmpfs). Os ids são atribuídos pelo loader.
fn mountinfo() -> String {
    let raiz = files::guest_root_host();
    let mut linhas = vec![
        format!("1 0 0:1 / / rw - elfo {} rw", raiz.display()),
        "2 1 0:2 / /proc rw - proc proc rw".to_string(),
    ];
    for (i, prefixo) in files::tmpfs_prefixes().iter().enumerate() {
        let id = 3 + i;
        linhas.push(format!("{id} 1 0:{id} / {prefixo} rw - tmpfs tmpfs rw"));
    }
    let mut s = linhas.join("\n");
    s.push('\n');
    s
}

/// /proc/mounts: os mesmos pontos de montagem do mountinfo, no formato antigo.
fn mounts() -> String {
    let mut s = String::from("elfo / elfo rw 0 0\nproc /proc proc rw 0 0\n");
    for prefixo in files::tmpfs_prefixes() {
        s.push_str(&format!("tmpfs {prefixo} tmpfs rw 0 0\n"));
    }
    s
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

#[cfg(test)]
mod tests {
    use super::*;

    fn processo(nome: &str) -> Process {
        Process {
            exe: Vec::new(),
            caminho: "/x".into(),
            guest_name: nome.into(),
            argv: vec![nome.into()],
            envp: vec!["A=1".into()],
        }
    }

    #[test]
    fn comm_trunca_em_quinze_bytes() {
        assert_eq!(comm(&processo("programa-muito-longo")), "programa-muito-");
        assert_eq!(comm(&processo("ls")), "ls");
    }

    #[test]
    fn stat_tem_52_campos_com_nome_entre_parenteses() {
        let s = stat(&processo("ls"));
        let campos: Vec<&str> = s.split_whitespace().collect();
        assert_eq!(campos[0], pid_text());
        assert_eq!(campos[1], "(ls)");
        assert_eq!(campos[2], "R");
        assert_eq!(campos.len(), STAT_FIELDS);
    }

    #[test]
    fn raiz_lista_self_e_o_pid() {
        let nomes: Vec<String> = root_entries().into_iter().map(|(n, _)| n).collect();
        assert!(nomes.contains(&"self".to_string()));
        assert!(nomes.contains(&pid_text()));
    }

    #[test]
    fn ambiente_sai_separado_por_nul() {
        let p = processo("ls");
        match process_node(&p, &["environ"]) {
            Some(Entry::File(v)) => assert_eq!(v, b"A=1\0"),
            _ => panic!("environ deveria ser arquivo"),
        }
    }

    #[test]
    fn task_do_pid_aponta_para_as_mesmas_entradas() {
        let p = processo("ls");
        let t = pid_text();
        assert!(matches!(
            process_node(&p, &["task", &t, "status"]),
            Some(Entry::File(_))
        ));
        assert!(process_node(&p, &["task", "999999999"]).is_none());
    }
}
