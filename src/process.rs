//! Processos do convidado: fork/vfork/clone são o clone nativo do NT (`RtlCloneUserProcess`),
//! que copia o espaço de endereços inteiro em cópia-na-escrita. As views compartilhadas continuam
//! compartilhadas, e os handles (descritores, pipes) são herdados.

use crate::files::locks;
use crate::fsemu;
use crate::signals::Info;
use crate::sys::errno::{ECHILD, EFAULT, EINVAL, ENOMEM, ENOSYS, EPERM, ERESTART};
use crate::{futex, mem, signals, threads, trace, tree};
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use windows_sys::Wdk::System::Threading::NtQueryInformationProcess;
use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, FILETIME, GENERIC_READ, GENERIC_WRITE,
    HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Console::{
    AttachConsole, FreeConsole, GetConsoleMode, GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE,
    STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
};
use windows_sys::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows_sys::Win32::System::Threading::{
    ExitProcess, GetCurrentProcess, GetExitCodeProcess, GetProcessTimes, INFINITE, OpenProcess,
    PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE, TerminateProcess, TlsAlloc,
    WaitForMultipleObjects, WaitForSingleObject,
};

const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
const CLONE_SETTLS: u64 = 0x0008_0000;
const CLONE_THREAD: u64 = 0x0001_0000;
const CLONE_CHILD_SETTID: u64 = 0x0100_0000;

const WNOHANG: u64 = 1;
const WUNTRACED: u64 = 2;
const WCONTINUED: u64 = 8;
const WEXITED: u64 = 4;
const WNOWAIT: u64 = 0x0100_0000;
const P_ALL: u64 = 0;
const P_PID: u64 = 1;
const P_PGID: u64 = 2;
const CLD_EXITED: u32 = 1;
const CLD_KILLED: u32 = 2;
const CLD_STOPPED: u32 = 5;
const CLD_CONTINUED: u32 = 6;

/// Marca, no código de saída do Windows, a morte por sinal (o número fica no byte baixo).
const BY_SIGNAL: u32 = 0xE1F0_0000;
const STATUS_PROCESS_CLONED: i32 = 0x129;
const INHERIT_HANDLES: u32 = 2;
const PROCESS_HANDLE_INFORMATION: i32 = 51;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;

#[repr(C)]
struct InfoClone {
    len: u32,
    process: HANDLE,
    thread: HANDLE,
    pid: usize,
    tid: usize,
    image: [u8; 128],
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlCloneUserProcess(
        flags: u32,
        process_sd: *const c_void,
        thread_sd: *const c_void,
        port_debug: HANDLE,
        info: *mut InfoClone,
    ) -> i32;
}

struct Child {
    pid: u32,
    process: usize,
}

static CHILDREN: Mutex<Vec<Child>> = Mutex::new(Vec::new());
/// Este processo nasceu de um fork. Ele não está registrado no CSRSS, então sai pelo NT.
static CLONED: AtomicBool = AtomicBool::new(false);

fn children() -> std::sync::MutexGuard<'static, Vec<Child>> {
    CHILDREN.lock().expect("mutex de filhos envenenado")
}

/// Deslocamento no TEB da pilha pedida pelo clone: o trampolim troca o rsp quando não é zero.
pub fn teb_stack_new() -> u32 {
    static SLOT: OnceLock<u32> = OnceLock::new();
    *SLOT.get_or_init(|| {
        // SAFETY: sem pré-condições.
        let i = unsafe { TlsAlloc() };
        assert!(i < 64, "sem slot de TLS no TEB");
        // TEB64.TlsSlots
        0x1480 + 8 * i
    })
}

/// Lê e zera a pilha pedida pelo clone (usado pelo caminho do VEH).
pub fn take_stack_new() -> u64 {
    let off = u64::from(teb_stack_new());
    let v: u64;
    // SAFETY: o slot de TLS é do loader.
    unsafe {
        std::arch::asm!(
            "xor {v:e}, {v:e}",
            "xchg {v}, qword ptr gs:[{o}]",
            v = out(reg) v,
            o = in(reg) off,
            options(nostack),
        );
    }
    v
}

