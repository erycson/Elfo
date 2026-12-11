//! Sinais do convidado: disposições, máscara, pendentes e entrega na volta das syscalls.
//! O handler é chamado direto pelo loader, na pilha do convidado.
//!
//! Fontes: fim de filho (SIGCHLD), pipe sem leitor (SIGPIPE) e o próprio processo (kill, tkill).

use crate::sys::errno::{EINTR, EINVAL, ENOSYS, ESRCH};
use crate::{mem, processo, threads};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, SetWaitableTimer,
    TIMER_ALL_ACCESS, WaitForMultipleObjects, WaitForSingleObject,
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
const SA_RESTART: u64 = 0x1000_0000;
const SA_NODEFER: u64 = 0x4000_0000;
const SA_RESETHAND: u64 = 0x8000_0000;

const SIG_BLOCK: u64 = 0;
const SIG_UNBLOCK: u64 = 1;
const SIG_SETMASK: u64 = 2;

/// struct sigaction do kernel: handler, flags, restorer, mask.
type Acao = [u64; 4];

static ACOES: Mutex<[Acao; 65]> = Mutex::new([[0; 4]; 65]);
/// Pendentes do processo (bits `sinal - 1`); os de uma thread só ficam na entrada dela.
static PENDENTES: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Máscara da thread.
    static BLOQUEADOS: Cell<u64> = const { Cell::new(0) };
}

pub fn mascara() -> u64 {
    BLOQUEADOS.get()
}

pub fn define_mascara(m: u64) {
    BLOQUEADOS.set(m);
}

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

/// No filho de um fork: o temporizador herdado é o do pai (um rearmaria o do outro), e os
/// pendentes não passam.
pub fn no_filho() {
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

/// Deixa `sinal` pendente no processo. Pode ser chamado de qualquer thread.
pub fn envia(sinal: u32) {
    PENDENTES.fetch_or(bit(sinal), Ordering::SeqCst);
    threads::acorda_todas();
}

/// Há sinal pendente que esta thread pode receber?
pub fn pendente() -> bool {
    (PENDENTES.load(Ordering::SeqCst) | threads::pendentes_meus()) & !mascara() != 0
}

/// Tira um pendente desbloqueado; os da thread vêm antes dos do processo.
fn proximo() -> Option<u32> {
    loop {
        let meus = threads::pendentes_meus() & !mascara();
        if meus != 0 {
            let sinal = meus.trailing_zeros() + 1;
            threads::tira_pendente(bit(sinal));
            return Some(sinal);
        }
        let gerais = PENDENTES.load(Ordering::SeqCst) & !mascara();
        if gerais == 0 {
            return None;
        }
        let sinal = gerais.trailing_zeros() + 1;
        // Outra thread pode ter levado o mesmo.
        if PENDENTES.fetch_and(!bit(sinal), Ordering::SeqCst) & bit(sinal) != 0 {
            return Some(sinal);
        }
    }
}

fn ignorado_por_padrao(sinal: u32) -> bool {
    matches!(
        sinal,
        SIGCHLD | SIGCONT | SIGSTOP | SIGTSTP | SIGTTIN | SIGTTOU | SIGURG | SIGWINCH
    )
}

/// Entrega os pendentes desbloqueados. `true` se algum handler rodou.
pub fn entrega() -> bool {
    entrega_reinicia().is_some()
}

/// Como `entrega`; se algum handler rodou, diz se a syscall interrompida pode recomeçar.
pub fn entrega_reinicia() -> Option<bool> {
    let mut rodou = None;
    while let Some(sinal) = proximo() {
        let acao = {
            let _d = threads::entra();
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
                threads::como_convidado(|| chama(handler, sinal, acao));
                let reinicia = acao[1] & SA_RESTART != 0;
                rodou = Some(rodou.unwrap_or(true) && reinicia);
            }
        }
    }
    rodou
}

/// Chama o handler do convidado com a máscara da ação.
fn chama(handler: u64, sinal: u32, [_, flags, _, da_acao]: Acao) {
    let antes = mascara();
    let proprio = if flags & SA_NODEFER != 0 {
        0
    } else {
        bit(sinal)
    };
    define_mascara(bloqueaveis(antes | da_acao | proprio));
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
    define_mascara(antes);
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
    let atual = mascara();
    if set != 0 {
        // SAFETY: sigset_t de 8 bytes do convidado.
        let m = unsafe { mem::read(set, 8) };
        let nova = match como {
            SIG_BLOCK => atual | m,
            SIG_UNBLOCK => atual & !m,
            SIG_SETMASK => m,
            _ => return -EINVAL,
        };
        define_mascara(bloqueaveis(nova));
    }
    if antigo != 0 {
        // SAFETY: sigset_t de 8 bytes do convidado.
        unsafe { mem::write(antigo, 8, atual) };
    }
    0
}

/// rt_sigpending(set).
pub fn rt_sigpending(set: u64) -> i64 {
    let v = (PENDENTES.load(Ordering::Relaxed) | threads::pendentes_meus()) & mascara();
    // SAFETY: sigset_t de 8 bytes do convidado.
    unsafe { mem::write(set, 8, v) };
    0
}

/// rt_sigsuspend(mask) e pause: espera, com a máscara dada, um sinal que rode um handler (ou
/// mate o processo).
pub fn suspende(nova: Option<u64>) -> i64 {
    let antes = mascara();
    if let Some(p) = nova {
        // SAFETY: sigset_t de 8 bytes do convidado.
        let m = unsafe { mem::read(p, 8) };
        define_mascara(bloqueaveis(m));
    }
    while !entrega() && !threads::morrendo() {
        let e = threads::evento();
        // SAFETY: evento desta thread.
        threads::bloqueia(|| unsafe { WaitForSingleObject(e, INFINITE) });
    }
    define_mascara(antes);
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
    let e = threads::evento();
    let alvos = [e, r];
    threads::bloqueia(|| {
        // SAFETY: handles desta thread.
        unsafe {
            if SetWaitableTimer(r, &prazo, 0, None, std::ptr::null(), 0) != 0 {
                WaitForMultipleObjects(2, alvos.as_ptr(), 0, INFINITE);
            } else {
                WaitForSingleObject(e, quanto.as_millis().max(1) as u32);
            }
        }
    });
}

/// Roda `f` com a máscara de sinais do convidado em `mascara` (0 = sem troca).
pub fn com_mascara<T>(nova: u64, f: impl FnOnce() -> T) -> T {
    if nova == 0 {
        return f();
    }
    let antes = mascara();
    // SAFETY: sigset_t de 8 bytes do convidado.
    let m = unsafe { mem::read(nova, 8) };
    define_mascara(bloqueaveis(m));
    let r = f();
    // Os liberados pela máscara temporária são entregues antes de ela sair.
    entrega();
    define_mascara(antes);
    r
}

/// tkill e tgkill: o sinal vai para uma thread deste processo.
pub fn tkill(tid: u64, sinal: u64) -> i64 {
    if sinal > MAIOR {
        return -EINVAL;
    }
    match threads::procura(tid as u32) {
        Some(i) => {
            if sinal != 0 {
                threads::pendencia(i, bit(sinal as u32));
            }
            0
        }
        // Um pid de outro processo é a thread líder dele.
        None => kill(tid, sinal),
    }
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
