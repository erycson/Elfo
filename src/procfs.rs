//! Virtual /proc: entries generated on lookup from the process's real state, the
//! open descriptors (files.rs) and memory (mm.rs). Nothing is stored on disk.
//!
//! Tree: /proc/{self,<pid>}/{auxv,cgroup,cmdline,comm,cwd,environ,exe,fd/,fdinfo/,io,limits,maps,
//! mountinfo,ns/,oom_score,root,smaps,smaps_rollup,stat,statm,status,task/}
//! and /proc/{meminfo,cpuinfo,uptime}. The process entries also apply to task/<pid>: the
//! guest has a single thread (real threads arrive in step 9).
//! `stat` fields the loader does not model (pgrp, session, tty, page faults, children's
//! times, signals, etc.) come out as zero, like a process without that information.

use crate::files::{DT_DIR, DT_LNK, DT_REG};
use crate::ptrace::Seen;
use crate::sys::errno::{EINVAL, ESRCH};
use crate::threads;
use crate::{files, mm, procns, procpeer, smaps};
use std::ffi::c_void;
use std::sync::{Mutex, MutexGuard};
use windows_sys::Wdk::System::SystemServices::{KERNEL_USER_TIMES, VM_COUNTERS_EX};
use windows_sys::Wdk::System::Threading::{
    NtQueryInformationProcess, ProcessTimes, ProcessVmCounters,
};
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::Foundation::{FILETIME, HANDLE};
use windows_sys::Win32::System::SystemInformation::{
    GetSystemTimeAsFileTime, GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

/// Pseudo-handle of the current process (-1) for NT queries.
const CURRENT_PROCESS: HANDLE = -1isize as HANDLE;
/// Guest page size (x86-64 Linux).
const PAGE: u64 = 4096;
/// Time units in /proc/<pid>/stat: USER_HZ = 100, that is 10 ms per tick.
const USER_HZ_100NS: i64 = 100_000;
/// Linux /proc/<pid>/stat fields (up to exit_code).
const STAT_FIELDS: usize = 52;
const RLIMIT_SIGPENDING: u64 = 11;

/// The files of a task that differ from one thread of a process to the next.
const PER_THREAD: [&str; 4] = ["comm", "sched", "stat", "status"];

struct Process {
    /// Executable bytes, for reading /proc/self/exe; a large one is read from its path again.
    exe: Option<std::sync::Arc<Vec<u8>>>,
    /// Its path in the guest.
    path: String,
    argv: Vec<String>,
    envp: Vec<String>,
}

static PROCESS: Mutex<Option<Process>> = Mutex::new(None);

fn lock() -> MutexGuard<'static, Option<Process>> {
    PROCESS.lock().expect("procfs mutex poisoned")
}

/// The auxiliary vector the program was started with, as /proc/<pid>/auxv gives it.
static AUXV: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// Takes the auxiliary vector from the stack at `sp`, past the arguments and the environment.
pub fn set_auxv(sp: u64) {
    // SAFETY: the initial stack the loader has just built: argc, argv, envp and auxv.
    let word = |at: u64| unsafe { *(at as *const u64) };
    let mut at = sp + 8 * (word(sp) + 2);
    while word(at) != 0 {
        at += 8;
    }
    at += 8;
    let mut auxv = Vec::new();
    loop {
        let (kind, value) = (word(at), word(at + 8));
        auxv.extend(kind.to_le_bytes());
        auxv.extend(value.to_le_bytes());
        if kind == 0 {
            break;
        }
        at += 16;
    }
    *AUXV.lock().expect("auxv") = auxv;
}

/// Registers the guest's executable, name, argv and envp (at load and on each execve).
pub fn set_process(
    exe: Option<std::sync::Arc<Vec<u8>>>,
    path: String,
    guest_name: String,
    argv: Vec<String>,
    envp: Vec<String>,
) {
    let readable = crate::cred::root()
        || files::ops::stat_guest(&path).map_or(true, |s| crate::cred::allow(&s, crate::cred::R));
    crate::ptrace::new_program(readable);
    let mut g = lock();
    // execve of /proc/self/exe: the path remains that of the executable.
    let path = match &*g {
        Some(p) if path.starts_with("/proc/") => p.path.clone(),
        _ => path,
    };
    let exe = exe.filter(|e| e.len() <= crate::exec::LARGEST_KEPT);
    *g = Some(Process {
        exe,
        path,
        argv,
        envp,
    });
    drop(g);
    // The first 15 bytes of the name of the program (`begin_new_exec`).
    threads::start_name(guest_name.as_bytes());
    publish();
}

/// The full path of the executable of this process.
pub fn program() -> String {
    lock().as_ref().map_or_else(String::new, |p| p.path.clone())
}

/// Makes this process visible in the /proc of the others: name, ids, path, current directory,
/// root, the length of the command line, the command line and the environment.
pub fn publish() {
    let (cwd, root) = files::cwd_and_root();
    let number = files::cwd_number();
    let data = {
        let g = lock();
        let Some(p) = g.as_ref() else { return };
        let ids = crate::cred::ids();
        crate::tree::set_uid(ids[0]);
        crate::sys::sched::publish_bandwidth();
        crate::tree::set_sigpending_limit(crate::limits::rlimit(RLIMIT_SIGPENDING).0);
        let i = ids.map(|v| v.to_string()).join(" ");
        let guard = crate::ptrace::published();
        let strings = |list: &[String]| {
            let mut v = Vec::new();
            for s in list {
                v.extend_from_slice(s.as_bytes());
                v.push(0);
            }
            v
        };
        let (cmdline, environ) = (strings(&p.argv), strings(&p.envp));
        let length = cmdline.len();
        let mut data = threads::comm_of(crate::tree::my());
        data.extend(
            format!(
                "\0{i} {guard}\0{}\0{cwd}\0{number}\0{root}\0{length}\0",
                p.path
            )
            .into_bytes(),
        );
        data.extend(cmdline);
        data.extend(environ);
        data
    };
    crate::tree::publish(&data);
}

/// Another process of the container, as /proc shows it.
struct Other {
    pid: u32,
    real: u32,
    /// The name of its first thread.
    comm: Vec<u8>,
    seen: Seen,
    path: String,
    /// Current directory and root, as this container names them outside any `chroot`.
    cwd: String,
    /// The current directory itself (see `files::follow`).
    cwd_number: u64,
    root: String,
    cmdline: Vec<u8>,
    environ: Vec<u8>,
    stopped: bool,
    /// It ended and was not waited for: it has ids and a name, and no memory nor files.
    zombie: bool,
}

const OTHER_FILES: [&str; 21] = [
    "auxv",
    "cgroup",
    "cmdline",
    "comm",
    "environ",
    "io",
    "limits",
    "maps",
    "mem",
    "mountinfo",
    "mounts",
    "oom_adj",
    "oom_score",
    "oom_score_adj",
    "personality",
    "sched",
    "smaps",
    "smaps_rollup",
    "stat",
    "statm",
    "status",
];

fn other(pid: &str) -> Option<Other> {
    let pid: u32 = pid.parse().ok()?;
    let real = crate::tree::real(pid)?;
    if real == std::process::id() {
        return None;
    }
    let Some((data, stopped)) = crate::tree::record(real) else {
        let z = crate::tree::zombie(real).filter(|z| z.pid == pid)?;
        return dead(&z);
    };
    let mut parts = data.splitn(8, |&b| b == 0);
    let comm = parts.next()?.to_vec();
    let mut text = || Some(String::from_utf8_lossy(parts.next()?).into_owned());
    let (ids, path) = (text()?, text()?);
    let (cwd, number, root, length) = (text()?, text()?, text()?, text()?);
    let rest = parts.next().unwrap_or_default();
    let cwd_number = number.parse().unwrap_or(0);
    let (cmdline, environ) = rest.split_at(length.parse().unwrap_or(0).min(rest.len()));
    Some(Other {
        pid,
        real,
        comm,
        seen: Seen::of(&ids)?,
        path,
        cwd,
        cwd_number,
        root,
        cmdline: cmdline.to_vec(),
        environ: environ.to_vec(),
        stopped,
        zombie: false,
    })
}

fn dead(z: &crate::tree::Zombie) -> Option<Other> {
    let mut parts = z.record.split(|&b| b == 0);
    let comm = parts.next().unwrap_or_default().to_vec();
    let ids = String::from_utf8_lossy(parts.next().unwrap_or_default()).into_owned();
    Some(Other {
        pid: z.pid,
        real: z.real,
        comm,
        seen: Seen::of(&ids)?,
        path: String::new(),
        cwd: String::new(),
        cwd_number: 0,
        root: String::new(),
        cmdline: Vec::new(),
        environ: Vec::new(),
        stopped: false,
        zombie: true,
    })
}

/// Another process that has not ended: only that has an executable, a directory and a root.
fn running(pid: &str) -> Option<Other> {
    other(pid).filter(|o| !o.zombie)
}

const CAP_DAC_OVERRIDE: usize = 1;
const CAP_DAC_READ_SEARCH: usize = 2;
/// Whether this process may look into `o`. One that ended has nothing more to look into.
fn may_inspect(o: &Other) -> bool {
    o.zombie || crate::ptrace::may_read(&o.seen)
}

/// Whether this process may reach into the memory of process `real`.
pub fn may_attach(real: u32) -> bool {
    let o = other(&crate::tree::virt(real).to_string());
    crate::ptrace::may_attach(real, o.as_ref().map(|o| &o.seen))
}

/// The permissions and the owner Linux gives to what is below /proc/<pid> (`tgid_base_stuff`,
/// `task_dump_owner`): the effective user, or root for a process that may not be dumped, except
/// for the folders all may read. None for the rest of /proc.
pub fn permission(guest: &str) -> Option<(u32, u32, u32)> {
    let p = of_process(guest);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    let (pid, rest) = p.split_first()?;
    let own = *pid == "self";
    if !own && pid.parse::<u32>().is_err() {
        return None;
    }
    const OPEN: u32 = 0o555;
    let (folder, mode) = match rest {
        [] | ["task" | "fdinfo"] | ["net", ..] => (true, OPEN),
        ["fd"] => (true, 0o500),
        ["ns"] => (true, 0o511),
        ["auxv" | "environ" | "io" | "personality"] => (false, 0o400),
        ["mem"] => (false, 0o600),
        ["comm" | "oom_adj" | "oom_score_adj" | "sched"] => (false, 0o644),
        _ => (false, 0o444),
    };
    let (ids, dumpable) = if own {
        (crate::cred::ids(), crate::ptrace::dumpable())
    } else {
        let o = other(pid)?;
        (o.seen.ids, o.seen.dumpable || o.zombie)
    };
    Some(if dumpable || folder && mode == OPEN {
        (mode, ids[1], ids[4])
    } else {
        (mode, 0, 0)
    })
}

