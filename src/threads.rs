//! Threads do convidado: cada uma é uma thread do Windows, com a base de fs no TEB dela.
//!
//! O código do convidado roda na pilha do convidado; a pilha da thread do Windows fica reservada
//! para o fim dela (e para o `execve`), quando a pilha do convidado já pode ter sido desmontada.
//!
//! O "portão" marca quando uma thread está dentro do loader, podendo segurar travas dele. O fork
//! espera todas as outras saírem antes de clonar o processo; esperas bloqueantes saem do portão.

use crate::sys::errno::{EAGAIN, EINVAL};
use crate::{arvore, fsemu, mem, processo, sinais, trace};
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
const NASCENDO: u32 = u32::MAX;

const CLONE_SETTLS: u64 = 0x0008_0000;
const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;
const CLONE_CHILD_SETTID: u64 = 0x0100_0000;
const CONTEXT_COMPLETO: u32 = 0x0010_000B;
const TRAP_FLAG: u32 = 0x100;

/// CONTEXT precisa estar alinhado a 16 (XMM); o tipo do windows-sys não garante.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Registros(CONTEXT);

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlRestoreContext(contexto: *const CONTEXT, registro: *const c_void) -> !;
}

/// Estado de uma thread visível pelas outras. Só atômicos: nada aqui precisa de trava.
pub struct Linha {
    /// Id da thread no Windows (0 = entrada livre).
    id: AtomicU32,
    /// tid que o convidado vê (o da líder é o pid dela).
    vtid: AtomicU32,
    lider: AtomicBool,
    evento: AtomicUsize,
    handle: AtomicUsize,
    /// Cópia da máscara de sinais, para quem manda um sinal.
    mascara: AtomicU64,
    /// Foi desviada no meio do código do convidado para receber um sinal.
    interrompida: AtomicBool,
    /// Dentro do loader, podendo segurar travas.
    dentro: AtomicBool,
    /// Numa espera bloqueante, fora do portão.
    esperando: AtomicBool,
}

impl Linha {
    const fn nova() -> Linha {
        Linha {
            id: AtomicU32::new(0),
            vtid: AtomicU32::new(0),
            lider: AtomicBool::new(false),
            evento: AtomicUsize::new(0),
            handle: AtomicUsize::new(0),
            mascara: AtomicU64::new(0),
            interrompida: AtomicBool::new(false),
            dentro: AtomicBool::new(false),
            esperando: AtomicBool::new(false),
        }
    }
}

static LINHAS: [Linha; MAX] = [const { Linha::nova() }; MAX];
/// Threads do convidado vivas.
static VIVAS: AtomicUsize = AtomicUsize::new(1);
static PARANDO: AtomicBool = AtomicBool::new(false);
/// Threads do loader (não do convidado) segurando o portão.
static HOSTS: AtomicUsize = AtomicUsize::new(0);
/// `execve` em andamento: o id da única thread que sobrevive.
static MORRENDO: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static EU: Cell<usize> = const { Cell::new(usize::MAX) };
    static PROFUNDIDADE: Cell<u32> = const { Cell::new(0) };
    /// rsp da pilha da thread do Windows, para onde se volta ao deixar a do convidado.
    static RSP_HOST: Cell<u64> = const { Cell::new(0) };
    static LIMPA_TID: Cell<u64> = const { Cell::new(0) };
    static ROBUSTA: Cell<u64> = const { Cell::new(0) };
    static SAINDO: Cell<bool> = const { Cell::new(false) };
    static NOME: Cell<[u8; 16]> = const { Cell::new([0; 16]) };
    /// munmap da própria pilha, adiado até a thread sair dela.
    static ADIADOS: RefCell<Vec<(u64, u64)>> = const { RefCell::new(Vec::new()) };
}

fn minha() -> Option<&'static Linha> {
    LINHAS.get(EU.get())
}

fn livre() -> Option<usize> {
    (0..MAX).find(|&i| {
        LINHAS[i]
            .id
            .compare_exchange(0, NASCENDO, SeqCst, SeqCst)
            .is_ok()
    })
}

fn novo_evento() -> usize {
    // SAFETY: evento anônimo, de reset automático.
    unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) as usize }
}