fn ask_stack(sp: u64) {
    let off = u64::from(teb_stack_new());
    // SAFETY: o slot de TLS é do loader.
    unsafe {
        std::arch::asm!("mov qword ptr gs:[{o}], {v}", o = in(reg) off, v = in(reg) sp,
            options(nostack, preserves_flags));
    }
}

/// fork, vfork e clone sem CLONE_THREAD. `stack` != 0 é o rsp do filho.
pub fn clone(flags: u64, stack: u64, ptid: u64, ctid: u64, tls: u64) -> i64 {
    clone_process(flags, stack, ptid, ctid, tls, None)
}

/// Fork que o convidado não vê (HEALTHCHECK): sem SIGCHLD, fora de `wait4`. Devolve 0 no filho,
/// que continua nesta thread, e o pid no pai, com o handle do filho em `h` (de quem chama).
pub fn clone_hidden(h: &mut HANDLE) -> i64 {
    clone_process(17, 0, 0, 0, 0, Some(h))
}

/// O processo terminou com saída 0 (e não por sinal)?
pub fn exited_ok(code: u32) -> bool {
    decode(code) == (0, 0)
}

/// The exit status as a shell shows it: the code, or 128 + signal.
pub fn guest_exit_code(code: u32) -> i32 {
    match decode(code) {
        (0, c) => c as i32,
        (s, _) => 128 + s as i32,
    }
}

fn clone_process(
    flags: u64,
    stack: u64,
    ptid: u64,
    ctid: u64,
    tls: u64,
    hidden: Option<&mut HANDLE>,
) -> i64 {
    if flags & CLONE_THREAD != 0 {
        return -ENOSYS;
    }
    // O filho só tem esta thread: nenhuma outra pode estar segurando uma trava do loader.
    threads::for_world();
    // No AppContainer o filho precisa do canal próprio com o broker de arquivos.
    let channel = crate::hostfs::child_channel();
    // O filho veria o arquivo sem o que o cache de volume ainda não gravou.
    crate::files::overlay::everything_now();
    crate::files::cache::turn_off_global("fork");
    // Zera o slot antes: o filho herda o TEB como está.
    take_stack_new();
    let base_fs = fsemu::base();
    let console = Console::current();
    // A trava do temp FS cobre o clone e o registro do filho (a memória é criada antes dele).
    let temp_fs = crate::ram::common::lock();
    inherit_handles();
    let parent = std::process::id();
    let slot = tree::reserve();
    let locked = crate::files::has_locks()
        .then(locks::Warning::new)
        .flatten();

    let mut info = InfoClone {
        len: size_of::<InfoClone>() as u32,
        process: ptr::null_mut(),
        thread: ptr::null_mut(),
        pid: 0,
        tid: 0,
        image: [0; 128],
    };
    // SAFETY: `info` tem o layout de RTL_USER_PROCESS_INFORMATION.
    let st = unsafe {
        RtlCloneUserProcess(
            INHERIT_HANDLES,
            ptr::null(),
            ptr::null(),
            ptr::null_mut(),
            &mut info,
        )
    };
    if st == STATUS_PROCESS_CLONED {
        CLONED.store(true, Ordering::Relaxed);
        crate::hostfs::in_child(channel);
        fsemu::set_base(if flags & CLONE_SETTLS != 0 {
            tls
        } else {
            base_fs
        });
        console.reattach(parent);
        if let Some(v) = slot {
            tree::was_born(v, std::process::id(), parent);
        }
        // A trava é do pai: aqui não há o que soltar.
        std::mem::forget(temp_fs);
        threads::in_child();
        crate::neighbors::in_child();
        futex::in_child();
        crate::files::in_child();
        crate::sysv::in_child();
        locks::in_child();
        if let Some(warning) = locked {
            crate::files::inherit_locks();
            warning.warn();
        }
        signals::in_child();
        // Por último: recolhe os sinais que o pai já mandou, que a limpeza acima apagaria.
        if let Some(v) = slot {
            tree::in_child(v);
        }
        // Os filhos do pai são irmãos deste processo, não filhos.
        for f in children().drain(..) {
            // SAFETY: cópia herdada do handle, só deste processo.
            unsafe { CloseHandle(f.process as HANDLE) };
        }
        if hidden.is_some() {
            return 0;
        }
        if flags & CLONE_CHILD_SETTID != 0 && ctid != 0 {
            // SAFETY: int do convidado.
            unsafe { mem::write(ctid, 4, u64::from(tree::my())) };
        }
        ask_stack(stack);
        return 0;
    }
    if st >= 0 {
        // Já na árvore antes de soltar o temp FS: o que for criado a partir daqui chega a ele.
        if let Some(v) = slot {
            tree::was_born(v, info.pid as u32, parent);
        }
        crate::ram::to_child(info.pid as u32);
        crate::files::scm_rights::to_child(info.pid as u32);
        crate::files::fifo::to_child(info.pid as u32);
        crate::files::inotify::to_child(info.pid as u32);
        crate::sysv::to_child(info.pid as u32);
    }
    drop(temp_fs);
    threads::resume_world();
    crate::hostfs::release_child_channel(channel);
    if st < 0 {
        trace!("RtlCloneUserProcess falhou: {st:#x}");
        if let Some(v) = slot {
            tree::give_up(v);
        }
        return -ENOMEM;
    }
    // Antes de o convidado voltar a rodar aqui: o filho precisa ter assumido as travas herdadas.
    if let Some(warning) = locked {
        warning.wait(info.process);
    }
    // SAFETY: handles devolvidos ao pai.
    unsafe { CloseHandle(info.thread) };
    if let Some(h) = hidden {
        *h = info.process;
        return info.pid as i64;
    }
    let child_virtual = match tree::virt(info.pid as u32) {
        0 => info.pid as u32,
        v => v,
    };
    watch(info.process, info.pid as u32);
    children().push(Child {
        pid: info.pid as u32,
        process: info.process as usize,
    });
    if flags & CLONE_PARENT_SETTID != 0 && ptid != 0 {
        // SAFETY: int do convidado.
        unsafe { mem::write(ptid, 4, u64::from(child_virtual)) };
    }
    i64::from(child_virtual)
}