/// The path below /proc, with that of a thread taken as that of its process.
fn of_process(guest: &str) -> Vec<String> {
    let mut p = parts(guest).unwrap_or_default();
    if p.len() > 3 && p[1] == "task" {
        p.drain(1..3);
    }
    p
}

/// Whether this process may not go through the /proc link at `guest`: exe, cwd, root, a
/// descriptor or a namespace of another process it may not inspect.
pub fn link_denied(guest: &str) -> bool {
    let p = of_process(guest);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    match p.as_slice() {
        [pid, "exe" | "cwd" | "root"] | [pid, "fd" | "ns", _] => {
            other(pid).is_some_and(|o| !may_inspect(&o))
        }
        _ => false,
    }
}

/// Whether this process may not open `guest`, of a process it may not inspect: what shows its
/// memory or its counters (`fs/proc/base.c` asks ptrace read access), and the folders of its
/// descriptors and namespaces, closed to other users.
pub fn open_denied(guest: &str) -> bool {
    let p = of_process(guest);
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    match p.as_slice() {
        [
            pid,
            "auxv" | "environ" | "io" | "maps" | "mem" | "personality" | "smaps" | "smaps_rollup",
        ]
        | [pid, "fdinfo", _]
            if other(pid).is_some_and(|o| !may_inspect(&o)) =>
        {
            true
        }
        // A process reads its own descriptors whoever owns the folder (`proc_fd_permission`).
        ["self", "fd"] => false,
        _ => {
            !crate::caps::has(CAP_DAC_OVERRIDE)
                && !crate::caps::has(CAP_DAC_READ_SEARCH)
                && permission(guest).is_some_and(|(mode, uid, gid)| {
                    let s = files::Stat {
                        mode,
                        uid,
                        gid,
                        ..files::Stat::default()
                    };
                    !crate::cred::allow(&s, crate::cred::R)
                })
        }
    }
}

/// The process a path of /proc is about.
pub fn process_of(guest: &str) -> Option<u32> {
    match parts(guest)?.first()?.as_str() {
        "self" => Some(std::process::id()),
        pid => Some(other(pid)?.real),
    }
}

/// Whether this process may write to a file of /proc that its owner may.
pub fn may_change(guest: &str) -> bool {
    permission(guest).is_some_and(|(_, uid, _)| {
        uid == crate::cred::fsuid() || crate::caps::has(CAP_DAC_OVERRIDE)
    })
}

/// What descriptor `n` of another process points to, if it is a socket.
fn socket_link(real: u32, n: &str) -> Option<String> {
    let n: u64 = n.parse().ok()?;
    let v = crate::files::socket::table::descriptors(real);
    let (_, ino) = v.into_iter().find(|&(fd, _)| fd == n)?;
    Some(format!("socket:[{ino}]"))
}

fn other_node(o: &Other, rest: &[&str]) -> Option<Entry> {
    other_task(o, o.pid, rest)
}

/// The node `rest` of thread `tid` of another process.
fn other_task(o: &Other, tid: u32, rest: &[&str]) -> Option<Entry> {
    // One that does not answer (paused): what is left is what it had published.
    if procpeer::asked(rest)
        && let Some(node) = procpeer::ask(o.real, rest)
    {
        return node;
    }
    if o.zombie && matches!(rest, ["exe" | "cwd" | "root"] | ["fd" | "fdinfo", _]) {
        return None;
    }
    let state = match (o.zombie, o.stopped) {
        (true, _) => "Z (zombie)",
        (_, true) => "T (stopped)",
        _ => "S (sleeping)",
    };
    let ppid = match crate::tree::zombie(o.real).filter(|_| o.zombie) {
        Some(z) => z.ppid,
        None => crate::tree::ppid(o.real),
    };
    let (vsize, rss, times) = match measure(o.real) {
        // The times of a process that ended are there while its parent has it.
        (_, _, times) if o.zombie => (0, 0, times.filter(|_| !crate::tree::alive(o.real))),
        m => m,
    };
    let text = match rest {
        [] => {
            let mut v: Vec<(String, u8)> = OTHER_FILES
                .iter()
                .map(|n| ((*n).to_string(), DT_REG))
                .collect();
            v.push(("cwd".into(), DT_LNK));
            v.push(("exe".into(), DT_LNK));
            v.push(("fd".into(), DT_DIR));
            v.push(("fdinfo".into(), DT_DIR));
            v.push(("net".into(), DT_DIR));
            v.push(("ns".into(), DT_DIR));
            v.push(("root".into(), DT_LNK));
            v.push(("task".into(), DT_DIR));
            return Some(Entry::Dir(v));
        }
        ["task"] => {
            let threads = std::iter::once(o.pid).chain(crate::tree::threads_of(o.real));
            return Some(Entry::Dir(
                threads.map(|t| (t.to_string(), DT_DIR)).collect(),
            ));
        }
        ["task", t, rest @ ..] if rest.first() != Some(&"task") => {
            let t: u32 = t.parse().ok()?;
            if t != o.pid && !crate::tree::threads_of(o.real).contains(&t) {
                return None;
            }
            let node = match rest {
                [file] if PER_THREAD.contains(file) => {
                    procpeer::ask(o.real, &["task", &t.to_string(), file])
                        .flatten()
                        .or_else(|| other_task(o, t, rest))?
                }
                _ => other_node(o, rest)?,
            };
            return Some(match node {
                Entry::Dir(mut v) if rest.is_empty() => {
                    v.retain(|(name, _)| name != "task");
                    Entry::Dir(v)
                }
                node => node,
            });
        }
        // Of one that does not answer, only the sockets are known.
        ["fd"] => {
            let v = crate::files::socket::table::descriptors(o.real);
            return Some(Entry::Dir(
                v.iter().map(|(n, _)| (n.to_string(), DT_LNK)).collect(),
            ));
        }
        ["fd", n] => return Some(Entry::Link(socket_link(o.real, n)?)),
        ["cmdline"] => return Some(Entry::File(o.cmdline.clone())),
        ["environ"] => return Some(Entry::File(o.environ.clone())),
        ["mem"] => return Some(Entry::File(Vec::new())),
        ["exe"] => return Some(Entry::Link(o.path.clone())),
        ["cwd"] => return Some(Entry::Link(files::seen_as(&o.cwd))),
        ["root"] => return Some(Entry::Link(files::seen_as(&o.root))),
        ["comm"] => return Some(Entry::File([&o.comm[..], b"\n"].concat())),
        ["statm"] => format!("{} {} 0 0 0 0 0\n", vsize / PAGE, rss / PAGE),
        ["cgroup"] => CGROUP_OF_PROCESS.into(),
        ["mountinfo"] => files::mounts::mountinfo_text(),
        ["mounts"] => files::mounts::mounts_text(),
        ["net", rest @ ..] => return net(rest),
        [name @ ("oom_adj" | "oom_score" | "oom_score_adj")] => oom_text(o.real, name, rss),
        ["status"] => {
            let id = |i: usize| o.seen.ids[i];
            let text = format!(
                "State:\t{state}\nTgid:\t{p}\nPid:\t{tid}\nPPid:\t{ppid}\nUid:\t{}\t{}\t{}\t{}\nGid:\t{}\t{}\t{}\t{}\nVmSize:\t{} kB\nVmRSS:\t{} kB\nThreads:\t{}\n",
                id(0),
                id(1),
                id(2),
                id(1),
                id(3),
                id(4),
                id(5),
                id(4),
                vsize / 1024,
                rss / 1024,
                1 + crate::tree::threads_of(o.real).len(),
                p = o.pid,
            );
            return Some(Entry::File(named(&o.comm, &text)));
        }
        ["stat"] => {
            let mut f: Vec<String> = vec!["0".into(); STAT_FIELDS];
            f[0] = tid.to_string();
            f[2] = state[..1].into();
            f[3] = ppid.to_string();
            f[4] = crate::tree::group(o.real).unwrap_or(0).to_string();
            f[5] = crate::tree::session(o.real).unwrap_or(0).to_string();
            fill_terminal(&mut f, crate::tree::session(o.real));
            fill_usage(&mut f, times, vsize, rss);
            return Some(Entry::File(stat_line(&f, &o.comm)));
        }
        _ => return None,
    };
    Some(Entry::File(text.into_bytes()))
}

/// Memory (virtual, resident) and times of another process of the container.
fn measure(pid: u32) -> (u64, u64, Option<KERNEL_USER_TIMES>) {
    // SAFETY: opened only to query; closed below.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return (0, 0, None);
    }
    let vm = query::<VM_COUNTERS_EX>(h, ProcessVmCounters);
    let times = query::<KERNEL_USER_TIMES>(h, ProcessTimes);
    // SAFETY: the handle opened above.
    unsafe { CloseHandle(h) };
    let (vsize, rss) = vm.map_or((0, 0), |v| (v.VirtualSize as u64, v.WorkingSetSize as u64));
    (vsize, rss, times)
}

/// The fields of stat that come from the Windows process: CPU time, start and memory.
fn fill_usage(f: &mut [String], times: Option<KERNEL_USER_TIMES>, vsize: u64, rss: u64) {
    if let Some(t) = times {
        let ticks = |x: i64| (x / USER_HZ_100NS).to_string();
        f[13] = ticks(t.UserTime);
        f[14] = ticks(t.KernelTime);
        // starttime: ticks since boot. Age = now - creation; boot = now_ms - age.
        let age_ms = (now_ft() - t.CreateTime).max(0) / 10_000;
        let boot_ms = unsafe { GetTickCount64() } as i64 - age_ms;
        f[21] = (boot_ms.max(0) / 10).to_string();
    }
    f[17] = "20".into(); // priority for nice 0 (PRI = 20 + nice)
    f[18] = "0".into(); // nice: normal process
    f[19] = "1".into(); // one thread
    f[22] = vsize.to_string();
    f[23] = (rss / PAGE).to_string();
}

