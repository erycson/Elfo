//! Threads do convidado: cada uma é uma thread do Windows, com a base de fs no TEB dela.
//!
//! O código do convidado roda na pilha do convidado; a pilha da thread do Windows fica reservada
//! para o fim dela (e para o `execve`), quando a pilha do convidado já pode ter sido desmontada.
//!
//! O "portão" marca quando uma thread está dentro do loader, podendo segurar travas dele. O fork
//! espera todas as outras saírem antes de clonar o processo; esperas bloqueantes saem do portão.

use crate::sys::errno::{EAGAIN, EINVAL};
use crate::{fsemu, mem, process, signals, trace, tree};
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc;
use windows_sys::Win32::Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, GetThreadContext, SetThreadContext};
use windows_sys::Win32::System::IO::CancelSynchronousIo;
use windows_sys::Win32::System::Memory::{MEM_IMAGE, MEMORY_BASIC_INFORMATION, VirtualQuery};
use windows_sys::Win32::System::Threading::{
    CreateEventW, ExitThread, GetCurrentProcess, GetCurrentThread, GetCurrentThreadId,
    ResumeThread, SetEvent, SuspendThread, TerminateThread,
};

const MAX: usize = 1024;
/// Marca de entrada ocupada por uma thread que ainda está nascendo.
const BEING_BORN: u32 = u32::MAX;

const CLONE_SETTLS: u64 = 0x0008_0000;
const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;
const CLONE_CHILD_SETTID: u64 = 0x0100_0000;
const CONTEXT_FULL: u32 = 0x0010_000B;
const TRAP_FLAG: u32 = 0x100;

/// CONTEXT precisa estar alinhado a 16 (XMM); o tipo do windows-sys não garante.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Records(CONTEXT);

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlRestoreContext(context: *const CONTEXT, registry: *const c_void) -> !;
}

/// Estado de uma thread visível pelas outras. Só atômicos: nada aqui precisa de trava.
pub struct Line {
    /// Id da thread no Windows (0 = entrada livre).
    id: AtomicU32,
    /// tid que o convidado vê (o da líder é o pid dela).
    vtid: AtomicU32,
    leader: AtomicBool,
    event: AtomicUsize,
    handle: AtomicUsize,
    /// Cópia da máscara de sinais, para quem manda um sinal.
    mask: AtomicU64,
    /// Foi desviada no meio do código do convidado para receber um sinal.
    interrupted: AtomicBool,
    /// Dentro do loader, podendo segurar travas.
    inside: AtomicBool,
    /// Numa espera bloqueante, fora do portão.
    waiting: AtomicBool,
}

impl Line {
    const fn new() -> Line {
        Line {
            id: AtomicU32::new(0),
            vtid: AtomicU32::new(0),
            leader: AtomicBool::new(false),
            event: AtomicUsize::new(0),
            handle: AtomicUsize::new(0),
            mask: AtomicU64::new(0),
            interrupted: AtomicBool::new(false),
            inside: AtomicBool::new(false),
            waiting: AtomicBool::new(false),
        }
    }
}

static LINES: [Line; MAX] = [const { Line::new() }; MAX];
/// Threads do convidado vivas.
static ALIVE: AtomicUsize = AtomicUsize::new(1);
static STOPPING: AtomicBool = AtomicBool::new(false);
/// Threads do loader (não do convidado) segurando o portão.
static HOSTS: AtomicUsize = AtomicUsize::new(0);
/// `execve` em andamento: o id da única thread que sobrevive.
static DYING: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static EU: Cell<usize> = const { Cell::new(usize::MAX) };
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    /// rsp da pilha da thread do Windows, para onde se volta ao deixar a do convidado.
    static RSP_HOST: Cell<u64> = const { Cell::new(0) };
    static CLEAR_TID: Cell<u64> = const { Cell::new(0) };
    static ROBUST: Cell<u64> = const { Cell::new(0) };
    static LEAVING: Cell<bool> = const { Cell::new(false) };
    static NAME: Cell<[u8; 16]> = const { Cell::new([0; 16]) };
    /// munmap da própria pilha, adiado até a thread sair dela.
    static DEFERRED: RefCell<Vec<(u64, u64)>> = const { RefCell::new(Vec::new()) };
}

fn my() -> Option<&'static Line> {
    LINES.get(EU.get())
}

fn free_slot() -> Option<usize> {
    (0..MAX).find(|&i| {
        LINES[i]
            .id
            .compare_exchange(0, BEING_BORN, SeqCst, SeqCst)
            .is_ok()
    })
}

