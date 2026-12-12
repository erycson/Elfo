//! Sinais do convidado: disposições, máscara, pendentes e espera. A montagem do frame e a volta
//! do handler ficam em `entrega`; os temporizadores em `relogios`; entre processos, em `arvore`.

pub mod entrega;
pub mod relogios;

use crate::sys::errno::{EAGAIN, EINTR, EINVAL, EPERM, ESRCH};
use crate::{arvore, mem, processo, threads};
use std::cell::Cell;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, SetWaitableTimer,
    TIMER_ALL_ACCESS, WaitForMultipleObjects, WaitForSingleObject,
};

pub const SIGHUP: u32 = 1;
pub const SIGINT: u32 = 2;
pub const SIGQUIT: u32 = 3;
pub const SIGILL: u32 = 4;
pub const SIGTRAP: u32 = 5;
pub const SIGBUS: u32 = 7;
pub const SIGFPE: u32 = 8;
pub const SIGKILL: u32 = 9;
pub const SIGSEGV: u32 = 11;
pub const SIGPIPE: u32 = 13;
pub const SIGALRM: u32 = 14;
pub const SIGTERM: u32 = 15;
pub const SIGCHLD: u32 = 17;
pub const SIGCONT: u32 = 18;
pub const SIGSTOP: u32 = 19;
const SIGTSTP: u32 = 20;
const SIGTTIN: u32 = 21;
const SIGTTOU: u32 = 22;
const SIGURG: u32 = 23;
const SIGWINCH: u32 = 28;
const MAIOR: u64 = 64;
/// A partir daqui os sinais são enfileirados, um por envio.
const TEMPO_REAL: u32 = 32;
const SI_TKILL: i32 = -6;

const SIG_DFL: u64 = 0;
const SIG_IGN: u64 = 1;
const SA_ONSTACK: u64 = 0x0800_0000;
const SA_RESTART: u64 = 0x1000_0000;
const SA_NODEFER: u64 = 0x4000_0000;
const SA_RESETHAND: u64 = 0x8000_0000;

const SIG_BLOCK: u64 = 0;
const SIG_UNBLOCK: u64 = 1;
const SIG_SETMASK: u64 = 2;

/// struct sigaction do kernel: handler, flags, restorer, mask.
type Acao = [u64; 4];

/// O que vai no siginfo_t.
#[derive(Clone, Copy)]
pub struct Info {
    pub sinal: u32,
    pub codigo: i32,
    /// Remetente (ou id do temporizador).
    pub pid: u32,
    /// si_value, si_status ou o endereço da falha.
    pub valor: u64,
}

impl Info {
    pub fn novo(sinal: u32, codigo: i32, pid: u32) -> Info {
        Info {
            sinal,
            codigo,
            pid,
            valor: 0,
        }
    }

    pub fn bytes(&self) -> [u8; 128] {
        let mut b = [0u8; 128];
        b[..4].copy_from_slice(&self.sinal.to_le_bytes());
        b[8..12].copy_from_slice(&self.codigo.to_le_bytes());
        let falha =
            matches!(self.sinal, SIGILL | SIGTRAP | SIGBUS | SIGFPE | SIGSEGV) && self.codigo > 0;
        if falha {
            b[16..24].copy_from_slice(&self.valor.to_le_bytes());
        } else {
            // O id do temporizador (SI_TIMER, -2) não é um pid.
            let id = if self.codigo == -2 {
                self.pid
            } else {
                arvore::virt(self.pid)
            };
            b[16..20].copy_from_slice(&id.to_le_bytes());
            b[24..32].copy_from_slice(&self.valor.to_le_bytes());
        }
        b
    }
}

struct Pendente {
    /// Só desta thread (índice em `threads`), ou do processo.
    alvo: Option<usize>,
    info: Info,
}

static ACOES: Mutex<[Acao; 65]> = Mutex::new([[0; 4]; 65]);
static FILA: Mutex<Vec<Pendente>> = Mutex::new(Vec::new());