/// Result of a /proc entry.
pub enum Entry {
    /// File with the contents generated on lookup.
    File(Vec<u8>),
    /// Directory: (name, `DT_*` type) of each entry.
    Dir(Vec<(String, u8)>),
    /// Link whose target is a guest path (cwd, root).
    Link(String),
    /// Link to an open descriptor (/proc/<pid>/fd/N).
    Fd(u64),
}

/// Real pid of this process, as text.
fn pid_text() -> String {
    crate::tree::my().to_string()
}

/// Components after "/proc". The real pid becomes "self" in the first component and in task/<pid>.
fn parts(guest: &str) -> Option<Vec<String>> {
    let rest = guest.strip_prefix("/proc")?.trim_start_matches('/');
    let mut v: Vec<String> = rest
        .split('/')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    // `thread-self` is the folder of the calling thread.
    if v.first().is_some_and(|f| f == "thread-self") {
        v.splice(
            ..1,
            [
                "self".into(),
                "task".into(),
                crate::threads::gettid().to_string(),
            ],
        );
    }
    let me = pid_text();
    if let Some(first) = v.first_mut() {
        if *first == me {
            *first = "self".into();
        } else if let Ok(tid) = first.parse() {
            of_thread_alone(&mut v, tid);
        }
    }
    let of_thread = v.len() == 4 && PER_THREAD.contains(&v[3].as_str());
    if v.len() >= 3 && v[0] == "self" && v[1] == "task" && is_thread(&v[2]) && !of_thread {
        v[2] = "self".into();
    }
    Some(v)
}

/// `/proc/<tid>` of a thread that is not the first: not listed, but it opens (`proc_pid_lookup`
/// takes any task), and shows that thread of its process.
fn of_thread_alone(v: &mut Vec<String>, tid: u32) {
    let process = if is_thread(&v[0]) {
        "self".to_string()
    } else {
        match crate::tree::process_of_thread(tid) {
            Some(real) => crate::tree::virt(real).to_string(),
            None => return,
        }
    };
    if v.len() == 2 && PER_THREAD.contains(&v[1].as_str()) {
        let file = v.pop().expect("two parts");
        *v = vec![process, "task".into(), tid.to_string(), file];
    } else {
        v[0] = process;
    }
}

/// The thread of this process whose `comm` is at `guest`, which it may write.
pub fn own_comm(guest: &str) -> Option<u32> {
    let p = parts(guest)?;
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    match p.as_slice() {
        ["self", "comm"] => Some(crate::tree::my()),
        ["self", "task", t, "comm"] => t.parse().ok(),
        _ => None,
    }
}

/// A write to `comm`: only the threads of a process rename each other (`comm_write`).
pub fn set_comm(guest: &str, data: &[u8]) -> i64 {
    let Some(tid) = own_comm(guest) else {
        return -EINVAL;
    };
    if tid != crate::tree::my() && threads::find(tid).is_none() {
        return -ESRCH;
    }
    threads::set_name_of(tid, data);
    data.len() as i64
}

/// What a link of /proc that leads to a file or directory of the container stands for.
pub enum Held {
    /// The current directory of the caller.
    Cwd,
    /// The root of the caller.
    Root,
    /// Descriptor `n` of the caller.
    Fd(u64),
    /// The cwd or root of another process.
    Name(String),
}

pub fn held_link(guest: &str) -> Option<Held> {
    let p = parts(guest)?;
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    match p.as_slice() {
        ["self", "fd", n] => n.parse().ok().map(Held::Fd),
        ["self", "cwd"] => Some(Held::Cwd),
        ["self", "root"] => Some(Held::Root),
        [pid, "cwd"] => Some(Held::Name(running(pid)?.cwd)),
        [pid, "root"] => Some(Held::Name(running(pid)?.root)),
        _ => None,
    }
}

/// Tids of the live threads; the leader (tid == pid) always shows up.
fn tids() -> Vec<String> {
    let mut v: Vec<String> = threads::tids().iter().map(u32::to_string).collect();
    if v.is_empty() {
        v.push(pid_text());
    }
    v
}

fn is_thread(t: &str) -> bool {
    tids().iter().any(|x| x == t)
}

/// Looks up the /proc node for the guest path.
pub fn lookup(guest: &str) -> Option<Entry> {
    if guest == "/sys/fs/cgroup" || guest.starts_with("/sys/fs/cgroup/") {
        return cgroup(guest.strip_prefix("/sys/fs/cgroup")?.trim_matches('/'));
    }
    if guest == "/sys/devices/system/cpu" || guest.starts_with("/sys/devices/system/cpu/") {
        return cpu_folder(
            guest
                .strip_prefix("/sys/devices/system/cpu")?
                .trim_matches('/'),
        );
    }
    if guest == "/sys/class/net" || guest.starts_with("/sys/class/net/") {
        return net_class(guest.strip_prefix("/sys/class/net")?.trim_matches('/'));
    }
    if crate::input::enabled()
        && (guest == "/sys/class/input" || guest.starts_with("/sys/class/input/"))
    {
        return input_class(guest.strip_prefix("/sys/class/input")?.trim_matches('/'));
    }
    if crate::input::enabled()
        && let Some(path) = guest.strip_prefix("/sys/class/")
        && matches!(path.split('/').next(), Some("leds" | "power_supply"))
    {
        return controller_class(path.trim_end_matches('/'));
    }
    if crate::audio::alsa::enabled()
        && (guest == "/sys/class/sound" || guest.starts_with("/sys/class/sound/"))
    {
        let rest = guest.strip_prefix("/sys/class/sound")?.trim_matches('/');
        return crate::audio::alsa::class(rest);
    }
    let p = parts(guest)?;
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    match p.as_slice() {
        ["asound", rest @ ..] if crate::audio::alsa::enabled() => crate::audio::alsa::proc(rest),
        [] => Some(Entry::Dir(root_entries())),
        ["net", rest @ ..] | ["self", "net", rest @ ..] => net(rest),
        ["meminfo"] => Some(Entry::File(meminfo().into_bytes())),
        ["cpuinfo"] => Some(Entry::File(cpuinfo().into_bytes())),
        ["stat"] => Some(Entry::File(system_stat().into_bytes())),
        ["uptime"] => Some(Entry::File(uptime().into_bytes())),
        ["mounts"] => Some(Entry::File(files::mounts::mounts_text().into_bytes())),
        ["sys", rest @ ..] => sysctl(rest),
        ["version"] => Some(Entry::File(version().into_bytes())),
        ["1"] if crate::tree::has_init() => Some(Entry::Dir(
            [
                "cgroup",
                "cmdline",
                "comm",
                "limits",
                "mountinfo",
                "mounts",
                "stat",
                "status",
            ]
            .iter()
            .map(|n| ((*n).to_string(), DT_REG))
            .collect(),
        )),
        ["1", f] if crate::tree::has_init() => {
            let text = match *f {
                "cgroup" => CGROUP_OF_PROCESS.into(),
                "cmdline" => crate::limits::get("init_cmd").unwrap_or_default(),
                "limits" => crate::limits::first_limits_text(),
                "mountinfo" => files::mounts::mountinfo_text(),
                "mounts" => files::mounts::mounts_text(),
                "comm" => "docker-init
"
                .into(),
                "stat" => {
                    let mut f: Vec<String> = vec!["0".into(); STAT_FIELDS];
                    f[0] = "1".into();
                    f[1] = "(docker-init)".into();
                    f[2] = "S".into();
                    f[4] = "1".into();
                    f[5] = "1".into();
                    format!(
                        "{}
",
                        f.join(" ")
                    )
                }
                "status" => "Name:	docker-init
State:	S (sleeping)
Tgid:	1
Pid:	1
PPid:	0
Uid:	0	0	0	0
Gid:	0	0	0	0
"
                .into(),
                _ => return None,
            };
            Some(Entry::File(text.into_bytes()))
        }
        ["self"] => Some(Entry::Dir(process_entries(true))),
        ["self", rest @ ..] => {
            let g = lock();
            let proc_ = g.as_ref()?;
            process_node(proc_, rest)
        }
        [pid, rest @ ..] => other_node(&other(pid)?, rest),
    }
}

/// Readlink target for entries that are links in /proc.
pub fn link(guest: &str) -> Option<String> {
    if guest.trim_end_matches('/') == "/proc/thread-self" {
        return Some(format!("{}/task/{}", pid_text(), crate::threads::gettid()));
    }
    let p = parts(guest)?;
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    match p.as_slice() {
        // Its number stands for the same process, and is a folder.
        ["self"] => guest.contains("self").then(pid_text),
        [pid, "exe"] if *pid != "self" => running(pid).map(|o| o.path),
        ["self", "exe"] => {
            let g = lock();
            let proc_ = g.as_ref()?;
            Some(proc_.path.clone())
        }
        ["self", "cwd"] => Some(files::ops::cwd()),
        ["self", "root"] => Some("/".into()),
        ["mounts"] => Some("self/mounts".into()),
        ["self", "fd", n] => files::fd_guest_name(n.parse().ok()?),
        ["self", "ns", name] | ["self", "task", _, "ns", name] => procns::link(name),
        [_, "fd" | "ns", _] | [_, "task", _, "fd" | "ns", _] => match lookup(guest)? {
            Entry::Link(target) => Some(target),
            _ => None,
        },
        [pid, "cwd"] => {
            let o = running(pid)?;
            Some(files::seen_as(&files::published_cwd(&o.cwd, o.cwd_number)))
        }
        [pid, "root"] => Some(files::seen_as(&running(pid)?.root)),
        _ => None,
    }
}

/// /proc entries at the root: the process itself (self and pid), and the system files.
fn root_entries() -> Vec<(String, u8)> {
    let mut v = vec![("self".into(), DT_LNK), ("thread-self".into(), DT_LNK)];
    if crate::tree::has_init() {
        v.push(("1".into(), DT_DIR));
    }
    for real in crate::tree::visible() {
        let pid = crate::tree::virt(real);
        if pid != 0 && real != std::process::id() {
            v.push((pid.to_string(), DT_DIR));
        }
    }
    v.extend((crate::tree::zombies().iter()).map(|z| (z.pid.to_string(), DT_DIR)));
    v.extend([
        (pid_text(), DT_DIR),
        ("meminfo".into(), DT_REG),
        ("cpuinfo".into(), DT_REG),
        ("stat".into(), DT_REG),
        ("uptime".into(), DT_REG),
        ("version".into(), DT_REG),
        ("mounts".into(), DT_LNK),
        ("net".into(), DT_DIR),
        ("sys".into(), DT_DIR),
    ]);
    if crate::audio::alsa::enabled() {
        v.push(("asound".into(), DT_DIR));
    }
    v
}