/// Preenche a entrada `i` com a thread atual.
fn ocupa(i: usize, lider: bool) {
    let l = &LINHAS[i];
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
    l.evento.store(novo_evento(), SeqCst);
    l.lider.store(lider, SeqCst);
    l.vtid
        .store(if lider { 0 } else { arvore::novo_id() }, SeqCst);
    l.mascara.store(0, SeqCst);
    l.interrompida.store(false, SeqCst);
    l.dentro.store(false, SeqCst);
    l.esperando.store(false, SeqCst);
    // SAFETY: sem pré-condições.
    l.id.store(unsafe { GetCurrentThreadId() }, SeqCst);
    EU.set(i);
}

fn desocupa(l: &Linha) {
    for h in [l.handle.swap(0, SeqCst), l.evento.swap(0, SeqCst)] {
        if h != 0 {
            // SAFETY: handles da entrada, que sai de uso.
            unsafe { CloseHandle(h as HANDLE) };
        }
    }
    l.dentro.store(false, SeqCst);
    l.id.store(0, SeqCst);
}

/// A thread que carrega o programa é a líder (tid == pid).
pub fn registra_principal() {
    if EU.get() == usize::MAX
        && let Some(i) = livre()
    {
        ocupa(i, true);
    }
}

/// Evento que acorda esta thread (sinal, futex).
pub fn evento() -> HANDLE {
    minha().map_or(std::ptr::null_mut(), |l| l.evento.load(SeqCst) as HANDLE)
}

pub fn indice() -> usize {
    EU.get()
}

pub fn acorda(i: usize) {
    let e = LINHAS[i].evento.load(SeqCst);
    if e != 0 {
        // SAFETY: evento de uma thread viva (um já fechado só faz a chamada falhar).
        unsafe { SetEvent(e as HANDLE) };
    }
}

pub fn acorda_todas() {
    for (i, l) in LINHAS.iter().enumerate() {
        if l.id.load(SeqCst) != 0 {
            acorda(i);
        }
    }
}

fn pid() -> u32 {
    arvore::meu()
}

/// tid do Linux: o da líder é o pid.
fn tid_de(l: &Linha) -> u32 {
    if l.lider.load(SeqCst) {
        pid()
    } else {
        l.vtid.load(SeqCst)
    }
}

pub fn gettid() -> u32 {
    minha().map_or_else(pid, tid_de)
}

pub fn tids() -> Vec<u32> {
    LINHAS
        .iter()
        .filter(|l| !matches!(l.id.load(SeqCst), 0 | NASCENDO))
        .map(tid_de)
        .collect()
}

/// Entrada da thread `tid` do convidado.
pub fn procura(tid: u32) -> Option<usize> {
    (0..MAX)
        .find(|&i| !matches!(LINHAS[i].id.load(SeqCst), 0 | NASCENDO) && tid_de(&LINHAS[i]) == tid)
}

// Sinais -----------------------------------------------------------------------

pub fn publica_mascara(m: u64) {
    if let Some(l) = minha() {
        l.mascara.store(m, SeqCst);
    }
}

pub fn aceita(i: usize, bit: u64) -> bool {
    !matches!(LINHAS[i].id.load(SeqCst), 0 | NASCENDO) && LINHAS[i].mascara.load(SeqCst) & bit == 0
}

/// Thread que pode receber um sinal do processo: quem manda, se puder; senão a líder; senão
/// qualquer uma.
pub fn escolhe(bit: u64) -> Option<usize> {
    let eu = EU.get();
    if eu < MAX && aceita(eu, bit) {
        return Some(eu);
    }
    let lider = (0..MAX).find(|&i| LINHAS[i].lider.load(SeqCst) && aceita(i, bit));
    lider.or_else(|| (0..MAX).find(|&i| aceita(i, bit)))
}

/// Endereço dentro de um executável ou DLL (loader ou Windows). Só consulta o kernel: pode ser
/// chamada com outra thread suspensa.
pub fn em_modulo(endereco: u64) -> bool {
    // SAFETY: estrutura zerada preenchida por VirtualQuery.
    unsafe {
        let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        VirtualQuery(
            endereco as *const c_void,
            &mut info,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        ) != 0
            && info.Type == MEM_IMAGE
    }
}