/// Gera o SIGCHLD quando o filho terminar.
fn watch(process: HANDLE, pid: u32) {
    let mut copy: HANDLE = ptr::null_mut();
    // SAFETY: duplica o handle para a thread ter o seu, independente de quem colhe o filho.
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            process,
            GetCurrentProcess(),
            &mut copy,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if ok == 0 {
        return;
    }
    let h = copy as usize;
    let r = std::thread::Builder::new()
        .stack_size(64 << 10)
        .spawn(move || {
            // SAFETY: handle exclusivo desta thread.
            let mut code = 0;
            unsafe {
                WaitForSingleObject(h as HANDLE, INFINITE);
                GetExitCodeProcess(h as HANDLE, &mut code);
                CloseHandle(h as HANDLE);
            }
            let (signal, output) = decode(code);
            let (como, value) = if signal != 0 {
                (CLD_KILLED, signal)
            } else {
                (CLD_EXITED, output)
            };
            let mut info = Info::new(signals::SIGCHLD, como as i32, pid);
            info.value = u64::from(value);
            let _p = threads::port_host();
            tree::receive();
            crate::ram::scan();
            if signals::collect_alone() {
                collect_finished();
                threads::wake_all();
            }
            signals::send(info);
        });
    if r.is_err() {
        trace!("sem thread para vigiar o filho: nao havera SIGCHLD");
    }
}

/// Tira da lista, sem contar a ninguém, os filhos que já terminaram.
fn collect_finished() {
    children().retain(|f| {
        let h = f.process as HANDLE;
        // SAFETY: handle de processo da lista; fechado uma vez, ao sair dela.
        let left = unsafe { WaitForSingleObject(h, 0) } == WAIT_OBJECT_0;
        if left {
            unsafe { CloseHandle(h) };
        }
        !left
    });
}