fn new_event() -> usize {
    // SAFETY: evento anônimo, de reset automático.
    unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) as usize }
}

/// Preenche a entrada `i` com a thread atual.
fn occupy(i: usize, leader: bool) {
    let l = &LINES[i];
    let mut h: HANDLE = std::ptr::null_mut();
    // SAFETY: duplica o pseudo-handle da própria thread num handle de verdade.
    unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentThread(),
            GetCurrentProcess(),
            &mut h,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        );
    }
    l.handle.store(h as usize, SeqCst);
    l.event.store(new_event(), SeqCst);
    l.leader.store(leader, SeqCst);
    l.vtid
        .store(if leader { 0 } else { tree::new_id() }, SeqCst);
    l.mask.store(0, SeqCst);
    l.interrupted.store(false, SeqCst);
    l.inside.store(false, SeqCst);
    l.waiting.store(false, SeqCst);
    // SAFETY: sem pré-condições.
    l.id.store(unsafe { GetCurrentThreadId() }, SeqCst);
    EU.set(i);
}

fn release_slot(l: &Line) {
    for h in [l.handle.swap(0, SeqCst), l.event.swap(0, SeqCst)] {
        if h != 0 {
            // SAFETY: handles da entrada, que sai de uso.
            unsafe { CloseHandle(h as HANDLE) };
        }
    }
    l.inside.store(false, SeqCst);
    l.id.store(0, SeqCst);
}

/// A thread que carrega o programa é a líder (tid == pid).
pub fn register_main() {
    if EU.get() == usize::MAX
        && let Some(i) = free_slot()
    {
        occupy(i, true);
    }
}

/// Evento que acorda esta thread (sinal, futex).
pub fn event() -> HANDLE {
    my().map_or(std::ptr::null_mut(), |l| l.event.load(SeqCst) as HANDLE)
}

pub fn index() -> usize {
    EU.get()
}

pub fn wake(i: usize) {
    let e = LINES[i].event.load(SeqCst);
    if e != 0 {
        // SAFETY: evento de uma thread viva (um já fechado só faz a chamada falhar).
        unsafe { SetEvent(e as HANDLE) };
    }
}

pub fn wake_all() {
    for (i, l) in LINES.iter().enumerate() {
        if l.id.load(SeqCst) != 0 {
            wake(i);
        }
    }
}

fn pid() -> u32 {
    tree::my()
}

/// tid do Linux: o da líder é o pid.
fn tid_of(l: &Line) -> u32 {
    if l.leader.load(SeqCst) {
        pid()
    } else {
        l.vtid.load(SeqCst)
    }
}

pub fn gettid() -> u32 {
    my().map_or_else(pid, tid_of)
}

pub fn tids() -> Vec<u32> {
    LINES
        .iter()
        .filter(|l| !matches!(l.id.load(SeqCst), 0 | BEING_BORN))
        .map(tid_of)
        .collect()
}

/// Entrada da thread `tid` do convidado.
pub fn find(tid: u32) -> Option<usize> {
    (0..MAX)
        .find(|&i| !matches!(LINES[i].id.load(SeqCst), 0 | BEING_BORN) && tid_of(&LINES[i]) == tid)
}

// Sinais -----------------------------------------------------------------------

pub fn public_mask(m: u64) {
    if let Some(l) = my() {
        l.mask.store(m, SeqCst);
    }
}

pub fn accept(i: usize, bit: u64) -> bool {
    !matches!(LINES[i].id.load(SeqCst), 0 | BEING_BORN) && LINES[i].mask.load(SeqCst) & bit == 0
}

/// Thread que pode receber um sinal do processo: quem manda, se puder; senão a líder; senão
/// qualquer uma.
pub fn choose(bit: u64) -> Option<usize> {
    let self_pid = EU.get();
    if self_pid < MAX && accept(self_pid, bit) {
        return Some(self_pid);
    }
    let leader = (0..MAX).find(|&i| LINES[i].leader.load(SeqCst) && accept(i, bit));
    leader.or_else(|| (0..MAX).find(|&i| accept(i, bit)))
}

/// Endereço dentro de um executável ou DLL (loader ou Windows). Só consulta o kernel: pode ser
/// chamada com outra thread suspensa.
pub fn in_module(address: u64) -> bool {
    // SAFETY: estrutura zerada preenchida por VirtualQuery.
    unsafe {
        let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        VirtualQuery(
            address as *const c_void,
            &mut info,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        ) != 0
            && info.Type == MEM_IMAGE
    }
}