/// /proc/self entries. `task` does not repeat inside task/<tid>.
fn process_entries(leader: bool) -> Vec<(String, u8)> {
    let mut v: Vec<(String, u8)> = [
        "auxv",
        "cgroup",
        "cmdline",
        "comm",
        "cwd",
        "environ",
        "exe",
        "fd",
        "fdinfo",
        "io",
        "maps",
        "mem",
        "mountinfo",
        "mounts",
        "net",
        "ns",
        "limits",
        "oom_adj",
        "oom_score",
        "oom_score_adj",
        "personality",
        "root",
        "sched",
        "smaps",
        "smaps_rollup",
        "stat",
        "statm",
        "status",
    ]
    .iter()
    .map(|n| {
        let kind = match *n {
            "fd" | "fdinfo" | "net" | "ns" => DT_DIR,
            "cwd" | "exe" | "root" => DT_LNK,
            _ => DT_REG,
        };
        ((*n).to_string(), kind)
    })
    .collect();
    if leader {
        v.push(("task".into(), DT_DIR));
    }
    v
}

/// `oom_adj`, `oom_score` or `oom_score_adj` of process `real`, which has `rss` bytes in memory.
fn oom_text(real: u32, name: &str, rss: u64) -> String {
    let adj = crate::limits::oom_score_adj(real);
    let value = match name {
        "oom_score_adj" => adj,
        "oom_adj" if adj == -1000 => -17,
        "oom_adj" => adj * 17 / 1000,
        _ => oom_score(rss, adj),
    };
    format!("{value}\n")
}

/// As `proc_oom_score`: what the OOM killer of the machine would make of it, of RAM and swap
/// together, scaled to 0..2000.
fn oom_score(rss: u64, adj: i64) -> i64 {
    let total = machine_memory().map_or(0, |m| m.ullTotalPageFile.max(m.ullTotalPhys)) as i64;
    if adj == -1000 || total == 0 {
        return 0;
    }
    let badness = rss as i64 + adj * (total / 1000);
    (1000 + badness.saturating_mul(1000) / total) * 2 / 3
}

/// `/proc/version`: what `uname` says, and who built it (`linux_proc_banner`).
fn version() -> String {
    format!(
        "Linux version {} (elfo@elfo) (rustc) {}\n",
        crate::sys::KERNEL_RELEASE,
        crate::sys::KERNEL_VERSION
    )
}

/// `statm`: size, resident, what is not anonymous of it, code, 0, data with the stack, 0.
fn statm(m: &smaps::Memory) -> String {
    format!(
        "{} {} {} {} 0 {} 0\n",
        m.size / PAGE,
        m.resident() / PAGE,
        (m.file + m.shared) / PAGE,
        m.text / PAGE,
        (m.data + m.stack) / PAGE
    )
}

/// Node inside /proc/self (or task/<pid>, without `task`).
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
        ["comm"] => Entry::File(comm_file(crate::tree::my())),
        ["environ"] => {
            let mut v = Vec::new();
            for e in &proc_.envp {
                v.extend_from_slice(e.as_bytes());
                v.push(0);
            }
            Entry::File(v)
        }
        ["exe"] => match &proc_.exe {
            Some(data) => Entry::File(data.to_vec()),
            None => Entry::Link(proc_.path.clone()),
        },
        ["maps"] => Entry::File(mm::maps_text().into_bytes()),
        // Only to be found: it is read where it is opened.
        ["mem"] => Entry::File(Vec::new()),
        ["smaps"] => Entry::File(smaps::smaps().into_bytes()),
        ["smaps_rollup"] => Entry::File(smaps::rollup().into_bytes()),
        ["auxv"] => Entry::File(AUXV.lock().expect("auxv").clone()),
        ["cgroup"] => Entry::File(CGROUP_OF_PROCESS.into()),
        ["io"] => Entry::File(crate::iocount::text().into_bytes()),
        ["personality"] => Entry::File(crate::sys::proc::personality_text().into_bytes()),
        ["net", rest @ ..] => return net(rest),
        ["ns"] => Entry::Dir(
            procns::NAMES
                .iter()
                .map(|n| ((*n).to_string(), DT_LNK))
                .collect(),
        ),
        ["ns", name] => Entry::Link(procns::link(name)?),
        ["fdinfo"] => Entry::Dir(
            files::fd_numbers()
                .into_iter()
                .map(|n| (n.to_string(), DT_REG))
                .collect(),
        ),
        ["fdinfo", n] => Entry::File(procns::fdinfo(n.parse().ok()?)?.into_bytes()),
        ["mountinfo"] => Entry::File(files::mounts::mountinfo_text().into_bytes()),
        ["status"] => Entry::File(status(crate::tree::my())),
        ["stat"] => Entry::File(stat(crate::tree::my())),
        ["sched"] => Entry::File(sched_text(crate::tree::my())),
        ["cwd"] => Entry::Link(files::ops::cwd()),
        ["root"] => Entry::Link("/".into()),
        ["mounts"] => Entry::File(files::mounts::mounts_text().into_bytes()),
        ["limits"] => Entry::File(crate::limits::limits_text().into_bytes()),
        [name @ ("oom_adj" | "oom_score" | "oom_score_adj")] => {
            let rss = smaps::memory().resident();
            Entry::File(oom_text(std::process::id(), name, rss).into_bytes())
        }
        ["statm"] => Entry::File(statm(&smaps::memory()).into_bytes()),
        ["fd"] => Entry::Dir(
            files::fd_numbers()
                .into_iter()
                .map(|n| (n.to_string(), DT_LNK))
                .collect(),
        ),
        ["fd", n] => {
            let n: u64 = n.parse().ok()?;
            files::fd_guest_name(n)?;
            Entry::Fd(n)
        }
        ["task"] => Entry::Dir(tids().into_iter().map(|t| (t, DT_DIR)).collect()),
        // Every thread shows the same process.
        ["task", t] if *t == "self" || is_thread(t) => Entry::Dir(process_entries(false)),
        ["task", t, "comm"] if is_thread(t) => Entry::File(comm_file(t.parse().ok()?)),
        ["task", t, "stat"] if is_thread(t) => Entry::File(stat(t.parse().ok()?)),
        ["task", t, "status"] if is_thread(t) => Entry::File(status(t.parse().ok()?)),
        ["task", t, "sched"] if is_thread(t) => Entry::File(sched_text(t.parse().ok()?)),
        ["task", t, rest @ ..] if (*t == "self" || is_thread(t)) && !rest.is_empty() => {
            return process_node(proc_, rest);
        }
        _ => return None,
    })
}

/// `/proc/<pid>/cgroup` under cgroup v2 with its own cgroup namespace, as Docker runs it.
const CGROUP_OF_PROCESS: &str = "0::/\n";

/// The node of this process that another asks for.
pub fn own_node(rest: &[&str]) -> Option<Entry> {
    let g = lock();
    process_node(g.as_ref()?, rest)
}

/// Files of /sys/fs/cgroup (cgroup v2 of the container), from the limits table.
fn cgroup(rest: &str) -> Option<Entry> {
    let l = crate::limits::all();
    let n = |k: &str| l.get(k).and_then(|v| v.parse::<i64>().ok());
    let max = |v: Option<i64>| {
        v.filter(|x| *x > 0)
            .map_or("max".to_string(), |x| x.to_string())
    };
    let files = [
        "cgroup.controllers",
        "cgroup.procs",
        "cgroup.type",
        "cpu.max",
        "cpu.weight",
        "cpuset.cpus",
        "cpuset.cpus.effective",
        "cpuset.mems",
        "cpuset.mems.effective",
        "io.max",
        "io.weight",
        "memory.current",
        "memory.events",
        "memory.events.local",
        "memory.high",
        "memory.low",
        "memory.max",
        "memory.min",
        "memory.oom.group",
        "memory.peak",
        "memory.stat",
        "memory.swap.current",
        "memory.swap.events",
        "memory.swap.high",
        "memory.swap.max",
        "memory.swap.peak",
        "pids.current",
        "pids.events",
        "pids.max",
        "pids.peak",
    ];
    if rest.is_empty() {
        return Some(Entry::Dir(
            files.iter().map(|f| ((*f).to_string(), DT_REG)).collect(),
        ));
    }
    let text = match rest {
        "cgroup.controllers" => "cpuset cpu io memory pids\n".to_string(),
        "cgroup.procs" => crate::tree::pids()
            .iter()
            .map(|p| format!("{}\n", crate::tree::virt(*p)))
            .collect(),
        "cgroup.type" => "domain\n".into(),
        "cpu.max" => match n("cpu_rate") {
            // Of the whole machine, as the Job takes it.
            Some(r) => {
                let all = i64::from(crate::cpusets::machine().count_ones());
                format!("{} 100000\n", r * all * 100_000 / 10_000)
            }
            None => "max 100000\n".into(),
        },
        "cpu.weight" => {
            // Docker's conversion of cpu-shares (2..262144) to the v2 weight (1..10000).
            let shares = n("cpu_shares").unwrap_or(1024);
            format!("{}\n", 1 + ((shares - 2).max(0) * 9999) / 262_142)
        }
        "cpuset.cpus" | "cpuset.cpus.effective" => {
            format!("{}\n", mask_text(crate::cpusets::visible()))
        }
        "cpuset.mems" | "cpuset.mems.effective" => {
            format!("{}\n", l.get("cpuset_mems").map_or("0", String::as_str))
        }
        "io.max" => io_max(&l),
        "io.weight" => {
            let mut t = format!(
                "default {}\n",
                n("blkio_weight").filter(|w| *w > 0).unwrap_or(100)
            );
            for (i, d) in list_of(&l, "blkio_weight_device").iter().enumerate() {
                if let Some((_, w)) = d.rsplit_once(':') {
                    t.push_str(&format!("8:{} {w}\n", i * 16));
                }
            }
            t
        }
        "memory.current" => format!("{}\n", cgroup_memory().current),
        // The only cgroup there is: the same as with those below it.
        "memory.events" | "memory.events.local" => {
            let r = crate::status::oom_stats();
            format!(
                "low 0\nhigh 0\nmax {}\noom {}\noom_kill {}\noom_group_kill 0\n",
                r.reclaims, r.ooms, r.kills
            )
        }
        // Linux 5.19; only since 6.12 can it be written, to start again.
        "memory.peak" => format!("{}\n", cgroup_memory().peak),
        "memory.stat" => memory_stat(&cgroup_memory()),
        "memory.high" => "max\n".into(),
        "memory.low" => format!("{}\n", n("reservation").unwrap_or(0)),
        "memory.max" => format!("{}\n", max(n("memory"))),
        "memory.min" | "memory.oom.group" => "0\n".into(),
        "memory.swap.current" => format!("{}\n", crate::status::oom_stats().swap),
        "memory.swap.peak" => format!("{}\n", crate::status::oom_stats().swap_peak),
        "memory.swap.high" => "max\n".into(),
        // Going past the bound is what calls the killer.
        "memory.swap.events" => {
            let ooms = crate::status::oom_stats().ooms;
            format!("high 0\nmax {ooms}\nfail {ooms}\n")
        }
        "memory.swap.max" => match (n("memswap"), n("memory")) {
            (Some(-1), _) => "max\n".into(),
            (Some(s), Some(m)) if s > 0 => format!("{}\n", s - m),
            // Docker's default: as much swap as memory.
            (_, Some(m)) if m > 0 => format!("{m}\n"),
            _ => "max\n".into(),
        },
        "pids.current" => format!("{}\n", crate::tree::tasks().0),
        "pids.events" => format!("max {}\n", crate::tree::tasks().3),
        "pids.max" => match crate::tree::tasks().1 {
            0 => "max\n".into(),
            m => format!("{m}\n"),
        },
        "pids.peak" => format!("{}\n", crate::tree::tasks().2),
        _ => return None,
    };
    Some(Entry::File(text.into_bytes()))
}