/// `pid` é um filho ainda não colhido?
pub fn is_child(pid: u32) -> bool {
    children().iter().any(|f| f.pid == pid)
}

/// Este processo faz parte de uma árvore de fork (pode dividir memória com outro).
pub fn has_relatives() -> bool {
    CLONED.load(Ordering::Relaxed) || !children().is_empty()
}

/// O clone herda só os handles herdáveis: o fork do Linux herda todos.
fn inherit_handles() {
    let mut buf = vec![0u64; 1024];
    loop {
        let mut used = 0;
        // SAFETY: buffer gravável do tamanho informado; -1 é o próprio processo.
        let st = unsafe {
            NtQueryInformationProcess(
                GetCurrentProcess(),
                PROCESS_HANDLE_INFORMATION,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
                &mut used,
            )
        };
        if st == STATUS_INFO_LENGTH_MISMATCH {
            let n = (used as usize / 8 + 512).max(buf.len() * 2);
            buf.resize(n, 0);
            continue;
        }
        if st < 0 {
            trace!("lista de handles indisponivel: {st:#x}");
            return;
        }
        break;
    }
    // Cabeçalho de 2 palavras; cada entrada tem 40 bytes e começa pelo handle.
    for i in 0..buf[0] as usize {
        let h = buf[2 + 5 * i] as usize as HANDLE;
        // SAFETY: handle do próprio processo; falha sem efeito nos que não aceitam a flag.
        unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
    }
}

const DEFAULTS: [STD_HANDLE; 3] = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];

/// Quais dos handles padrão são o console. O clone não está ligado ao console e precisa se
/// reanexar a ele.
struct Console {
    handles: [HANDLE; 3],
    console: [bool; 3],
}

impl Console {
    fn current() -> Console {
        // SAFETY: sem pré-condições.
        let handles = DEFAULTS.map(|id| unsafe { GetStdHandle(id) });
        let console = handles.map(|h| {
            let mut mode = 0;
            // SAFETY: handle qualquer; falha se não for console.
            unsafe { GetConsoleMode(h, &mut mode) != 0 }
        });
        Console { handles, console }
    }

    fn reattach(&self, parent: u32) {
        if !self.console.contains(&true) {
            return;
        }
        // SAFETY: troca o console do próprio processo.
        unsafe {
            FreeConsole();
            if AttachConsole(parent) == 0 {
                return;
            }
        }
        for (i, id) in DEFAULTS.into_iter().enumerate() {
            let h = if self.console[i] {
                let name: Vec<u16> = if i == 0 { "CONIN$\0" } else { "CONOUT$\0" }
                    .encode_utf16()
                    .collect();
                // SAFETY: nome terminado em NUL.
                unsafe {
                    CreateFileW(
                        name.as_ptr(),
                        GENERIC_READ | GENERIC_WRITE,
                        FILE_SHARE_READ | FILE_SHARE_WRITE,
                        ptr::null(),
                        OPEN_EXISTING,
                        0,
                        ptr::null_mut(),
                    )
                }
            } else {
                // AttachConsole troca os handles padrão; os redirecionados voltam.
                self.handles[i]
            };
            // SAFETY: handle válido ou nulo.
            unsafe { SetStdHandle(id, h) };
        }
    }
}