/// Faz a thread `i` notar um sinal: acorda a espera, cancela a E/S bloqueante ou, se está só no
/// código do convidado, a para na próxima instrução (trap flag).
pub fn cutuca(i: usize) {
    acorda(i);
    let l = &LINHAS[i];
    let h = l.handle.load(SeqCst) as HANDLE;
    if i == EU.get() || h.is_null() {
        return;
    }
    for _ in 0..100 {
        if l.esperando.load(SeqCst) {
            // SAFETY: handle da thread; sem E/S em andamento não faz nada.
            unsafe { CancelSynchronousIo(h) };
            return;
        }
        // Dentro do loader, confere os sinais na saída.
        if l.dentro.load(SeqCst) {
            return;
        }
        // SAFETY: handle da própria thread, com acesso total; nada é alocado enquanto ela está
        // suspensa.
        unsafe {
            if SuspendThread(h) == u32::MAX {
                return;
            }
            let mut r: Registros = std::mem::zeroed();
            r.0.ContextFlags = CONTEXT_COMPLETO;
            let pronta =
                GetThreadContext(h, &mut r.0) != 0 && !l.dentro.load(SeqCst) && !em_modulo(r.0.Rip);
            if pronta {
                l.interrompida.store(true, SeqCst);
                r.0.EFlags |= TRAP_FLAG;
                SetThreadContext(h, &r.0);
            }
            ResumeThread(h);
            if pronta {
                return;
            }
        }
        std::thread::yield_now();
    }
}

/// A exceção de passo único foi pedida por `cutuca`?
pub fn toma_interrupcao() -> bool {
    minha().is_some_and(|l| l.interrompida.swap(false, SeqCst))
}

/// Como `toma_interrupcao`, sem consumir.
pub fn interrompido() -> bool {
    minha().is_some_and(|l| l.interrompida.load(SeqCst))
}

/// O passo único ainda não chegou ao código do convidado: o próximo também é de `cutuca`.
pub fn interrompe_de_novo() {
    if let Some(l) = minha() {
        l.interrompida.store(true, SeqCst);
    }
}

/// Portão para uma thread do loader que vai usar travas: o fork espera por ela.
pub struct Host(());