/// Faz a thread `i` notar um sinal: acorda a espera, cancela a E/S bloqueante ou, se está só no
/// código do convidado, a para na próxima instrução (trap flag).
pub fn poke(i: usize) {
    wake(i);
    let l = &LINES[i];
    let h = l.handle.load(SeqCst) as HANDLE;
    if i == EU.get() || h.is_null() {
        return;
    }
    for _ in 0..100 {
        if l.waiting.load(SeqCst) {
            // SAFETY: handle da thread; sem E/S em andamento não faz nada.
            unsafe { CancelSynchronousIo(h) };
            return;
        }
        // Dentro do loader, confere os sinais na saída.
        if l.inside.load(SeqCst) {
            return;
        }
        // SAFETY: handle da própria thread, com acesso total; nada é alocado enquanto ela está
        // suspensa.
        unsafe {
            if SuspendThread(h) == u32::MAX {
                return;
            }
            let mut r: Records = std::mem::zeroed();
            r.0.ContextFlags = CONTEXT_FULL;
            let ready =
                GetThreadContext(h, &mut r.0) != 0 && !l.inside.load(SeqCst) && !in_module(r.0.Rip);
            if ready {
                l.interrupted.store(true, SeqCst);
                r.0.EFlags |= TRAP_FLAG;
                SetThreadContext(h, &r.0);
            }
            ResumeThread(h);
            if ready {
                return;
            }
        }
        std::thread::yield_now();
    }
}

/// A exceção de passo único foi pedida por `poke`?
pub fn take_interruption() -> bool {
    my().is_some_and(|l| l.interrupted.swap(false, SeqCst))
}

/// Como `take_interruption`, sem consumir.
pub fn interrupted() -> bool {
    my().is_some_and(|l| l.interrupted.load(SeqCst))
}

/// O passo único ainda não chegou ao código do convidado: o próximo também é de `poke`.
pub fn new_interrupt() {
    if let Some(l) = my() {
        l.interrupted.store(true, SeqCst);
    }
}

/// Portão para uma thread do loader que vai usar travas: o fork espera por ela.
pub struct Host(());

pub fn port_host() -> Host {
    loop {
        while STOPPING.load(SeqCst) {
            std::thread::yield_now();
        }
        HOSTS.fetch_add(1, SeqCst);
        if !STOPPING.load(SeqCst) {
            return Host(());
        }
        HOSTS.fetch_sub(1, SeqCst);
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        HOSTS.fetch_sub(1, SeqCst);
    }
}

// Portão ---------------------------------------------------------------------

fn close(l: &Line) {
    loop {
        while STOPPING.load(SeqCst) {
            std::thread::yield_now();
        }
        l.inside.store(true, SeqCst);
        if !STOPPING.load(SeqCst) {
            break;
        }
        l.inside.store(false, SeqCst);
    }
    l.waiting.store(false, SeqCst);
}

/// Guarda de "dentro do loader"; pode ser aninhada.
pub struct Inside(());

pub fn enter() -> Inside {
    if DEPTH.get() == 0
        && let Some(l) = my()
    {
        close(l);
    }
    DEPTH.set(DEPTH.get() + 1);
    Inside(())
}

impl Drop for Inside {
    fn drop(&mut self) {
        let p = DEPTH.get().saturating_sub(1);
        DEPTH.set(p);
        if p == 0
            && let Some(l) = my()
        {
            l.inside.store(false, SeqCst);
        }
    }
}

/// Roda uma espera bloqueante fora do portão. `f` não pode usar travas do loader.
pub fn run_blocking<T>(f: impl FnOnce() -> T) -> T {
    let p = DEPTH.replace(0);
    let l = my().filter(|_| p > 0);
    if let Some(l) = l {
        l.waiting.store(true, SeqCst);
        l.inside.store(false, SeqCst);
    }
    let r = f();
    if let Some(l) = l {
        close(l);
    }
    DEPTH.set(p);
    r
}

/// Antes do fork: espera as outras threads saírem do loader e segura quem tentar entrar.
pub fn for_world() {
    while STOPPING
        .compare_exchange(false, true, SeqCst, SeqCst)
        .is_err()
    {
        run_blocking(std::thread::yield_now);
    }
    for (i, l) in LINES.iter().enumerate() {
        while i != EU.get() && l.inside.load(SeqCst) {
            std::thread::yield_now();
        }
    }
    while HOSTS.load(SeqCst) != 0 {
        std::thread::yield_now();
    }
}

pub fn resume_world() {
    STOPPING.store(false, SeqCst);
}