thread_local! {
    /// Máscara da thread.
    static BLOQUEADOS: Cell<u64> = const { Cell::new(0) };
    /// Máscara a repor depois da entrega (sigsuspend, ppoll e afins).
    static ANTERIOR: Cell<Option<u64>> = const { Cell::new(None) };
    /// Número da última syscall interrompida, para recomeçá-la.
    static INTERROMPIDA: Cell<u64> = const { Cell::new(0) };
    /// Temporizador de espera da thread (0 = ainda não criado).
    static RELOGIO: Cell<usize> = const { Cell::new(0) };
}

pub fn mascara() -> u64 {
    BLOQUEADOS.get()
}

pub fn define_mascara(m: u64) {
    let m = bloqueaveis(m);
    BLOQUEADOS.set(m);
    threads::publica_mascara(m);
}

pub fn mascara_anterior() -> Option<u64> {
    ANTERIOR.take()
}

pub fn interrompida(nr: u64) {
    INTERROMPIDA.set(nr);
}

pub fn nr_interrompido() -> u64 {
    INTERROMPIDA.get()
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

fn fila() -> MutexGuard<'static, Vec<Pendente>> {
    FILA.lock().expect("fila de sinais envenenada")
}

pub fn acao(sinal: u32) -> Acao {
    acoes()[sinal as usize]
}

pub fn esquece_acao(sinal: u32) {
    acoes()[sinal as usize] = [0; 4];
}

/// No filho de um fork o temporizador herdado é o do pai e os pendentes não passam.
pub fn no_filho() {
    RELOGIO.set(0);
    fila().clear();
    define_mascara(mascara());
    relogios::no_filho();
}

/// execve: handlers voltam ao padrão; o que era ignorado continua ignorado.
pub fn no_exec() {
    for a in acoes().iter_mut() {
        if a[0] != SIG_IGN {
            *a = [0; 4];
        }
    }
    entrega::no_exec();
    relogios::no_exec();
}

fn enfileira(alvo: Option<usize>, info: Info) {
    let mut f = fila();
    let repetido = info.sinal < TEMPO_REAL
        && f.iter()
            .any(|p| p.alvo == alvo && p.info.sinal == info.sinal);
    if !repetido {
        f.push(Pendente { alvo, info });
    }
}

/// Posição do próximo pendente desta thread em `serve`: os dela antes dos do processo, o menor
/// número primeiro.
fn posicao(f: &[Pendente], serve: u64) -> Option<usize> {
    let eu = threads::indice();
    f.iter()
        .enumerate()
        .filter(|(_, p)| p.alvo.is_none_or(|a| a == eu) && serve & bit(p.info.sinal) != 0)
        .min_by_key(|(i, p)| (p.alvo.is_none(), p.info.sinal, *i))
        .map(|(i, _)| i)
}

fn tira(serve: u64) -> Option<Info> {
    let mut f = fila();
    let i = posicao(&f, serve)?;
    Some(f.remove(i).info)
}

/// Tira o próximo pendente desbloqueado.
pub fn proximo() -> Option<Info> {
    tira(!mascara())
}

fn ignorado_por_padrao(sinal: u32) -> bool {
    matches!(sinal, SIGCHLD | SIGCONT | SIGURG | SIGWINCH)
}

/// Efeito de um sinal sem handler.
pub fn sem_handler(info: Info, acao: u64) {
    match (acao, info.sinal) {
        (SIG_IGN, _) => {}
        (_, s) if ignorado_por_padrao(s) => {}
        (_, s @ (SIGSTOP | SIGTSTP | SIGTTIN | SIGTTOU)) => arvore::para(std::process::id(), s),
        (_, s) => processo::morrer_por_sinal(s),
    }
}

/// Há pendente de `quais` para esta thread? (signalfd)
pub fn pendente_em(quais: u64) -> bool {
    posicao(&fila(), quais).is_some()
}

/// Tira o próximo pendente de `quais` sem rodar handler. (signalfd)
pub fn consome(quais: u64) -> Option<Info> {
    tira(bloqueaveis(quais))
}