pub fn porta_host() -> Host {
    loop {
        while PARANDO.load(SeqCst) {
            std::thread::yield_now();
        }
        HOSTS.fetch_add(1, SeqCst);
        if !PARANDO.load(SeqCst) {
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

fn fecha(l: &Linha) {
    loop {
        while PARANDO.load(SeqCst) {
            std::thread::yield_now();
        }
        l.dentro.store(true, SeqCst);
        if !PARANDO.load(SeqCst) {
            break;
        }
        l.dentro.store(false, SeqCst);
    }
    l.esperando.store(false, SeqCst);
}

/// Guarda de "dentro do loader"; pode ser aninhada.
pub struct Dentro(());

pub fn entra() -> Dentro {
    if PROFUNDIDADE.get() == 0
        && let Some(l) = minha()
    {
        fecha(l);
    }
    PROFUNDIDADE.set(PROFUNDIDADE.get() + 1);
    Dentro(())
}

impl Drop for Dentro {
    fn drop(&mut self) {
        let p = PROFUNDIDADE.get().saturating_sub(1);
        PROFUNDIDADE.set(p);
        if p == 0
            && let Some(l) = minha()
        {
            l.dentro.store(false, SeqCst);
        }
    }
}

/// Roda uma espera bloqueante fora do portão. `f` não pode usar travas do loader.
pub fn bloqueia<T>(f: impl FnOnce() -> T) -> T {
    let p = PROFUNDIDADE.replace(0);
    let l = minha().filter(|_| p > 0);
    if let Some(l) = l {
        l.esperando.store(true, SeqCst);
        l.dentro.store(false, SeqCst);
    }
    let r = f();
    if let Some(l) = l {
        fecha(l);
    }
    PROFUNDIDADE.set(p);
    r
}

/// Antes do fork: espera as outras threads saírem do loader e segura quem tentar entrar.
pub fn para_mundo() {
    while PARANDO
        .compare_exchange(false, true, SeqCst, SeqCst)
        .is_err()
    {
        bloqueia(std::thread::yield_now);
    }
    for (i, l) in LINHAS.iter().enumerate() {
        while i != EU.get() && l.dentro.load(SeqCst) {
            std::thread::yield_now();
        }
    }
    while HOSTS.load(SeqCst) != 0 {
        std::thread::yield_now();
    }
}

pub fn retoma_mundo() {
    PARANDO.store(false, SeqCst);
}

/// No filho do fork só existe a thread que o chamou, e ela vira a líder.
pub fn no_filho() {
    for (i, l) in LINHAS.iter().enumerate() {
        if i != EU.get() && l.id.load(SeqCst) != 0 {
            desocupa(l);
        }
    }
    if let Some(l) = minha() {
        // Os handles herdados são os da thread do pai.
        let i = EU.get();
        let dentro = l.dentro.load(SeqCst);
        desocupa(l);
        l.id.store(NASCENDO, SeqCst);
        ocupa(i, true);
        l.dentro.store(dentro, SeqCst);
    }
    VIVAS.store(1, SeqCst);
    HOSTS.store(0, SeqCst);
    PARANDO.store(false, SeqCst);
    MORRENDO.store(0, SeqCst);
    LIMPA_TID.set(0);
}

// Criação e fim ---------------------------------------------------------------

pub fn guarda_rsp(rsp: u64) {
    if RSP_HOST.get() == 0 {
        RSP_HOST.set(rsp);
    }
}

/// rip e rsp com que um contexto de exceção deve continuar para rodar `f` na pilha do host.
pub fn contexto_host(f: extern "win64" fn() -> !) -> (u64, u64) {
    // Como na entrada de uma função: rsp ≡ 8 (mod 16), com os 32 bytes de sombra acima.
    let rsp = (RSP_HOST.get() & !15) - 40;
    (f as *const () as u64, rsp)
}

/// Sai da pilha do convidado e roda `f`, sem volta.
pub fn vai_para_o_host(f: extern "win64" fn() -> !) -> ! {
    let (rip, rsp) = contexto_host(f);
    // SAFETY: abaixo de RSP_HOST não há nada vivo; `f` não retorna.
    unsafe {
        std::arch::asm!("mov rsp, rdx", "jmp rax", in("rax") rip, in("rdx") rsp,
            options(noreturn))
    }
}

/// clone(CLONE_THREAD): a nova thread continua do mesmo ponto, com os mesmos registradores,
/// rax = 0 e a pilha pedida.
pub fn cria(
    ctx: &CONTEXT,
    retorno: u64,
    flags: u64,
    pilha: u64,
    ptid: u64,
    ctid: u64,
    tls: u64,
) -> i64 {
    if pilha == 0 {
        return -EINVAL;
    }
    let _d = entra();
    let Some(i) = livre() else {
        return -EAGAIN;
    };
    let mut r = Box::new(Registros(*ctx));
    let novo = &mut r.0;
    novo.ContextFlags = CONTEXT_COMPLETO;
    novo.Rax = 0;
    novo.Rsp = pilha;
    novo.Rip = retorno;
    novo.Rcx = retorno;
    novo.R11 = u64::from(ctx.EFlags);
    let base = if flags & CLONE_SETTLS != 0 {
        tls
    } else {
        fsemu::base()
    };
    let mascara = sinais::mascara();
    let (avisa, nasceu) = mpsc::channel();
    VIVAS.fetch_add(1, SeqCst);
    let r = std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(move || {
            let contexto: Registros = *r;
            drop(r);
            ocupa(i, false);
            fsemu::set_base(base);
            sinais::define_mascara(mascara);
            let tid = gettid();
            if flags & CLONE_CHILD_CLEARTID != 0 {
                LIMPA_TID.set(ctid);
            }
            for (pede, onde) in [(CLONE_PARENT_SETTID, ptid), (CLONE_CHILD_SETTID, ctid)] {
                if flags & pede != 0 && onde != 0 {
                    // SAFETY: int do convidado.
                    unsafe { mem::write(onde, 4, u64::from(tid)) };
                }
            }
            let _ = avisa.send(tid);
            drop(avisa);
            let rsp: u64;
            // SAFETY: só lê o rsp.
            unsafe { std::arch::asm!("mov {}, rsp", out(reg) rsp, options(nomem, nostack)) };
            guarda_rsp(rsp);
            // SAFETY: contexto copiado da thread que chamou clone, com pilha e rip válidos.
            unsafe { RtlRestoreContext(&contexto.0, std::ptr::null()) }
        });
    if r.is_err() {
        VIVAS.fetch_sub(1, SeqCst);
        LINHAS[i].id.store(0, SeqCst);
        return -EAGAIN;
    }
    match bloqueia(|| nasceu.recv()) {
        Ok(tid) => i64::from(tid),
        Err(_) => -EAGAIN,
    }
}

/// exit(2): só a thread atual termina; a última leva o processo.
pub fn sair(codigo: u64) -> i64 {
    if VIVAS.fetch_sub(1, SeqCst) <= 1 {
        processo::sair(codigo);
    }
    SAINDO.set(true);
    0
}

/// A syscall que acabou de rodar encerra esta thread?
pub fn termina_agora() -> bool {
    SAINDO.get() || morrendo()
}

/// Outra thread fez `execve`: esta precisa sair.
pub fn morrendo() -> bool {
    let m = MORRENDO.load(SeqCst);
    // SAFETY: sem pré-condições.
    m != 0 && m != unsafe { GetCurrentThreadId() }
}

/// Fim de uma thread, já na pilha do host.
pub extern "win64" fn fim() -> ! {
    {
        let _d = entra();
        let tid = gettid();
        for (addr, len) in ADIADOS.take() {
            crate::mm::munmap(addr, len);
        }
        crate::futex::morreu(ROBUSTA.get(), tid);
        let limpa = LIMPA_TID.get();
        if limpa != 0 && !morrendo() {
            // SAFETY: int do convidado registrado com CLONE_CHILD_CLEARTID ou set_tid_address.
            unsafe { mem::write(limpa, 4, 0) };
            crate::futex::acorda(limpa, 1);
        }
    }
    if let Some(l) = minha() {
        EU.set(usize::MAX);
        desocupa(l);
    }
    // SAFETY: termina só esta thread; não há nada nesta pilha a desfazer.
    unsafe { ExitThread(0) }
}

/// A thread está em código do convidado ou numa espera: pode ser terminada sem levar trava junto.
fn pode_terminar(l: &Linha, h: HANDLE) -> bool {
    if l.dentro.load(SeqCst) {
        return false;
    }
    if l.esperando.load(SeqCst) {
        return true;
    }
    // SAFETY: CONTEXT zerado com as flags pedidas; a thread está suspensa.
    let mut r: Registros = unsafe { std::mem::zeroed() };
    let c = &mut r.0;
    c.ContextFlags = CONTEXT_COMPLETO;
    // SAFETY: handle de thread com acesso total.
    if unsafe { GetThreadContext(h, c) } == 0 {
        return false;
    }
    !em_modulo(c.Rip)
}

/// execve numa thread: as outras morrem, e quem chamou vira a líder.
pub fn encerra_outras() {
    let eu = EU.get();
    // SAFETY: sem pré-condições.
    MORRENDO.store(unsafe { GetCurrentThreadId() }, SeqCst);
    let mut voltas = 0u32;
    loop {
        let mut resta = false;
        for (i, l) in LINHAS.iter().enumerate() {
            if i == eu || l.id.load(SeqCst) == 0 {
                continue;
            }
            resta = true;
            acorda(i);
            let h = l.handle.load(SeqCst) as HANDLE;
            // Primeiro dá tempo de sair sozinha, na volta de uma syscall.
            if voltas < 20 || h.is_null() || l.dentro.load(SeqCst) {
                continue;
            }
            // SAFETY: handle da própria thread, guardado na entrada.
            unsafe {
                if SuspendThread(h) == u32::MAX {
                    continue;
                }
                if pode_terminar(l, h) {
                    TerminateThread(h, 0);
                    desocupa(l);
                } else {
                    ResumeThread(h);
                }
            }
        }
        if !resta {
            break;
        }
        voltas += 1;
        bloqueia(|| std::thread::sleep(std::time::Duration::from_millis(1)));
    }
    MORRENDO.store(0, SeqCst);
    VIVAS.store(1, SeqCst);
    if let Some(l) = minha() {
        l.lider.store(true, SeqCst);
    }
    LIMPA_TID.set(0);
    ROBUSTA.set(0);
    trace!("execve: restou uma thread");
}

pub fn set_tid_address(addr: u64) -> i64 {
    LIMPA_TID.set(addr);
    i64::from(gettid())
}

pub fn set_robust_list(cabeca: u64, tamanho: u64) -> i64 {
    if tamanho != 24 {
        return -EINVAL;
    }
    ROBUSTA.set(cabeca);
    0
}

pub fn define_nome(nome: &str) {
    let mut n = [0u8; 16];
    let k = nome.len().min(15);
    n[..k].copy_from_slice(&nome.as_bytes()[..k]);
    NOME.set(n);
}

pub fn nome() -> [u8; 16] {
    NOME.get()
}

/// munmap que pode alcançar a pilha em uso (musl desmonta a própria pilha antes de sair).
pub fn munmap(addr: u64, len: u64) -> i64 {
    let marca = 0u8;
    let aqui = std::ptr::from_ref(&marca) as u64;
    if aqui >= addr && aqui < addr.saturating_add(len) && VIVAS.load(SeqCst) > 1 {
        ADIADOS.with_borrow_mut(|a| a.push((addr, len)));
        return 0;
    }
    crate::mm::munmap(addr, len)
}