/// No filho do fork só existe a thread que o chamou, e ela vira a líder.
pub fn in_child() {
    for (i, l) in LINES.iter().enumerate() {
        if i != EU.get() && l.id.load(SeqCst) != 0 {
            release_slot(l);
        }
    }
    if let Some(l) = my() {
        // Os handles herdados são os da thread do pai.
        let i = EU.get();
        let inside = l.inside.load(SeqCst);
        release_slot(l);
        l.id.store(BEING_BORN, SeqCst);
        occupy(i, true);
        l.inside.store(inside, SeqCst);
    }
    ALIVE.store(1, SeqCst);
    HOSTS.store(0, SeqCst);
    STOPPING.store(false, SeqCst);
    DYING.store(0, SeqCst);
    CLEAR_TID.set(0);
}

// Criação e fim ---------------------------------------------------------------

pub fn keep_rsp(rsp: u64) {
    if RSP_HOST.get() == 0 {
        RSP_HOST.set(rsp);
    }
}

/// rip e rsp com que um contexto de exceção deve continuar para rodar `f` na pilha do host.
pub fn context_host(f: extern "win64" fn() -> !) -> (u64, u64) {
    // Como na entrada de uma função: rsp ≡ 8 (mod 16), com os 32 bytes de sombra acima.
    let rsp = (RSP_HOST.get() & !15) - 40;
    (f as *const () as u64, rsp)
}

/// Sai da pilha do convidado e roda `f`, sem volta.
pub fn goes_for_host(f: extern "win64" fn() -> !) -> ! {
    let (rip, rsp) = context_host(f);
    // SAFETY: abaixo de RSP_HOST não há nada vivo; `f` não retorna.
    unsafe {
        std::arch::asm!("mov rsp, rdx", "jmp rax", in("rax") rip, in("rdx") rsp,
            options(noreturn))
    }
}

/// clone(CLONE_THREAD): a nova thread continua do mesmo ponto, com os mesmos registradores,
/// rax = 0 e a pilha pedida.
pub fn create(
    ctx: &CONTEXT,
    result_value: u64,
    flags: u64,
    stack: u64,
    ptid: u64,
    ctid: u64,
    tls: u64,
) -> i64 {
    if stack == 0 {
        return -EINVAL;
    }
    let _d = enter();
    let Some(i) = free_slot() else {
        return -EAGAIN;
    };
    let mut r = Box::new(Records(*ctx));
    let new = &mut r.0;
    new.ContextFlags = CONTEXT_FULL;
    new.Rax = 0;
    new.Rsp = stack;
    new.Rip = result_value;
    new.Rcx = result_value;
    new.R11 = u64::from(ctx.EFlags);
    let base = if flags & CLONE_SETTLS != 0 {
        tls
    } else {
        fsemu::base()
    };
    let mask = signals::mask();
    let (warn, was_born) = mpsc::channel();
    ALIVE.fetch_add(1, SeqCst);
    let r = std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(move || {
            let context: Records = *r;
            drop(r);
            occupy(i, false);
            fsemu::set_base(base);
            signals::define_mask(mask);
            let tid = gettid();
            if flags & CLONE_CHILD_CLEARTID != 0 {
                CLEAR_TID.set(ctid);
            }
            for (ask, location) in [(CLONE_PARENT_SETTID, ptid), (CLONE_CHILD_SETTID, ctid)] {
                if flags & ask != 0 && location != 0 {
                    // SAFETY: int do convidado.
                    unsafe { mem::write(location, 4, u64::from(tid)) };
                }
            }
            let _ = warn.send(tid);
            drop(warn);
            let rsp: u64;
            // SAFETY: só lê o rsp.
            unsafe { std::arch::asm!("mov {}, rsp", out(reg) rsp, options(nomem, nostack)) };
            keep_rsp(rsp);
            // SAFETY: contexto copiado da thread que chamou clone, com pilha e rip válidos.
            unsafe { RtlRestoreContext(&context.0, std::ptr::null()) }
        });
    if r.is_err() {
        ALIVE.fetch_sub(1, SeqCst);
        LINES[i].id.store(0, SeqCst);
        return -EAGAIN;
    }
    match run_blocking(|| was_born.recv()) {
        Ok(tid) => i64::from(tid),
        Err(_) => -EAGAIN,
    }
}

/// exit(2): só a thread atual termina; a última leva o processo.
pub fn exit(code: u64) -> i64 {
    if ALIVE.fetch_sub(1, SeqCst) <= 1 {
        process::exit(code);
    }
    LEAVING.set(true);
    0
}