/// SIGCHLD ignorado (ou SA_NOCLDWAIT): os filhos terminados não viram zumbis.
pub fn colhe_sozinho() -> bool {
    const SA_NOCLDWAIT: u64 = 2;
    let a = acao(SIGCHLD);
    a[0] == SIG_IGN || a[1] & SA_NOCLDWAIT != 0
}

/// Há um sinal com handler para rodar nesta thread? Os sem handler já têm efeito aqui.
pub fn entrega() -> bool {
    loop {
        let sinal = {
            let f = fila();
            match posicao(&f, !mascara()) {
                Some(i) => f[i].info.sinal,
                None => return false,
            }
        };
        let a = acao(sinal)[0];
        if a > SIG_IGN {
            return true;
        }
        if let Some(info) = tira(bit(sinal)) {
            sem_handler(info, a);
        }
    }
}

fn manda(alvo: Option<usize>, info: Info) {
    let sinal = info.sinal;
    if sinal == 0 || u64::from(sinal) > MAIOR {
        return;
    }
    let a = acao(sinal)[0];
    let aceito = match alvo {
        Some(i) => threads::aceita(i, bit(sinal)).then_some(i),
        None => threads::escolhe(bit(sinal)),
    };
    match aceito {
        // Sem handler e sem bloqueio o efeito é imediato, mesmo com o programa só calculando.
        Some(_) if a <= SIG_IGN => sem_handler(info, a),
        _ => {
            enfileira(alvo, info);
            threads::acorda_todas();
            if let Some(i) = aceito {
                threads::cutuca(i);
            }
        }
    }
}

/// Manda um sinal para este processo. Pode ser chamado de qualquer thread.
pub fn envia(info: Info) {
    manda(None, info);
}

/// Manda um sinal para uma thread deste processo.
pub fn envia_thread(indice: usize, info: Info) {
    manda(Some(indice), info);
}

/// rt_sigaction(sig, act, oact, sigsetsize).
pub fn rt_sigaction(sinal: u64, act: u64, oact: u64) -> i64 {
    if sinal == 0 || sinal > MAIOR || (act != 0 && matches!(sinal as u32, SIGKILL | SIGSTOP)) {
        return -EINVAL;
    }
    let nova: Option<Acao> = (act != 0).then(|| {
        // SAFETY: struct sigaction de 32 bytes do convidado.
        std::array::from_fn(|i| unsafe { mem::read(act + 8 * i as u64, 8) })
    });
    let antiga = acao(sinal as u32);
    if oact != 0 {
        for (i, v) in antiga.into_iter().enumerate() {
            // SAFETY: struct sigaction de 32 bytes do convidado.
            unsafe { mem::write(oact + 8 * i as u64, 8, v) };
        }
    }
    if let Some(n) = nova {
        acoes()[sinal as usize] = n;
        let s = sinal as u32;
        // Passar a ignorar descarta o que estava pendente.
        if n[0] == SIG_IGN || (n[0] == SIG_DFL && ignorado_por_padrao(s)) {
            fila().retain(|p| p.info.sinal != s);
        }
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
        define_mascara(nova);
    }
    if antigo != 0 {
        // SAFETY: sigset_t de 8 bytes do convidado.
        unsafe { mem::write(antigo, 8, atual) };
    }
    0
}

/// rt_sigpending(set).
pub fn rt_sigpending(set: u64) -> i64 {
    let eu = threads::indice();
    let v = fila()
        .iter()
        .filter(|p| p.alvo.is_none_or(|a| a == eu))
        .fold(0, |v, p| v | bit(p.info.sinal))
        & mascara();
    // SAFETY: sigset_t de 8 bytes do convidado.
    unsafe { mem::write(set, 8, v) };
    0
}

/// rt_sigsuspend(mask) e pause: espera, com a máscara dada, um sinal que rode um handler (ou
/// mate o processo).
pub fn suspende(nova: Option<u64>) -> i64 {
    if let Some(p) = nova {
        ANTERIOR.set(Some(mascara()));
        // SAFETY: sigset_t de 8 bytes do convidado.
        define_mascara(unsafe { mem::read(p, 8) });
    }
    while !entrega() && !threads::morrendo() {
        let e = threads::evento();
        // SAFETY: evento desta thread.
        threads::bloqueia(|| unsafe { WaitForSingleObject(e, INFINITE) });
    }
    -EINTR
}