/// Encerra o processo com o código de saída do Windows já montado.
fn end(code: u32) -> ! {
    crate::status::unregister();
    tree::left();
    crate::files::close_sockets();
    crate::files::overlay::everything();
    crate::files::cache::on_exit();
    crate::sysv::end();
    // Mapeamentos compartilhados com escrita precisam voltar para o arquivo antes de sair.
    crate::mm::flush_shared();
    // `build` de um Dockerfile: o que o RUN deixou na RAM vira a camada seguinte.
    if !CLONED.load(Ordering::Relaxed)
        && let Some(p) = std::env::var_os("ELFO_DUMP")
    {
        let layer = crate::image::layer_of(&crate::files::dump());
        if let Err(e) = std::fs::write(&p, layer) {
            eprintln!("[loader] ELFO_DUMP: {e}");
        }
    }
    // SAFETY: encerra o processo inteiro; não há estado a preservar.
    unsafe {
        if CLONED.load(Ordering::Relaxed) {
            TerminateProcess(GetCurrentProcess(), code);
        }
        ExitProcess(code)
    }
}

/// exit / exit_group.
pub fn exit(code: u64) -> ! {
    end(code as u32 & 0xff)
}

/// Morte por sinal. O processo raiz sai com 128+sinal, como um shell mostraria.
pub fn die_by_signal(signal: u32) -> ! {
    // SIGKILL não deixa o processo arrumar nada: o cache de volume fica para a recuperação, e o
    // arquivo novo que ainda só estava na RAM se perde.
    if signal == crate::signals::SIGKILL {
        crate::files::overlay::abandon();
        crate::files::cache::abandon();
    }
    if CLONED.load(Ordering::Relaxed) {
        end(BY_SIGNAL | signal)
    }
    end(128 + signal)
}

/// Código de saída do Windows para um processo morto de fora pelo sinal.
pub fn code_by_signal(signal: u32, root: bool) -> u32 {
    if root {
        128 + signal
    } else {
        BY_SIGNAL | signal
    }
}

/// Estado no formato do wait: (sinal ou 0, código de saída).
fn decode(code: u32) -> (u32, u32) {
    if code & 0xFFFF_FF00 == BY_SIGNAL {
        return (code & 0x7f, 0);
    }
    match code {
        0xC000_013A => (2, 0),  // Ctrl+C: SIGINT
        0xC000_001D => (4, 0),  // instrução ilegal: SIGILL
        0x8000_0003 => (5, 0),  // breakpoint: SIGTRAP
        0xC000_0409 => (6, 0),  // abort: SIGABRT
        0xC000_0094 => (8, 0),  // divisão por zero: SIGFPE
        0xC000_0005 => (11, 0), // violação de acesso: SIGSEGV
        c if c >= 0xC000_0000 => (9, 0),
        c => (0, c & 0xff),
    }
}

/// O que o wait pode contar.
struct Wants {
    finished: bool,
    stopped: bool,
    continued: bool,
    nohang: bool,
    /// Tira o que contou (o zumbi deixa de existir).
    collect: bool,
}

/// Filho que `serve` aceita e mudou de estado. `None` com WNOHANG.
fn wait(serve: impl Fn(u32) -> bool, q: Wants) -> Result<Option<Collected>, i64> {
    loop {
        if signals::collect_alone() {
            collect_finished();
        }
        let handles: Vec<HANDLE> = {
            let mut list = children();
            let candidates: Vec<usize> = (0..list.len()).filter(|&i| serve(list[i].pid)).collect();
            if candidates.is_empty() {
                return Err(-ECHILD);
            }
            for &i in &candidates {
                let h = list[i].process as HANDLE;
                let pid = list[i].pid;
                // SAFETY: handle de processo da lista.
                if q.finished && unsafe { WaitForSingleObject(h, 0) } == WAIT_OBJECT_0 {
                    tree::receive();
                    let collected = collect(pid, h);
                    if q.collect {
                        list.remove(i);
                        // SAFETY: ninguém mais usa o handle.
                        unsafe { CloseHandle(h) };
                    }
                    return Ok(Some(collected));
                }
                if let Some(stopped) = tree::change(pid, q.stopped, q.continued, q.collect) {
                    return Ok(Some(Collected {
                        pid,
                        state: match stopped {
                            Some(s) => State::Stopped(s),
                            None => State::Continued,
                        },
                        times: (0, 0),
                    }));
                }
            }
            candidates
                .iter()
                .map(|&i| list[i].process as HANDLE)
                .collect()
        };
        if q.nohang {
            return Ok(None);
        }
        if threads::dying() || signals::delivery() {
            return Err(-ERESTART);
        }
        let n = handles.len().min(63);
        // Com mais filhos não cabe numa espera só: volta a olhar todos de tempo em tempo.
        // Paradas não sinalizam o handle; o SIGCHLD acorda o evento, com uma folga de garantia.
        let ms = if handles.len() > n {
            10
        } else if q.stopped || q.continued {
            50
        } else {
            INFINITE
        };
        // O evento da thread acorda a espera quando chega um sinal.
        let mut targets = handles[..n].to_vec();
        targets.push(threads::event());
        // SAFETY: handles válidos.
        threads::run_blocking(|| unsafe {
            WaitForMultipleObjects(targets.len() as u32, targets.as_ptr(), 0, ms)
        });
    }
}