/// A syscall que acabou de rodar encerra esta thread?
pub fn end_now() -> bool {
    LEAVING.get() || dying()
}

/// Outra thread fez `execve`: esta precisa sair.
pub fn dying() -> bool {
    let m = DYING.load(SeqCst);
    // SAFETY: sem pré-condições.
    m != 0 && m != unsafe { GetCurrentThreadId() }
}

/// Fim de uma thread, já na pilha do host.
pub extern "win64" fn end() -> ! {
    {
        let _d = enter();
        let tid = gettid();
        for (addr, len) in DEFERRED.take() {
            crate::mm::munmap(addr, len);
        }
        crate::futex::died(ROBUST.get(), tid);
        let clear = CLEAR_TID.get();
        if clear != 0 && !dying() {
            // SAFETY: int do convidado registrado com CLONE_CHILD_CLEARTID ou set_tid_address.
            unsafe { mem::write(clear, 4, 0) };
            crate::futex::wake(clear, 1);
        }
    }
    if let Some(l) = my() {
        EU.set(usize::MAX);
        release_slot(l);
    }
    // SAFETY: termina só esta thread; não há nada nesta pilha a desfazer.
    unsafe { ExitThread(0) }
}

/// A thread está em código do convidado ou numa espera: pode ser terminada sem levar trava junto.
fn can_finish(l: &Line, h: HANDLE) -> bool {
    if l.inside.load(SeqCst) {
        return false;
    }
    if l.waiting.load(SeqCst) {
        return true;
    }
    // SAFETY: CONTEXT zerado com as flags pedidas; a thread está suspensa.
    let mut r: Records = unsafe { std::mem::zeroed() };
    let c = &mut r.0;
    c.ContextFlags = CONTEXT_FULL;
    // SAFETY: handle de thread com acesso total.
    if unsafe { GetThreadContext(h, c) } == 0 {
        return false;
    }
    !in_module(c.Rip)
}

/// execve numa thread: as outras morrem, e quem chamou vira a líder.
pub fn end_other() {
    let self_pid = EU.get();
    // SAFETY: sem pré-condições.
    DYING.store(unsafe { GetCurrentThreadId() }, SeqCst);
    let mut turns = 0u32;
    loop {
        let mut remain = false;
        for (i, l) in LINES.iter().enumerate() {
            if i == self_pid || l.id.load(SeqCst) == 0 {
                continue;
            }
            remain = true;
            wake(i);
            let h = l.handle.load(SeqCst) as HANDLE;
            // Primeiro dá tempo de sair sozinha, na volta de uma syscall.
            if turns < 20 || h.is_null() || l.inside.load(SeqCst) {
                continue;
            }
            // SAFETY: handle da própria thread, guardado na entrada.
            unsafe {
                if SuspendThread(h) == u32::MAX {
                    continue;
                }
                if can_finish(l, h) {
                    TerminateThread(h, 0);
                    release_slot(l);
                } else {
                    ResumeThread(h);
                }
            }
        }
        if !remain {
            break;
        }
        turns += 1;
        run_blocking(|| std::thread::sleep(std::time::Duration::from_millis(1)));
    }
    DYING.store(0, SeqCst);
    ALIVE.store(1, SeqCst);
    if let Some(l) = my() {
        l.leader.store(true, SeqCst);
    }
    CLEAR_TID.set(0);
    ROBUST.set(0);
    trace!("execve: restou uma thread");
}

pub fn set_tid_address(addr: u64) -> i64 {
    CLEAR_TID.set(addr);
    i64::from(gettid())
}

pub fn set_robust_list(head: u64, size: u64) -> i64 {
    if size != 24 {
        return -EINVAL;
    }
    ROBUST.set(head);
    0
}

pub fn define_name(name: &str) {
    let mut n = [0u8; 16];
    let k = name.len().min(15);
    n[..k].copy_from_slice(&name.as_bytes()[..k]);
    NAME.set(n);
}

pub fn name() -> [u8; 16] {
    NAME.get()
}

/// munmap que pode alcançar a pilha em uso (musl desmonta a própria pilha antes de sair).
pub fn munmap(addr: u64, len: u64) -> i64 {
    let mark = 0u8;
    let here = std::ptr::from_ref(&mark) as u64;
    if here >= addr && here < addr.saturating_add(len) && ALIVE.load(SeqCst) > 1 {
        DEFERRED.with_borrow_mut(|a| a.push((addr, len)));
        return 0;
    }
    crate::mm::munmap(addr, len)
}