/// rt_sigtimedwait(set, info, timeout): tira um pendente de `set` sem rodar handler.
pub fn rt_sigtimedwait(set: u64, info: u64, prazo: u64) -> i64 {
    // SAFETY: sigset_t e timespec do convidado.
    let (quais, prazo) = unsafe {
        (
            bloqueaveis(mem::read(set, 8)),
            (prazo != 0).then(|| (mem::read(prazo, 8), mem::read(prazo + 8, 8))),
        )
    };
    let prazo = match prazo {
        Some((s, n)) if (s as i64) < 0 || n >= 1_000_000_000 => return -EINVAL,
        p => p.map(|(s, n)| Duration::new(s, n as u32)),
    };
    let inicio = Instant::now();
    loop {
        if let Some(i) = tira(quais) {
            if info != 0 {
                // SAFETY: siginfo_t de 128 bytes do convidado.
                unsafe { mem::slice_mut(info, 128) }.copy_from_slice(&i.bytes());
            }
            return i64::from(i.sinal);
        }
        if entrega() || threads::morrendo() {
            return -EINTR;
        }
        let passou = inicio.elapsed();
        if prazo.is_some_and(|p| passou >= p) {
            return -EAGAIN;
        }
        let passo = Duration::from_millis(100);
        dorme(prazo.map_or(passo, |p| passo.min(p - passou)));
    }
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

/// Roda `f` com a máscara de sinais do convidado em `nova` (0 = sem troca). Se `f` foi
/// interrompida, a máscara anterior só volta depois do handler.
pub fn com_mascara(nova: u64, f: impl FnOnce() -> i64) -> i64 {
    if nova == 0 {
        return f();
    }
    let antes = mascara();
    // SAFETY: sigset_t de 8 bytes do convidado.
    define_mascara(unsafe { mem::read(nova, 8) });
    let r = f();
    if r == -EINTR {
        ANTERIOR.set(Some(antes));
    } else {
        define_mascara(antes);
    }
    r
}

/// kill(pid, sinal): um processo, um grupo ou todos.
pub fn kill(pid: u64, sinal: u64) -> i64 {
    if sinal > MAIOR {
        return -EINVAL;
    }
    arvore::kill(pid as i32, sinal as u32)
}

/// tkill e tgkill.
pub fn tkill(tid: u64, sinal: u64) -> i64 {
    if sinal > MAIOR {
        return -EINVAL;
    }
    match threads::procura(tid as u32) {
        Some(i) => {
            if sinal != 0 {
                envia_thread(i, Info::novo(sinal as u32, SI_TKILL, std::process::id()));
            }
            0
        }
        // Um pid de outro processo é a thread líder dele.
        None => kill(tid, sinal),
    }
}

/// siginfo_t que o programa montou, com o sinal `sinal`.
fn info_do_convidado(sinal: u64, endereco: u64) -> Info {
    // SAFETY: siginfo_t de 128 bytes do convidado.
    unsafe {
        Info {
            sinal: sinal as u32,
            codigo: mem::read(endereco + 8, 4) as i32,
            pid: std::process::id(),
            valor: mem::read(endereco + 24, 8),
        }
    }
}

/// rt_sigqueueinfo e rt_tgsigqueueinfo (`tid` só no segundo).
pub fn sigqueue(pid: u64, tid: Option<u64>, sinal: u64, endereco: u64) -> i64 {
    if sinal > MAIOR {
        return -EINVAL;
    }
    let info = info_do_convidado(sinal, endereco);
    // Códigos do kernel não podem ser forjados para outro processo.
    if info.codigo >= 0 && pid as u32 != arvore::meu() {
        return -EPERM;
    }
    match tid {
        Some(t) => match threads::procura(t as u32) {
            Some(i) => {
                envia_thread(i, info);
                0
            }
            None => -ESRCH,
        },
        None => arvore::real(pid as u32).map_or(-ESRCH, |r| arvore::sinaliza(r, info)),
    }
}