#[derive(Clone, Copy)]
enum State {
    Left(u32),
    Dead(u32),
    Stopped(u32),
    Continued,
}

struct Collected {
    pid: u32,
    state: State,
    /// (usuário, sistema) em unidades de 100 ns.
    times: (u64, u64),
}

fn collect(pid: u32, h: HANDLE) -> Collected {
    let mut raw = 0;
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut c, mut s, mut k, mut u) = (zero, zero, zero, zero);
    // SAFETY: handle de processo terminado e ponteiros de saída válidos.
    unsafe {
        GetExitCodeProcess(h, &mut raw);
        GetProcessTimes(h, &mut c, &mut s, &mut k, &mut u);
    }
    let t = |f: FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
    let (signal, code) = decode(raw);
    Collected {
        pid,
        state: if signal != 0 {
            State::Dead(signal)
        } else {
            State::Left(code)
        },
        times: (t(u), t(k)),
    }
}

/// struct rusage: só os dois tempos de CPU são conhecidos.
fn write_rusage(end: u64, times: (u64, u64)) {
    if end == 0 {
        return;
    }
    // SAFETY: struct rusage de 144 bytes do convidado.
    let b = unsafe { mem::slice_mut(end, 144) };
    b.fill(0);
    for (i, t) in [times.0, times.1].into_iter().enumerate() {
        b[16 * i..16 * i + 8].copy_from_slice(&(t / 10_000_000).to_le_bytes());
        b[16 * i + 8..16 * i + 16].copy_from_slice(&(t % 10_000_000 / 10).to_le_bytes());
    }
}

/// wait4(pid, status, options, rusage).
pub fn wait4(pid: u64, status: u64, options: u64, rusage: u64) -> i64 {
    let target = pid as i32;
    let self_pid = std::process::id();
    let serve = |p: u32| match target {
        -1 => true,
        a if a > 0 => tree::virt(p) == a as u32,
        // 0 é o próprio grupo; < -1, o grupo -pid. Sem registro (já morto) vale.
        a => {
            let g = if a == 0 {
                tree::group(self_pid)
            } else {
                Some(a.unsigned_abs())
            };
            tree::group(p).is_none_or(|x| Some(x) == g)
        }
    };
    let wants = Wants {
        finished: true,
        stopped: options & WUNTRACED != 0,
        continued: options & WCONTINUED != 0,
        nohang: options & WNOHANG != 0,
        collect: true,
    };
    match wait(serve, wants) {
        Ok(Some(c)) => {
            if status != 0 {
                let v = match c.state {
                    State::Left(code) => code << 8,
                    State::Dead(signal) => signal,
                    State::Stopped(signal) => signal << 8 | 0x7f,
                    State::Continued => 0xffff,
                };
                // SAFETY: int do convidado.
                unsafe { mem::write(status, 4, u64::from(v)) };
            }
            write_rusage(rusage, c.times);
            i64::from(tree::virt(c.pid))
        }
        Ok(None) => 0,
        Err(e) => e,
    }
}

