//! Sinais do convidado: disposições, máscara, pendentes e entrega na volta das syscalls.
//! O handler é chamado direto pelo loader, na pilha do convidado.
//!
//! Fontes: fim de filho (SIGCHLD), pipe sem leitor (SIGPIPE) e o próprio processo (kill, tkill).

use crate::sys::errno::{EINTR, EINVAL, ENOSYS, ESRCH};
use crate::{mem, processo};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, INFINITE,
    SetEvent, SetWaitableTimer, TIMER_ALL_ACCESS, WaitForMultipleObjects, WaitForSingleObject,
};

pub const SIGKILL: u32 = 9;
pub const SIGPIPE: u32 = 13;
pub const SIGCHLD: u32 = 17;
const SIGCONT: u32 = 18;
const SIGSTOP: u32 = 19;
const SIGTSTP: u32 = 20;
const SIGTTIN: u32 = 21;
const SIGTTOU: u32 = 22;
const SIGURG: u32 = 23;
const SIGWINCH: u32 = 28;
const MAIOR: u64 = 64;

const SIG_DFL: u64 = 0;
const SIG_IGN: u64 = 1;
const SA_NODEFER: u64 = 0x4000_0000;
const SA_RESETHAND: u64 = 0x8000_0000;

const SIG_BLOCK: u64 = 0;
const SIG_UNBLOCK: u64 = 1;
const SIG_SETMASK: u64 = 2;

/// struct sigaction do kernel: handler, flags, restorer, mask.
type Acao = [u64; 4];

static ACOES: Mutex<[Acao; 65]> = Mutex::new([[0; 4]; 65]);
/// Bits `sinal - 1`.
static PENDENTES: AtomicU64 = AtomicU64::new(0);
static BLOQUEADOS: AtomicU64 = AtomicU64::new(0);
/// Evento que acorda quem espera um sinal (um por processo).
static EVENTO: AtomicUsize = AtomicUsize::new(0);

fn bit(sinal: u32) -> u64 {
    1 << (sinal - 1)
}

/// SIGKILL e SIGSTOP não podem ser bloqueados.
fn bloqueaveis(mascara: u64) -> u64 {
    mascara & !(bit(SIGKILL) | bit(SIGSTOP))
}

fn acoes() -> MutexGuard<'static, [Acao; 65]> {
    ACOES.lock().expect("mutex de sinais envenenado")
}

fn evento() -> HANDLE {
    let atual = EVENTO.load(Ordering::Acquire);
    if atual != 0 {
        return atual as HANDLE;
    }
    // SAFETY: evento anônimo, de reset automático.
    let novo = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) } as usize;
    match EVENTO.compare_exchange(0, novo, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => novo as HANDLE,
        Err(outro) => outro as HANDLE,
    }
}

/// No filho de um fork: o evento e o temporizador herdados são os do pai (um rearmaria o do
/// outro), e os pendentes não passam.
pub fn no_filho() {
    EVENTO.store(0, Ordering::Release);
    RELOGIO.set(0);
    PENDENTES.store(0, Ordering::Relaxed);
}

/// execve: handlers voltam ao padrão; o que era ignorado continua ignorado.
pub fn no_exec() {
    for a in acoes().iter_mut() {
        if a[0] != SIG_IGN {
            *a = [0; 4];
        }
    }
}

/// Deixa `sinal` pendente. Pode ser chamado de outra thread do loader.
pub fn envia(sinal: u32) {
    PENDENTES.fetch_or(bit(sinal), Ordering::SeqCst);
    // SAFETY: evento do processo.
    unsafe { SetEvent(evento()) };
}

fn ignorado_por_padrao(sinal: u32) -> bool {
    matches!(
        sinal,
        SIGCHLD | SIGCONT | SIGSTOP | SIGTSTP | SIGTTIN | SIGTTOU | SIGURG | SIGWINCH
    )
}

/// Entrega os pendentes desbloqueados. `true` se algum handler rodou.
pub fn entrega() -> bool {
    let mut rodou = false;
    loop {
        let prontos = PENDENTES.load(Ordering::Relaxed) & !BLOQUEADOS.load(Ordering::Relaxed);
        if prontos == 0 {
            return rodou;
        }
        let sinal = prontos.trailing_zeros() + 1;
        PENDENTES.fetch_and(!bit(sinal), Ordering::SeqCst);
        let acao = {
            let mut a = acoes();
            let atual = a[sinal as usize];
            if atual[1] & SA_RESETHAND != 0 {
                a[sinal as usize] = [0; 4];
            }
            atual
        };
        match acao[0] {
            SIG_IGN => {}
            SIG_DFL if ignorado_por_padrao(sinal) => {}
            SIG_DFL => processo::morrer_por_sinal(sinal),
            handler => {
                chama(handler, sinal, acao);
                rodou = true;
            }
        }
    }
}

/// Chama o handler do convidado com a máscara da ação.
fn chama(handler: u64, sinal: u32, [_, flags, _, mascara]: Acao) {
    let antes = BLOQUEADOS.load(Ordering::Relaxed);
    let proprio = if flags & SA_NODEFER != 0 {
        0
    } else {
        bit(sinal)
    };
    BLOQUEADOS.store(bloqueaveis(antes | mascara | proprio), Ordering::Relaxed);
    // siginfo_t e ucontext_t; só o número do sinal é preenchido.
    let mut info = [0u64; 16];
    info[0] = u64::from(sinal);
    let contexto = [0u64; 128];
    // SAFETY: endereço de código do convidado registrado por ele com sigaction; ABI do Linux.
    unsafe {
        let f: extern "sysv64" fn(u64, *mut u64, *const u64) =
            std::mem::transmute(handler as usize);
        f(u64::from(sinal), info.as_mut_ptr(), contexto.as_ptr());
    }
    BLOQUEADOS.store(antes, Ordering::Relaxed);
}