/// The memory of the container as its cgroup counts it.
struct CgroupMemory {
    current: u64,
    peak: u64,
    anon: u64,
    shared: u64,
    tmpfs: u64,
    faults: u64,
}

fn cgroup_memory() -> CgroupMemory {
    crate::files::tell_files(true);
    let all = crate::oom::together(&crate::tree::pids());
    // In no working set while nobody maps them, and in the shared pages of who does.
    let tmpfs = crate::ram::written();
    let (anon, shared) = (all.private as u64, (all.shared as u64).max(tmpfs));
    // What does not fit is in the swap.
    let most = crate::limits::num("memory").filter(|m| *m > 0);
    // The OOM killer, which looks at every page, also knows of what is not resident.
    let oom = crate::status::oom_stats();
    let told = shared.max(tmpfs + oom.hidden as u64);
    let current = (anon + told).min(most.map_or(u64::MAX, |m| m as u64));
    let (left, faults) = crate::tree::left_memory();
    let seen = oom.peak as u64;
    CgroupMemory {
        current,
        peak: current.max(seen).max(left).max(all.peak as u64),
        anon,
        shared,
        tmpfs,
        faults: faults + all.faults,
    }
}

/// `memory.stat`, with the lines that have a count behind them. Windows does not say which pages
/// were used of late, so all are in the lists new pages start in.
fn memory_stat(m: &CgroupMemory) -> String {
    let file = m.shared - m.tmpfs;
    format!(
        "anon {}\nfile {}\nshmem {}\nfile_mapped {file}\ninactive_anon {}\nactive_anon 0\n\
         inactive_file {file}\nactive_file 0\nunevictable 0\npgfault {}\n",
        m.anon,
        m.shared,
        m.tmpfs,
        m.anon + m.tmpfs,
        m.faults,
    )
}