/// waitid(idtype, id, siginfo, options, rusage).
/// process_vm_readv/writev entre os vetores de `local` (neste processo) e `remote` (em `pid`).
pub fn copy_memory(pid: u32, local: &[(u64, usize)], remote: &[(u64, usize)], write: bool) -> i64 {
    // SAFETY: pid conferido por quem chama; o handle é fechado no fim.
    let h = unsafe {
        OpenProcess(
            PROCESS_VM_READ | PROCESS_VM_WRITE | PROCESS_VM_OPERATION,
            0,
            pid,
        )
    };
    if h.is_null() {
        return -EPERM;
    }
    let (mut i, mut j, mut a, mut b, mut total) = (0, 0, 0usize, 0usize, 0usize);
    let mut buf = vec![0u8; 64 << 10];
    let self_pid = unsafe { GetCurrentProcess() };
    let mut failed = false;
    while i < local.len() && j < remote.len() {
        let n = (local[i].1 - a).min(remote[j].1 - b).min(buf.len());
        let (l, r) = (local[i].0 + a as u64, remote[j].0 + b as u64);
        let ((from, from_h), (para, para_h)) = if write {
            ((l, self_pid), (r, h))
        } else {
            ((r, h), (l, self_pid))
        };
        let mut done = 0;
        // SAFETY: o Windows confere os dois endereços; `buf` tem `n` bytes.
        let ok = n == 0
            || unsafe {
                ReadProcessMemory(from_h, from as _, buf.as_mut_ptr().cast(), n, &mut done) != 0
                    && WriteProcessMemory(para_h, para as _, buf.as_ptr().cast(), n, &mut done) != 0
            };
        if !ok {
            failed = true;
            break;
        }
        total += n;
        a += n;
        b += n;
        if a == local[i].1 {
            (i, a) = (i + 1, 0);
        }
        if b == remote[j].1 {
            (j, b) = (j + 1, 0);
        }
    }
    // SAFETY: handle aberto acima.
    unsafe { CloseHandle(h) };
    if failed && total == 0 {
        -EFAULT
    } else {
        total as i64
    }
}

pub fn waitid(kind: u64, id: u64, info: u64, options: u64, rusage: u64) -> i64 {
    // No waitid o 2 é WSTOPPED.
    if options & (WEXITED | WUNTRACED | WCONTINUED) == 0 || !matches!(kind, P_ALL | P_PID | P_PGID)
    {
        return -EINVAL;
    }
    if info == 0 {
        return -EFAULT;
    }
    let serve = |p: u32| match kind {
        P_PID => tree::virt(p) == id as u32,
        P_PGID => tree::group(p).is_none_or(|g| g == id as u32),
        _ => true,
    };
    let wants = Wants {
        finished: options & WEXITED != 0,
        stopped: options & WUNTRACED != 0,
        continued: options & WCONTINUED != 0,
        nohang: options & WNOHANG != 0,
        collect: options & WNOWAIT == 0,
    };
    let r = wait(serve, wants);
    // SAFETY: siginfo_t de 128 bytes do convidado.
    let b = unsafe { mem::slice_mut(info, 128) };
    match r {
        Ok(c) => {
            b.fill(0);
            if let Some(c) = c {
                let (como, value) = match c.state {
                    State::Left(code) => (CLD_EXITED, code),
                    State::Dead(signal) => (CLD_KILLED, signal),
                    State::Stopped(signal) => (CLD_STOPPED, signal),
                    State::Continued => (CLD_CONTINUED, signals::SIGCONT),
                };
                let mut si = Info::new(signals::SIGCHLD, como as i32, c.pid);
                si.value = u64::from(value);
                b.copy_from_slice(&si.bytes());
                write_rusage(rusage, c.times);
            }
            0
        }
        Err(e) => e,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_code_becomes_signal_or_exit() {
        assert_eq!(decode(3), (0, 3));
        assert_eq!(decode(0x103), (0, 3));
        assert_eq!(decode(BY_SIGNAL | 13), (13, 0));
        assert_eq!(decode(0xC000_0005), (11, 0));
    }
}