/// rt_sigaction(sig, act, oact, sigsetsize).
pub fn rt_sigaction(sinal: u64, act: u64, oact: u64) -> i64 {
    if sinal == 0
        || sinal > MAIOR
        || (act != 0 && matches!(sinal as u32, SIGKILL | SIGSTOP))
    {
        return -EINVAL;
    }
    let mut a = acoes();
    let nova: Option<Acao> = (act != 0).then(|| {
        // SAFETY: struct sigaction de 32 bytes do convidado.
        std::array::from_fn(|i| unsafe { mem::read(act + 8 * i as u64, 8) })
    });
    if oact != 0 {
        for (i, v) in a[sinal as usize].into_iter().enumerate() {
            // SAFETY: struct sigaction de 32 bytes do convidado.
            unsafe { mem::write(oact + 8 * i as u64, 8, v) };
        }
    }
    if let Some(n) = nova {
        a[sinal as usize] = n;
    }
    0
}

/// rt_sigprocmask(how, set, oldset).
pub fn rt_sigprocmask(como: u64, set: u64, antigo: u64) -> i64 {
    let atual = BLOQUEADOS.load(Ordering::Relaxed);
    if set != 0 {
        // SAFETY: sigset_t de 8 bytes do convidado.
        let m = unsafe { mem::read(set, 8) };
        let nova = match como {
            SIG_BLOCK => atual | m,
            SIG_UNBLOCK => atual & !m,
            SIG_SETMASK => m,
            _ => return -EINVAL,
        };
        BLOQUEADOS.store(bloqueaveis(nova), Ordering::Relaxed);
    }
    if antigo != 0 {
        // SAFETY: sigset_t de 8 bytes do convidado.
        unsafe { mem::write(antigo, 8, atual) };
    }
    0
}

/// rt_sigpending(set).
pub fn rt_sigpending(set: u64) -> i64 {
    let v = PENDENTES.load(Ordering::Relaxed) & BLOQUEADOS.load(Ordering::Relaxed);
    // SAFETY: sigset_t de 8 bytes do convidado.
    unsafe { mem::write(set, 8, v) };
    0
}

/// rt_sigsuspend(mask) e pause: espera, com a máscara dada, um sinal que rode um handler (ou
/// mate o processo).
pub fn suspende(mascara: Option<u64>) -> i64 {
    let antes = BLOQUEADOS.load(Ordering::Relaxed);
    if let Some(p) = mascara {
        // SAFETY: sigset_t de 8 bytes do convidado.
        let m = unsafe { mem::read(p, 8) };
        BLOQUEADOS.store(bloqueaveis(m), Ordering::Relaxed);
    }
    while !entrega() {
        // SAFETY: evento do processo.
        unsafe { WaitForSingleObject(evento(), INFINITE) };
    }
    BLOQUEADOS.store(antes, Ordering::Relaxed);
    -EINTR
}

thread_local! {
    /// Temporizador da thread (0 = ainda não criado).
    static RELOGIO: Cell<usize> = const { Cell::new(0) };
}

/// Dorme até `quanto`, ou menos se chegar um sinal. Usa temporizador de alta resolução (o prazo
/// das esperas comuns do Windows arredonda para ~16 ms).
pub fn dorme(quanto: Duration) {
    let r = match RELOGIO.get() {
        0 => {
            // SAFETY: temporizador anônimo.
            let r = unsafe {
                CreateWaitableTimerExW(
                    std::ptr::null(),
                    std::ptr::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS,
                )
            };
            RELOGIO.set(r as usize);
            r
        }
        r => r as HANDLE,
    };
    // Intervalos de 100 ns, negativos = relativo.
    let prazo = -((quanto.as_nanos() / 100).max(1) as i64);
    let alvos = [evento(), r];
    // SAFETY: handles do processo.
    unsafe {
        if SetWaitableTimer(r, &prazo, 0, None, std::ptr::null(), 0) != 0 {
            WaitForMultipleObjects(2, alvos.as_ptr(), 0, INFINITE);
        } else {
            WaitForSingleObject(evento(), quanto.as_millis().max(1) as u32);
        }
    }
}

/// Roda `f` com a máscara de sinais do convidado em `mascara` (0 = sem troca).
pub fn com_mascara<T>(mascara: u64, f: impl FnOnce() -> T) -> T {
    if mascara == 0 {
        return f();
    }
    let antes = BLOQUEADOS.load(Ordering::Relaxed);
    // SAFETY: sigset_t de 8 bytes do convidado.
    let m = unsafe { mem::read(mascara, 8) };
    BLOQUEADOS.store(bloqueaveis(m), Ordering::Relaxed);
    let r = f();
    // Os liberados pela máscara temporária são entregues antes de ela sair.
    entrega();
    BLOQUEADOS.store(antes, Ordering::Relaxed);
    r
}

/// kill(pid, sinal). Para outros processos só SIGKILL e a consulta (sinal 0).
pub fn kill(pid: u64, sinal: u64) -> i64 {
    if sinal > MAIOR {
        return -EINVAL;
    }
    let pid = pid as i32;
    let eu = std::process::id() as i32;
    if pid == eu || pid == 0 || pid == -1 {
        if sinal != 0 {
            envia(sinal as u32);
        }
        return 0;
    }
    let alvo = pid.unsigned_abs();
    match sinal as u32 {
        0 => {
            if processo::existe(alvo) {
                0
            } else {
                -ESRCH
            }
        }
        SIGKILL => processo::mata(alvo, SIGKILL),
        _ => -ENOSYS,
    }
}