fn list_of(l: &std::collections::BTreeMap<String, String>, key: &str) -> Vec<String> {
    l.get(key)
        .map(|v| {
            v.split(';')
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// `io.max`: one line per device with its rates (`max` where there is no limit).
fn io_max(l: &std::collections::BTreeMap<String, String>) -> String {
    let mut devs: Vec<String> = Vec::new();
    let keys = ["read_bps", "write_bps", "read_iops", "write_iops"];
    for k in keys {
        for d in list_of(l, k) {
            if let Some((p, _)) = d.rsplit_once(':')
                && !devs.iter().any(|x| x == p)
            {
                devs.push(p.to_string());
            }
        }
    }
    let mut t = String::new();
    for (i, d) in devs.iter().enumerate() {
        let rate = |k: &str| {
            list_of(l, k)
                .iter()
                .find_map(|x| x.strip_prefix(&format!("{d}:")).map(String::from))
                .unwrap_or_else(|| "max".into())
        };
        t.push_str(&format!(
            "8:{} rbps={} wbps={} riops={} wiops={}\n",
            i * 16,
            rate("read_bps"),
            rate("write_bps"),
            rate("read_iops"),
            rate("write_iops")
        ));
    }
    t
}

/// `0-3,5` for a processor mask.
fn mask_text(mask: u64) -> String {
    const N: usize = u64::BITS as usize;
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < N {
        if mask >> i & 1 == 1 {
            let a = i;
            while i + 1 < N && mask >> (i + 1) & 1 == 1 {
                i += 1;
            }
            out.push(if a == i {
                a.to_string()
            } else {
                format!("{a}-{i}")
            });
        }
        i += 1;
    }
    out.join(",")
}

/// The `comm` file of thread `tid` of this process.
fn comm_file(tid: u32) -> Vec<u8> {
    let mut data = threads::comm_of(tid);
    data.push(b'\n');
    data
}

/// `status` of a task named `name`, the other lines being `rest`. The name has its newlines and
/// backslashes written with a backslash (`proc_task_name`).
fn named(name: &[u8], rest: &str) -> Vec<u8> {
    let mut data = b"Name:\t".to_vec();
    for &b in name {
        match b {
            b'\n' => data.extend(b"\\n"),
            b'\\' => data.extend(b"\\\\"),
            b => data.push(b),
        }
    }
    data.push(b'\n');
    data.extend(rest.as_bytes());
    data
}

/// A line of `stat`: the name is field 2, between parentheses and as it is.
fn stat_line(fields: &[String], name: &[u8]) -> Vec<u8> {
    let mut data = format!("{} (", fields[0]).into_bytes();
    data.extend(name);
    data.extend(format!(") {}\n", fields[2..].join(" ")).into_bytes());
    data
}

/// Query of NT structures of a process. None if the query fails.
fn query<T>(process: HANDLE, class: i32) -> Option<T> {
    // SAFETY: the struct is filled in by the query; `len` is the exact size of T.
    let mut v: T = unsafe { std::mem::zeroed() };
    let mut len = 0u32;
    // SAFETY: pointer and size of struct T; the NT writes at most that size.
    let st = unsafe {
        NtQueryInformationProcess(
            process,
            class,
            (&mut v as *mut T).cast::<c_void>(),
            std::mem::size_of::<T>() as u32,
            &mut len,
        )
    };
    (st >= 0).then_some(v)
}

/// Process creation time (FILETIME) and CPU times in units of 100 ns.
fn times() -> Option<KERNEL_USER_TIMES> {
    query::<KERNEL_USER_TIMES>(CURRENT_PROCESS, ProcessTimes)
}

/// Parent according to the guest's tree (1 for the initial or orphaned process).
pub fn ppid() -> u32 {
    crate::tree::ppid(std::process::id())
}

fn ft_para_i64(ft: FILETIME) -> i64 {
    (i64::from(ft.dwHighDateTime) << 32) | i64::from(ft.dwLowDateTime)
}

fn now_ft() -> i64 {
    let mut ft = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    // SAFETY: pointer to a local FILETIME.
    unsafe { GetSystemTimeAsFileTime(&mut ft) };
    ft_para_i64(ft)
}

fn counters() -> Option<VM_COUNTERS_EX> {
    query::<VM_COUNTERS_EX>(CURRENT_PROCESS, ProcessVmCounters)
}

/// The state of this process and the processors of its thread: of the caller, or, told to
/// another process, of one that waits and of the leader.
fn state_and_mask() -> (&'static str, u64) {
    use crate::sys::info::{current_thread, thread_mask};
    if !procpeer::serving() {
        return ("R (running)", thread_mask(current_thread()));
    }
    let leader = threads::tids().first().and_then(|&t| threads::handle(t));
    let mask = leader.map_or_else(crate::cpusets::visible, thread_mask);
    let state = if threads::stopped() {
        "T (stopped)"
    } else {
        "S (sleeping)"
    };
    (state, mask)
}

/// A CPU mask of a machine with `n` processors as the kernel writes it (`%*pb`): all its digits, by
/// groups of 32 bits.
fn cpu_mask(mask: u64, n: u32) -> String {
    let digits = |bits: u32| bits.div_ceil(4) as usize;
    match n {
        0..=32 => format!("{mask:0width$x}", width = digits(n)),
        _ => format!(
            "{:0width$x},{:08x}",
            mask >> 32,
            mask as u32,
            width = digits(n - 32)
        ),
    }
}

/// A CPU mask as the kernel writes it: `0-3,6`.
fn cpu_list(mask: u64) -> String {
    let mut out = Vec::new();
    let mut i = 0;
    while i < 64 {
        if mask >> i & 1 == 1 {
            let from = i;
            while i < 63 && mask >> (i + 1) & 1 == 1 {
                i += 1;
            }
            out.push(if from == i {
                from.to_string()
            } else {
                format!("{from}-{i}")
            });
        }
        i += 1;
    }
    out.join(",")
}

fn memory_lines(m: &smaps::Memory, peak_size: u64, peak_rss: u64) -> String {
    let locked = mm::locked_bytes();
    [
        ("VmPeak", peak_size),
        ("VmSize", m.size),
        ("VmLck", locked),
        // Nothing here pins pages (`pinned_vm`, for devices).
        ("VmPin", 0),
        ("VmHWM", peak_rss),
        ("VmRSS", m.resident()),
        ("RssAnon", m.anonymous),
        ("RssFile", m.file),
        ("RssShmem", m.shared),
        ("VmData", m.data),
        ("VmStk", m.stack),
        ("VmExe", m.text),
        ("VmLib", m.library),
        ("VmPTE", m.page_tables),
        ("VmSwap", m.swap),
    ]
    .iter()
    .map(|(name, bytes)| format!("{name}:\t{:>8} kB\n", bytes / 1024))
    .collect()
}

/// Contents of `status` of thread `tid` (without CPU times, which are in stat).
fn status(tid: u32) -> Vec<u8> {
    let pid = pid_text();
    let vm = counters();
    let m = smaps::memory();
    let rss = m.resident();
    // The peaks Windows keeps are of the loader too: what is of it now was so then.
    let (peak_vsize, peak_rss) = vm.map_or((m.size, rss), |v| {
        let guest = |peak: usize, now: usize, guest: u64| {
            guest.max((peak as u64).saturating_sub((now as u64).saturating_sub(guest)))
        };
        (
            guest(v.PeakVirtualSize, v.VirtualSize, m.size),
            guest(v.PeakWorkingSetSize, v.WorkingSetSize, rss),
        )
    });
    let i = crate::cred::ids();
    let (mut state, mut cpus) = state_and_mask();
    let traced = crate::ptrace::table::of(tid);
    if traced.is_some_and(|e| e.stopped()) {
        state = "t (tracing stop)";
    }
    if let Some(h) = threads::handle(tid) {
        cpus = crate::sys::info::thread_mask(h);
    }
    let text = format!(
        "Umask:\t{:04o}\nState:\t{state}\nTgid:\t{pid}\nNgid:\t0\nPid:\t{tid}\nPPid:\t{}\nTracerPid:\t{}\n\
         Uid:\t{}\t{}\t{}\t{}\nGid:\t{}\t{}\t{}\t{}\nFDSize:\t{}\nGroups:\t{}\n{}Threads:\t{}\nSigQ:\t{}/{}\n{}Cpus_allowed:\t{}\nCpus_allowed_list:\t{}\n",
        files::ops::umask_now(),
        ppid(),
        traced.map_or(0, |e| e.tracer()),
        i[0],
        i[1],
        i[2],
        crate::cred::fsuid(),
        i[3],
        i[4],
        i[5],
        crate::cred::fsgid(),
        files::table_size(),
        crate::cred::group_list(),
        memory_lines(&m, peak_vsize, peak_rss),
        tids().len(),
        crate::tree::queued_signals(),
        crate::limits::rlimit(RLIMIT_SIGPENDING).0,
        crate::caps::status_lines(),
        cpu_mask(cpus, crate::cpusets::machine().count_ones()),
        cpu_list(cpus)
    );
    named(&threads::comm_of(tid), &text)
}

/// `/proc/<pid>/sched` (`proc_sched_show_task`), of what is known here: Windows gives no load
/// averages, switches or migrations of a thread to show.
fn sched_text(tid: u32) -> Vec<u8> {
    let s = threads::entry(u64::from(tid)).map_or_else(Default::default, crate::sys::sched::of);
    let ran = threads::handle(tid).map_or(0, crate::sys::sched::ran) / 10;
    let text = format!(
        " ({tid}, #threads: {})\n{}\n{:<45}:{:>14}.{:06}\n{:<45}:{:>21}\n{:<45}:{:>21}\n",
        tids().len(),
        "-".repeat(67),
        "se.sum_exec_runtime",
        ran / 1000,
        ran % 1000 * 1000,
        "policy",
        s.policy,
        "prio",
        s.priority() + 100,
    );
    [threads::comm_of(tid), text.into_bytes()].concat()
}

/// `tty_nr` and `tpgid`: the controlling terminal of the session and the group in front on it.
fn fill_terminal(f: &mut [String], session: Option<u32>) {
    let (number, group) = match session.and_then(crate::files::pty::of_session) {
        Some((n, group)) => (136 << 8 | n, group.to_string()),
        None => (0, "-1".into()),
    };
    f[6] = number.to_string();
    f[7] = group;
}

/// /proc/self/stat in Linux format (52 fields), of the thread `tid`. Unmodeled fields stay zero.
fn stat(tid: u32) -> Vec<u8> {
    let mut f: Vec<String> = vec!["0".into(); STAT_FIELDS];
    let set = |f: &mut Vec<String>, n: usize, v: String| f[n - 1] = v;
    set(&mut f, 1, tid.to_string());
    set(&mut f, 3, state_and_mask().0[..1].into());
    set(&mut f, 4, ppid().to_string());
    let self_pid = std::process::id();
    set(
        &mut f,
        5,
        crate::tree::group(self_pid).unwrap_or(0).to_string(),
    );
    set(
        &mut f,
        6,
        crate::tree::session(self_pid).unwrap_or(0).to_string(),
    );
    fill_terminal(&mut f, crate::tree::session(self_pid));
    let m = smaps::memory();
    fill_usage(&mut f, times(), m.size, m.resident());
    let (user, kernel, _) = crate::iocount::children(&crate::iocount::own());
    set(&mut f, 16, (user as i64 / USER_HZ_100NS).to_string());
    set(&mut f, 17, (kernel as i64 / USER_HZ_100NS).to_string());
    set(&mut f, 20, tids().len().to_string());
    if let Some(i) = threads::entry(u64::from(tid)) {
        let s = crate::sys::sched::of(i);
        set(&mut f, 18, s.priority().to_string());
        set(&mut f, 19, s.nice.to_string());
        set(&mut f, 40, s.real_time.to_string());
        set(&mut f, 41, s.policy.to_string());
    }
    stat_line(&f, &threads::comm_of(tid))
}

/// The memory of the machine, in bytes.
fn ram_total() -> u64 {
    machine_memory().map_or(0, |m| m.ullTotalPhys)
}

fn machine_memory() -> Option<MEMORYSTATUSEX> {
    let mut m = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: m has the correct dwLength; the call only fills in the structure.
    let ok = unsafe { GlobalMemoryStatusEx(&mut m) };
    (ok != 0).then_some(m)
}

fn meminfo() -> String {
    let Some(m) = machine_memory() else {
        return String::new();
    };
    let kb = |b: u64| b / 1024;
    format!(
        "MemTotal:\t{} kB\nMemFree:\t{} kB\nMemAvailable:\t{} kB\n",
        kb(m.ullTotalPhys),
        kb(m.ullAvailPhys),
        kb(m.ullAvailPhys)
    )
}

/// The numbers of the processors of a mask.
fn processors(mask: u64) -> impl Iterator<Item = u32> {
    (0..u64::BITS).filter(move |i| mask >> i & 1 == 1)
}

/// /sys/devices/system/cpu: the processors the guest does not run on are there, switched off.
fn cpu_folder(rest: &str) -> Option<Entry> {
    let (all, on) = (crate::cpusets::machine(), crate::cpusets::visible());
    let text = match rest.split_once('/').unwrap_or((rest, "")) {
        ("", _) => {
            let files = ["offline", "online", "possible", "present"];
            let mut v: Vec<(String, u8)> =
                files.iter().map(|f| ((*f).to_string(), DT_REG)).collect();
            v.extend(processors(all).map(|i| (format!("cpu{i}"), DT_DIR)));
            return Some(Entry::Dir(v));
        }
        ("online", "") => mask_text(on),
        ("offline", "") => mask_text(all & !on),
        ("possible" | "present", "") => mask_text(all),
        (cpu, file) => {
            let n: u32 = cpu.strip_prefix("cpu")?.parse().ok()?;
            if !processors(all).any(|i| i == n) {
                return None;
            }
            match file {
                "" => return Some(Entry::Dir(vec![("online".into(), DT_REG)])),
                "online" => (on >> n & 1).to_string(),
                _ => return None,
            }
        }
    };
    Some(Entry::File(format!("{text}\n").into_bytes()))
}

/// SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION: times in 100 ns, the kernel's with the idle ones.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcessorTimes {
    idle: i64,
    kernel: i64,
    user: i64,
    dpc: i64,
    interrupt: i64,
    interrupts: u32,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQuerySystemInformation(
        class: i32,
        info: *mut std::ffi::c_void,
        len: u32,
        written: *mut u32,
    ) -> i32;
}

/// /proc/stat: the time of each processor the guest runs on, in ticks of 10 ms.
fn system_stat() -> String {
    const PROCESSOR_TIMES: i32 = 8;
    const TICK: i64 = 100_000;
    let mut times = [ProcessorTimes::default(); 64];
    let size = std::mem::size_of_val(&times) as u32;
    // SAFETY: the array of the size passed. A refusal leaves the times at zero.
    unsafe {
        NtQuerySystemInformation(
            PROCESSOR_TIMES,
            times.as_mut_ptr().cast(),
            size,
            std::ptr::null_mut(),
        )
    };
    let mut total = [0i64; 5];
    let mut each = String::new();
    let line = |name: &str, [user, system, idle, irq, soft]: [i64; 5]| {
        format!("{name} {user} 0 {system} {idle} 0 {irq} {soft} 0 0 0\n")
    };
    for i in processors(crate::cpusets::visible()) {
        let t = &times[i as usize];
        let system = t.kernel - t.idle - t.dpc - t.interrupt;
        let v = [t.user, system.max(0), t.idle, t.interrupt, t.dpc].map(|x| x / TICK);
        for (sum, x) in total.iter_mut().zip(v) {
            *sum += x;
        }
        each.push_str(&line(&format!("cpu{i}"), v));
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    // SAFETY: GetTickCount64 has no preconditions.
    let up = unsafe { GetTickCount64() } / 1000;
    format!(
        "{}{each}intr 0\nctxt 0\nbtime {}\nprocesses {}\nprocs_running 1\nprocs_blocked 0\n",
        line("cpu ", total),
        now.saturating_sub(up),
        crate::tree::pids().len()
    )
}

fn cpuinfo() -> String {
    let mut out = String::new();
    for i in processors(crate::cpusets::visible()) {
        out.push_str(&format!(
            "processor\t: {i}\nmodel name\t: Elfo (x86-64 via loader)\n\n"
        ));
    }
    out
}

fn uptime() -> String {
    // SAFETY: GetTickCount64 has no preconditions.
    let ms = unsafe { GetTickCount64() };
    format!("{}.{:02} 0.00\n", ms / 1000, (ms % 1000) / 10)
}

/// The network tables of /proc/net: interfaces, routes and IPv6 addresses.
fn net(rest: &[&str]) -> Option<Entry> {
    const FILES: [&str; 12] = [
        "dev",
        "if_inet6",
        "ipv6_route",
        "raw",
        "raw6",
        "route",
        "tcp",
        "tcp6",
        "udp",
        "udp6",
        "unix",
        "packet",
    ];
    let [file] = rest else {
        return rest
            .is_empty()
            .then(|| Entry::Dir(FILES.iter().map(|n| ((*n).to_string(), DT_REG)).collect()));
    };
    let interfaces = crate::files::netlink::interfaces();
    let routes = crate::files::netlink::routes();
    let text = match *file {
        "dev" => {
            let mut t = String::from(
                "Inter-|   Receive                                                |  Transmit\n \
                 face |bytes    packets errs drop fifo frame compressed multicast|bytes    \
                 packets errs drop fifo colls carrier compressed\n",
            );
            for i in &interfaces {
                let [rx, received, tx, sent] = crate::files::socket::table::counters(i.index);
                t.push_str(&format!(
                    "{:>6}: {rx:>7} {received:>7}    0    0    0     0          0         0 \
                     {tx:>8} {sent:>7}    0    0    0     0       0          0\n",
                    i.name
                ));
            }
            t
        }
        "route" => {
            let mut t = String::from(
                "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n",
            );
            // The kernel prints the address as the machine reads it from memory.
            let hex = |a: std::net::IpAddr| match a {
                std::net::IpAddr::V4(a) => format!("{:08X}", u32::from_le_bytes(a.octets())),
                std::net::IpAddr::V6(_) => String::new(),
            };
            for r in routes.iter().filter(|r| r.destination.is_ipv4()) {
                let mask = u32::MAX.checked_shl(32 - u32::from(r.prefix)).unwrap_or(0);
                // Up, and through a gateway.
                let flags = if r.gateway.is_unspecified() { 1 } else { 3 };
                t.push_str(&format!(
                    "{}\t{}\t{}\t{flags:04X}\t0\t0\t0\t{:08X}\t0\t0\t0\n",
                    r.interface,
                    hex(r.destination),
                    hex(r.gateway),
                    mask.swap_bytes(),
                ));
            }
            t
        }
        "if_inet6" => {
            let mut t = String::new();
            for i in &interfaces {
                for (a, prefix) in &i.v6 {
                    // Host, link or universe scope; a permanent address.
                    let scope = if i.index == 1 {
                        0x10
                    } else if a.starts_with(&[0xfe, 0x80]) {
                        0x20
                    } else {
                        0
                    };
                    t.push_str(&format!(
                        "{} {:02x} {prefix:02x} {scope:02x} 80 {:>8}\n",
                        hex128(*a),
                        i.index,
                        i.name
                    ));
                }
            }
            t
        }
        "ipv6_route" => {
            let mut t = String::new();
            let six = |a: std::net::IpAddr| match a {
                std::net::IpAddr::V6(a) => hex128(a.octets()),
                std::net::IpAddr::V4(_) => String::new(),
            };
            for r in routes.iter().filter(|r| r.destination.is_ipv6()) {
                let flags = if r.gateway.is_unspecified() { 1 } else { 3 };
                t.push_str(&format!(
                    "{} {:02x} {:032} 00 {} 00000400 00000001 00000000 {flags:08x} {:>8}\n",
                    six(r.destination),
                    r.prefix,
                    0,
                    six(r.gateway),
                    r.interface
                ));
            }
            t
        }
        "tcp" => sockets_table(6, 2),
        "tcp6" => sockets_table(6, 10),
        "udp" => sockets_table(17, 2),
        "udp6" => sockets_table(17, 10),
        "raw" => sockets_table(RAW, 2),
        "raw6" => sockets_table(RAW, 10),
        "unix" => unix_table(),
        "packet" => "sk               RefCnt Type Proto  Iface R Rmem   User   Inode\n".into(),
        _ => return None,
    };
    Some(Entry::File(text.into_bytes()))
}

/// Stands for every raw socket in `sockets_table`.
const RAW: u32 = 0;

/// `/proc/net/tcp` and its relatives.
fn sockets_table(protocol: u32, family: u16) -> String {
    let six = family == 10;
    let remote = if six { "remote_address" } else { "rem_address" };
    let mut t = format!(
        "  sl  local_address {remote}   st tx_queue rx_queue tr tm->when retrnsmt   uid  \
         timeout inode\n"
    );
    // The kernel prints an address as the machine reads it from memory, a word at a time.
    let hex = |a: &[u8; 16]| {
        a.as_chunks::<4>()
            .0
            .iter()
            .take(if six { 4 } else { 1 })
            .map(|w| format!("{:08X}", u32::from_le_bytes(*w)))
            .collect::<String>()
    };
    let mut entries = crate::files::socket::table::entries();
    entries.retain(|e| {
        e.family == family
            && if protocol == RAW {
                e.kind == 3
            } else {
                e.protocol == protocol && e.kind != 3
            }
    });
    for (n, e) in entries.iter().enumerate() {
        t.push_str(&format!(
            "{n:>4}: {}:{:04X} {}:{:04X} {:02X} {:08X}:{:08X} 00:00000000 00000000 {:>5}        \
             0 {} 1 0000000000000000 100 0 0 10 0\n",
            hex(&e.local),
            e.local_port,
            hex(&e.remote),
            e.remote_port,
            e.state,
            e.tx,
            e.rx,
            e.uid,
            e.ino
        ));
    }
    t
}

fn unix_table() -> String {
    let mut t = String::from("Num       RefCount Protocol Flags    Type St Inode Path\n");
    for e in crate::files::socket::table::entries()
        .iter()
        .filter(|e| e.family == 1)
    {
        let listening = e.state == crate::files::socket::table::LISTEN;
        let state = if e.state == crate::files::socket::table::ESTABLISHED {
            3
        } else {
            1
        };
        let flags = if listening { 0x0001_0000 } else { 0 };
        // An abstract name starts with a NUL, shown as `@`.
        let path = String::from_utf8_lossy(&e.path);
        let path = match path.strip_prefix('\0') {
            Some(name) => format!("@{name}"),
            None => path.trim_end_matches('\0').to_string(),
        };
        t.push_str(&format!(
            "0000000000000000: 00000002 00000000 {flags:08X} {:04X} {state:02X} {:>5} {path}\n",
            e.kind, e.ino
        ));
    }
    t
}

fn hex128(a: [u8; 16]) -> String {
    format!("{:032x}", u128::from_be_bytes(a))
}

/// /sys/class/net: one folder per interface, with the files programs read.
fn net_class(rest: &str) -> Option<Entry> {
    let all = crate::files::netlink::interfaces();
    if rest.is_empty() {
        return Some(Entry::Dir(
            all.iter().map(|i| (i.name.clone(), DT_DIR)).collect(),
        ));
    }
    let (name, file) = match rest.split_once('/') {
        Some((n, f)) => (n, Some(f)),
        None => (rest, None),
    };
    let i = all.iter().find(|i| i.name == name)?;
    let Some(file) = file else {
        return Some(Entry::Dir(
            [
                "address",
                "broadcast",
                "flags",
                "ifindex",
                "mtu",
                "operstate",
                "type",
            ]
            .iter()
            .map(|n| ((*n).to_string(), DT_REG))
            .collect(),
        ));
    };
    let mac = i
        .mac
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(":");
    let text = match file {
        "address" => mac,
        "broadcast" => "ff:ff:ff:ff:ff:ff".into(),
        "flags" => format!("{:#x}", i.flags),
        "ifindex" => i.index.to_string(),
        "mtu" => i.mtu.to_string(),
        "operstate" => if i.name == "lo" { "unknown" } else { "up" }.into(),
        "type" => if i.name == "lo" { "772" } else { "1" }.into(),
        _ => return None,
    };
    Some(Entry::File(
        format!(
            "{text}
"
        )
        .into_bytes(),
    ))
}

/// /sys/class/input: the devices of the controllers plugged in, `inputN` and their nodes.
fn input_class(rest: &str) -> Option<Entry> {
    let nodes = crate::input::nodes();
    let dir = |names: &[(&str, u8)]| {
        Some(Entry::Dir(
            names.iter().map(|n| (n.0.to_string(), n.1)).collect(),
        ))
    };
    // The number of the input device a node is of: that of the evdev node before a joydev one.
    let number = |name: &str| {
        let at = nodes.iter().position(|n| n.name() == name)?;
        Some(nodes[..=at].iter().rev().find(|n| !n.joy)?.slot)
    };
    if rest.is_empty() {
        let inputs = nodes.iter().filter(|n| !n.joy);
        return Some(Entry::Dir(
            nodes
                .iter()
                .map(|n| n.name())
                .chain(inputs.map(|n| format!("input{}", n.slot)))
                .map(|n| (n, DT_DIR))
                .collect(),
        ));
    }
    let (name, mut file) = rest.split_once('/').unwrap_or((rest, ""));
    let (node, device) = match name.strip_prefix("input") {
        Some(n) => {
            let slot: u32 = n.parse().ok()?;
            let node = *nodes.iter().find(|n| !n.joy && n.slot == slot)?;
            (node, true)
        }
        None => (*nodes.iter().find(|n| n.name() == name)?, false),
    };
    if !device {
        match file.strip_prefix("device") {
            Some(below) if below.is_empty() || below.starts_with('/') => {
                file = below.trim_start_matches('/');
            }
            _ => {
                let text = match file {
                    "" => {
                        return dir(&[("dev", DT_REG), ("uevent", DT_REG), ("device", DT_DIR)]);
                    }
                    "dev" => format!("13:{}", node.minor()),
                    "uevent" => format!(
                        "MAJOR=13\nMINOR={}\nDEVNAME=input/{}",
                        node.minor(),
                        node.name()
                    ),
                    _ => return None,
                };
                return Some(Entry::File(format!("{text}\n").into_bytes()));
            }
        }
    }
    let number = number(&node.name())?;
    let desc = crate::input::desc(node).ok()?;
    // A bitmap as the kernel prints one: longs in hexadecimal, the highest first.
    let words = |bits: &[u8]| {
        let words: Vec<String> = bits
            .as_chunks::<8>()
            .0
            .iter()
            .map(|w| u64::from_le_bytes(*w))
            .rev()
            .skip_while(|&w| w == 0)
            .map(|w| format!("{w:x}"))
            .collect();
        match words.is_empty() {
            true => "0".to_string(),
            false => words.join(" "),
        }
    };
    let bits = |kind| words(&crate::input::bits(&desc, kind));
    let text = match file {
        "" => {
            return dir(&[
                ("name", DT_REG),
                ("uniq", DT_REG),
                ("phys", DT_REG),
                ("properties", DT_REG),
                ("id", DT_DIR),
                ("capabilities", DT_DIR),
            ]);
        }
        "id" => {
            return dir(&[
                ("bustype", DT_REG),
                ("vendor", DT_REG),
                ("product", DT_REG),
                ("version", DT_REG),
            ]);
        }
        "capabilities" => {
            return dir(&[
                ("ev", DT_REG),
                ("key", DT_REG),
                ("abs", DT_REG),
                ("msc", DT_REG),
                ("ff", DT_REG),
            ]);
        }
        "name" => desc.name.clone(),
        "uniq" => desc.uniq.clone(),
        "phys" => format!("elfo/input{number}"),
        "properties" => words(&u64::from(desc.props).to_le_bytes()),
        "id/bustype" => format!("{:04x}", desc.bus),
        "id/vendor" => format!("{:04x}", desc.vendor),
        "id/product" => format!("{:04x}", desc.product),
        "id/version" => format!("{:04x}", desc.version),
        "capabilities/ev" => bits(0),
        "capabilities/key" => bits(1),
        "capabilities/abs" => bits(3),
        "capabilities/msc" => bits(4),
        "capabilities/ff" => bits(0x15),
        _ => return None,
    };
    Some(Entry::File(format!("{text}\n").into_bytes()))
}

/// /sys/class/leds and /sys/class/power_supply: the lights and batteries of the controllers.
fn controller_class(path: &str) -> Option<Entry> {
    Some(match crate::input::class(path)? {
        crate::input::Class::File(data) => Entry::File(data),
        crate::input::Class::Dir(names) => Entry::Dir(
            names
                .into_iter()
                .map(|(name, dir)| (name, if dir { DT_DIR } else { DT_REG }))
                .collect(),
        ),
    })
}

/// Kernel parameters a container sees, with Docker's values (and what `sysctls` changed).
const SYSCTLS: [(&str, &str); 41] = [
    ("kernel.osrelease", "6.1.0-elfo"),
    ("kernel.ostype", "Linux"),
    ("kernel.version", "#1 elfo"),
    ("kernel.pid_max", "4194304"),
    ("kernel.threads-max", "63704"),
    ("kernel.shmmax", "18446744073692774399"),
    ("kernel.shmall", "18446744073692774399"),
    ("kernel.shmmni", "4096"),
    ("kernel.msgmax", "8192"),
    ("kernel.msgmnb", "16384"),
    ("kernel.msgmni", "32000"),
    ("kernel.sem", "32000	1024000000	500	32000"),
    ("kernel.ngroups_max", "65536"),
    ("kernel.panic", "0"),
    ("kernel.core_pattern", "core"),
    ("kernel.random.entropy_avail", "256"),
    ("kernel.random.poolsize", "256"),
    ("kernel.random.urandom_min_reseed_secs", "60"),
    ("kernel.random.write_wakeup_threshold", "256"),
    ("fs.file-max", "9223372036854775807"),
    ("fs.nr_open", "1073741816"),
    // What `cred` applies: the values of the distributions, which a container shows.
    ("fs.protected_fifos", "1"),
    ("fs.protected_hardlinks", "1"),
    ("fs.protected_regular", "2"),
    ("fs.protected_symlinks", "1"),
    ("fs.mqueue.msg_max", "10"),
    ("fs.pipe-max-size", "1048576"),
    ("fs.inotify.max_queued_events", "16384"),
    ("fs.inotify.max_user_instances", "128"),
    ("kernel.randomize_va_space", "2"),
    ("kernel.yama.ptrace_scope", "1"),
    ("kernel.cap_last_cap", "40"),
    ("vm.overcommit_memory", "0"),
    ("vm.max_map_count", "65530"),
    ("vm.dirty_ratio", "20"),
    ("net.core.somaxconn", "4096"),
    ("net.ipv4.ip_forward", "0"),
    ("net.ipv4.ip_local_port_range", "32768	60999"),
    ("net.ipv4.tcp_syncookies", "1"),
    ("net.ipv4.ip_unprivileged_port_start", "0"),
    ("net.ipv6.conf.all.disable_ipv6", "0"),
];

/// The watches the kernel gives each user: what fits in 1% of the memory, between 8192 and
/// 1048576. One costs a mark and two inodes, 1.3 KiB on x86-64.
fn inotify_watches(ram: u64) -> u64 {
    const COST: u64 = 1368;
    (ram / 100 / COST).clamp(8192, 1 << 20)
}

/// Every parameter with its current value.
pub fn sysctl_table() -> std::collections::BTreeMap<String, String> {
    let l = crate::limits::all();
    let mut t: std::collections::BTreeMap<String, String> = SYSCTLS
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    t.insert("kernel.hostname".into(), crate::sysv::uts(false));
    t.insert("kernel.domainname".into(), crate::sysv::uts(true));
    t.insert(
        "vm.swappiness".into(),
        l.get("swappiness").cloned().unwrap_or_else(|| "60".into()),
    );
    t.insert(
        "fs.inotify.max_user_watches".into(),
        inotify_watches(ram_total()).to_string(),
    );
    t.insert(
        "kernel.threads-max".into(),
        crate::limits::max_threads().to_string(),
    );
    t.insert("kernel.random.boot_id".into(), uuid(boot_seed()));
    let mut fresh = [0u8; 16];
    crate::sys::random(&mut fresh);
    t.insert("kernel.random.uuid".into(), uuid(fresh));
    for item in l.get("sysctls").into_iter().flat_map(|v| v.split(';')) {
        if let Some((k, v)) = item.split_once('=') {
            t.insert(k.to_string(), v.to_string());
        }
    }
    for (k, v) in &l {
        if let Some(name) = k.strip_prefix("sysctl.") {
            t.insert(name.to_string(), v.clone());
        }
    }
    t
}

/// Sixteen bytes written as a random (version 4) UUID.
fn uuid(mut b: [u8; 16]) -> String {
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let h = format!("{:032x}", u128::from_be_bytes(b));
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// The same for every process until Windows starts again: a digest of its boot time.
fn boot_seed() -> [u8; 16] {
    const SYSTEM_TIME_OF_DAY: i32 = 3;
    // SYSTEM_TIMEOFDAY_INFORMATION is 48 bytes and starts with the boot time.
    let mut info = [0u64; 6];
    // SAFETY: the buffer is writable and its size is the one passed.
    unsafe {
        NtQuerySystemInformation(
            SYSTEM_TIME_OF_DAY,
            info.as_mut_ptr().cast(),
            48,
            std::ptr::null_mut(),
        )
    };
    let digest = ring::digest::digest(&ring::digest::SHA256, &info[0].to_le_bytes());
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest.as_ref()[..16]);
    out
}

fn sysctl(path: &[&str]) -> Option<Entry> {
    let table = sysctl_table();
    let prefix = path.join(".");
    if let Some(v) = table.get(&prefix) {
        return Some(Entry::File(
            format!(
                "{v}
"
            )
            .into_bytes(),
        ));
    }
    let mut kids: Vec<(String, u8)> = Vec::new();
    for key in table.keys() {
        let rest = if prefix.is_empty() {
            key.as_str()
        } else if let Some(r) = key.strip_prefix(&format!("{prefix}.")) {
            r
        } else {
            continue;
        };
        let (name, kind) = match rest.split_once('.') {
            Some((n, _)) => (n, DT_DIR),
            None => (rest, DT_REG),
        };
        if !kids.iter().any(|(n, _)| n == name) {
            kids.push((name.to_string(), kind));
        }
    }
    (!kids.is_empty()).then_some(Entry::Dir(kids))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_have_a_digit_for_each_four_processors() {
        assert_eq!(cpu_mask(4, 4), "4");
        assert_eq!(cpu_mask(4, 6), "04");
        assert_eq!(cpu_mask(4, 32), "00000004");
        assert_eq!(cpu_mask(4, 36), "0,00000004");
        assert_eq!(cpu_mask(!3, 64), "ffffffff,fffffffc");
    }

    fn process(name: &str) -> Process {
        Process {
            exe: Default::default(),
            path: "/x".into(),
            argv: vec![name.into()],
            envp: vec!["A=1".into()],
        }
    }

    #[test]
    fn inotify_watches_follow_the_memory() {
        assert_eq!(inotify_watches(1 << 30), 8192);
        assert_eq!(inotify_watches(16 << 30), 125_583);
        assert_eq!(inotify_watches(1 << 40), 1_048_576);
    }

    #[test]
    fn stat_has_52_fields_with_name_in_parentheses() {
        threads::start_name(b"ls");
        let s = String::from_utf8(stat(crate::tree::my())).unwrap();
        let fields: Vec<&str> = s.split_whitespace().collect();
        assert_eq!(fields[0], pid_text());
        assert_eq!(fields[1], "(ls)");
        assert_eq!(fields[2], "R");
        assert_eq!(fields.len(), STAT_FIELDS);
    }

    #[test]
    fn root_lists_self_and_the_pid() {
        let names: Vec<String> = root_entries().into_iter().map(|(n, _)| n).collect();
        assert!(names.contains(&"self".to_string()));
        assert!(names.contains(&pid_text()));
    }

    #[test]
    fn environment_is_nul_separated() {
        let p = process("ls");
        match process_node(&p, &["environ"]) {
            Some(Entry::File(v)) => assert_eq!(v, b"A=1\0"),
            _ => panic!("environ should be a file"),
        }
    }

    #[test]
    fn pid_task_points_to_same_entries() {
        // The status tells of the descriptors: there has to be a table.
        let _one = crate::mm::tests::LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::files::init(".".into(), &["/".to_string()]);
        let p = process("ls");
        let t = pid_text();
        assert!(matches!(
            process_node(&p, &["task", &t, "status"]),
            Some(Entry::File(_))
        ));
        assert!(process_node(&p, &["task", "999999999"]).is_none());
    }
}
