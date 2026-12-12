//! Sinais do convidado: disposições, máscara, pendentes e espera. A montagem do frame e a volta
//! do handler ficam em `delivery`; os temporizadores em `clocks`; entre processos, em `tree`.

pub mod clocks;
pub mod delivery;

use crate::sys::errno::{EAGAIN, EINTR, EINVAL, EPERM, ESRCH};
use crate::{mem, process, threads, tree};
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
const MAX: u64 = 64;
/// A partir daqui os sinais são enfileirados, um por envio.
const TIME_REAL: u32 = 32;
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
type Action = [u64; 4];

/// O que vai no siginfo_t.
#[derive(Clone, Copy)]
pub struct Info {
    pub signal: u32,
    pub code: i32,
    /// Remetente (ou id do temporizador).
    pub pid: u32,
    /// si_value, si_status ou o endereço da falha.
    pub value: u64,
}

impl Info {
    pub fn new(signal: u32, code: i32, pid: u32) -> Info {
        Info {
            signal,
            code,
            pid,
            value: 0,
        }
    }

    pub fn bytes(&self) -> [u8; 128] {
        let mut b = [0u8; 128];
        b[..4].copy_from_slice(&self.signal.to_le_bytes());
        b[8..12].copy_from_slice(&self.code.to_le_bytes());
        let fail =
            matches!(self.signal, SIGILL | SIGTRAP | SIGBUS | SIGFPE | SIGSEGV) && self.code > 0;
        if fail {
            b[16..24].copy_from_slice(&self.value.to_le_bytes());
        } else {
            // O id do temporizador (SI_TIMER, -2) não é um pid.
            let id = if self.code == -2 {
                self.pid
            } else {
                tree::virt(self.pid)
            };
            b[16..20].copy_from_slice(&id.to_le_bytes());
            b[24..32].copy_from_slice(&self.value.to_le_bytes());
        }
        b
    }
}

struct Pending {
    /// Só desta thread (índice em `threads`), ou do processo.
    target: Option<usize>,
    info: Info,
}

static ACTIONS: Mutex<[Action; 65]> = Mutex::new([[0; 4]; 65]);
static QUEUE: Mutex<Vec<Pending>> = Mutex::new(Vec::new());

thread_local! {
    /// Máscara da thread.
    static BLOCKED: Cell<u64> = const { Cell::new(0) };
    /// Máscara a repor depois da entrega (sigsuspend, ppoll e afins).
    static PREVIOUS: Cell<Option<u64>> = const { Cell::new(None) };
    /// Número da última syscall interrompida, para recomeçá-la.
    static INTERRUPTED: Cell<u64> = const { Cell::new(0) };
    /// Temporizador de espera da thread (0 = ainda não criado).
    static CLOCK: Cell<usize> = const { Cell::new(0) };
}

pub fn mask() -> u64 {
    BLOCKED.get()
}

pub fn define_mask(m: u64) {
    let m = blockable(m);
    BLOCKED.set(m);
    threads::public_mask(m);
}

pub fn mask_previous() -> Option<u64> {
    PREVIOUS.take()
}

pub fn interrupted(nr: u64) {
    INTERRUPTED.set(nr);
}

pub fn nr_interrupted() -> u64 {
    INTERRUPTED.get()
}

fn bit(signal: u32) -> u64 {
    1 << (signal - 1)
}

/// SIGKILL e SIGSTOP não podem ser bloqueados.
fn blockable(mask: u64) -> u64 {
    mask & !(bit(SIGKILL) | bit(SIGSTOP))
}

fn actions() -> MutexGuard<'static, [Action; 65]> {
    ACTIONS.lock().expect("mutex de sinais envenenado")
}

fn queue() -> MutexGuard<'static, Vec<Pending>> {
    QUEUE.lock().expect("fila de sinais envenenada")
}

pub fn action(signal: u32) -> Action {
    actions()[signal as usize]
}

pub fn forget_action(signal: u32) {
    actions()[signal as usize] = [0; 4];
}

/// No filho de um fork o temporizador herdado é o do pai e os pendentes não passam.
pub fn in_child() {
    CLOCK.set(0);
    queue().clear();
    define_mask(mask());
    clocks::in_child();
}

/// execve: handlers voltam ao padrão; o que era ignorado continua ignorado.
pub fn no_exec() {
    for a in actions().iter_mut() {
        if a[0] != SIG_IGN {
            *a = [0; 4];
        }
    }
    delivery::no_exec();
    clocks::no_exec();
}

fn enqueue(target: Option<usize>, info: Info) {
    let mut f = queue();
    let repeated = info.signal < TIME_REAL
        && f.iter()
            .any(|p| p.target == target && p.info.signal == info.signal);
    if !repeated {
        f.push(Pending { target, info });
    }
}

/// Posição do próximo pendente desta thread em `serve`: os dela antes dos do processo, o menor
/// número primeiro.
fn position(f: &[Pending], serve: u64) -> Option<usize> {
    let self_pid = threads::index();
    f.iter()
        .enumerate()
        .filter(|(_, p)| p.target.is_none_or(|a| a == self_pid) && serve & bit(p.info.signal) != 0)
        .min_by_key(|(i, p)| (p.target.is_none(), p.info.signal, *i))
        .map(|(i, _)| i)
}

fn remove(serve: u64) -> Option<Info> {
    let mut f = queue();
    let i = position(&f, serve)?;
    Some(f.remove(i).info)
}

/// Tira o próximo pendente desbloqueado.
pub fn next() -> Option<Info> {
    remove(!mask())
}

fn ignored_by_default(signal: u32) -> bool {
    matches!(signal, SIGCHLD | SIGCONT | SIGURG | SIGWINCH)
}

/// Efeito de um sinal sem handler.
pub fn without_handler(info: Info, action: u64) {
    match (action, info.signal) {
        (SIG_IGN, _) => {}
        (_, s) if ignored_by_default(s) => {}
        (_, s @ (SIGSTOP | SIGTSTP | SIGTTIN | SIGTTOU)) => tree::para(std::process::id(), s),
        (_, s) => process::die_by_signal(s),
    }
}

/// Há pendente de `which` para esta thread? (signalfd)
pub fn pending_in(which: u64) -> bool {
    position(&queue(), which).is_some()
}

/// Tira o próximo pendente de `which` sem rodar handler. (signalfd)
pub fn consume(which: u64) -> Option<Info> {
    remove(blockable(which))
}

/// SIGCHLD ignorado (ou SA_NOCLDWAIT): os filhos terminados não viram zumbis.
pub fn collect_alone() -> bool {
    const SA_NOCLDWAIT: u64 = 2;
    let a = action(SIGCHLD);
    a[0] == SIG_IGN || a[1] & SA_NOCLDWAIT != 0
}

/// Há um sinal com handler para rodar nesta thread? Os sem handler já têm efeito aqui.
pub fn delivery() -> bool {
    loop {
        let signal = {
            let f = queue();
            match position(&f, !mask()) {
                Some(i) => f[i].info.signal,
                None => return false,
            }
        };
        let a = action(signal)[0];
        if a > SIG_IGN {
            return true;
        }
        if let Some(info) = remove(bit(signal)) {
            without_handler(info, a);
        }
    }
}

fn send_to(target: Option<usize>, info: Info) {
    let signal = info.signal;
    if signal == 0 || u64::from(signal) > MAX {
        return;
    }
    let a = action(signal)[0];
    let accepted = match target {
        Some(i) => threads::accept(i, bit(signal)).then_some(i),
        None => threads::choose(bit(signal)),
    };
    match accepted {
        // Sem handler e sem bloqueio o efeito é imediato, mesmo com o programa só calculando.
        Some(_) if a <= SIG_IGN => without_handler(info, a),
        _ => {
            enqueue(target, info);
            threads::wake_all();
            if let Some(i) = accepted {
                threads::poke(i);
            }
        }
    }
}

/// Manda um sinal para este processo. Pode ser chamado de qualquer thread.
pub fn send(info: Info) {
    send_to(None, info);
}

/// Manda um sinal para uma thread deste processo.
pub fn send_thread(index: usize, info: Info) {
    send_to(Some(index), info);
}

/// rt_sigaction(sig, act, oact, sigsetsize).
pub fn rt_sigaction(signal: u64, act: u64, oact: u64) -> i64 {
    if signal == 0 || signal > MAX || (act != 0 && matches!(signal as u32, SIGKILL | SIGSTOP)) {
        return -EINVAL;
    }
    let new: Option<Action> = (act != 0).then(|| {
        // SAFETY: struct sigaction de 32 bytes do convidado.
        std::array::from_fn(|i| unsafe { mem::read(act + 8 * i as u64, 8) })
    });
    let old = action(signal as u32);
    if oact != 0 {
        for (i, v) in old.into_iter().enumerate() {
            // SAFETY: struct sigaction de 32 bytes do convidado.
            unsafe { mem::write(oact + 8 * i as u64, 8, v) };
        }
    }
    if let Some(n) = new {
        actions()[signal as usize] = n;
        let s = signal as u32;
        // Passar a ignorar descarta o que estava pendente.
        if n[0] == SIG_IGN || (n[0] == SIG_DFL && ignored_by_default(s)) {
            queue().retain(|p| p.info.signal != s);
        }
    }
    0
}

/// rt_sigprocmask(how, set, oldset).
pub fn rt_sigprocmask(como: u64, set: u64, old: u64) -> i64 {
    let current = mask();
    if set != 0 {
        // SAFETY: sigset_t de 8 bytes do convidado.
        let m = unsafe { mem::read(set, 8) };
        let new = match como {
            SIG_BLOCK => current | m,
            SIG_UNBLOCK => current & !m,
            SIG_SETMASK => m,
            _ => return -EINVAL,
        };
        define_mask(new);
    }
    if old != 0 {
        // SAFETY: sigset_t de 8 bytes do convidado.
        unsafe { mem::write(old, 8, current) };
    }
    0
}

/// rt_sigpending(set).
pub fn rt_sigpending(set: u64) -> i64 {
    let self_pid = threads::index();
    let v = queue()
        .iter()
        .filter(|p| p.target.is_none_or(|a| a == self_pid))
        .fold(0, |v, p| v | bit(p.info.signal))
        & mask();
    // SAFETY: sigset_t de 8 bytes do convidado.
    unsafe { mem::write(set, 8, v) };
    0
}

/// rt_sigsuspend(mask) e pause: espera, com a máscara dada, um sinal que rode um handler (ou
/// mate o processo).
pub fn suspend(new: Option<u64>) -> i64 {
    if let Some(p) = new {
        PREVIOUS.set(Some(mask()));
        // SAFETY: sigset_t de 8 bytes do convidado.
        define_mask(unsafe { mem::read(p, 8) });
    }
    while !delivery() && !threads::dying() {
        let e = threads::event();
        // SAFETY: evento desta thread.
        threads::run_blocking(|| unsafe { WaitForSingleObject(e, INFINITE) });
    }
    -EINTR
}

/// rt_sigtimedwait(set, info, timeout): tira um pendente de `set` sem rodar handler.
pub fn rt_sigtimedwait(set: u64, info: u64, deadline: u64) -> i64 {
    // SAFETY: sigset_t e timespec do convidado.
    let (which, deadline) = unsafe {
        (
            blockable(mem::read(set, 8)),
            (deadline != 0).then(|| (mem::read(deadline, 8), mem::read(deadline + 8, 8))),
        )
    };
    let deadline = match deadline {
        Some((s, n)) if (s as i64) < 0 || n >= 1_000_000_000 => return -EINVAL,
        p => p.map(|(s, n)| Duration::new(s, n as u32)),
    };
    let start = Instant::now();
    loop {
        if let Some(i) = remove(which) {
            if info != 0 {
                // SAFETY: siginfo_t de 128 bytes do convidado.
                unsafe { mem::slice_mut(info, 128) }.copy_from_slice(&i.bytes());
            }
            return i64::from(i.signal);
        }
        if delivery() || threads::dying() {
            return -EINTR;
        }
        let passed = start.elapsed();
        if deadline.is_some_and(|p| passed >= p) {
            return -EAGAIN;
        }
        let step = Duration::from_millis(100);
        sleep(deadline.map_or(step, |p| step.min(p - passed)));
    }
}

/// Dorme até `how_much`, ou menos se chegar um sinal. Usa temporizador de alta resolução (o prazo
/// das esperas comuns do Windows arredonda para ~16 ms).
pub fn sleep(how_much: Duration) {
    let r = match CLOCK.get() {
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
            CLOCK.set(r as usize);
            r
        }
        r => r as HANDLE,
    };
    // Intervalos de 100 ns, negativos = relativo.
    let deadline = -((how_much.as_nanos() / 100).max(1) as i64);
    let e = threads::event();
    let targets = [e, r];
    threads::run_blocking(|| {
        // SAFETY: handles desta thread.
        unsafe {
            if SetWaitableTimer(r, &deadline, 0, None, std::ptr::null(), 0) != 0 {
                WaitForMultipleObjects(2, targets.as_ptr(), 0, INFINITE);
            } else {
                WaitForSingleObject(e, how_much.as_millis().max(1) as u32);
            }
        }
    });
}

/// Roda `f` com a máscara de sinais do convidado em `new` (0 = sem troca). Se `f` foi
/// interrompida, a máscara anterior só volta depois do handler.
pub fn with_mask(new: u64, f: impl FnOnce() -> i64) -> i64 {
    if new == 0 {
        return f();
    }
    let before = mask();
    // SAFETY: sigset_t de 8 bytes do convidado.
    define_mask(unsafe { mem::read(new, 8) });
    let r = f();
    if r == -EINTR {
        PREVIOUS.set(Some(before));
    } else {
        define_mask(before);
    }
    r
}

/// kill(pid, sinal): um processo, um grupo ou todos.
pub fn kill(pid: u64, signal: u64) -> i64 {
    if signal > MAX {
        return -EINVAL;
    }
    tree::kill(pid as i32, signal as u32)
}

/// tkill e tgkill.
pub fn tkill(tid: u64, signal: u64) -> i64 {
    if signal > MAX {
        return -EINVAL;
    }
    match threads::find(tid as u32) {
        Some(i) => {
            if signal != 0 {
                send_thread(i, Info::new(signal as u32, SI_TKILL, std::process::id()));
            }
            0
        }
        // Um pid de outro processo é a thread líder dele.
        None => kill(tid, signal),
    }
}

/// siginfo_t que o programa montou, com o sinal `signal`.
fn guest_info(signal: u64, address: u64) -> Info {
    // SAFETY: siginfo_t de 128 bytes do convidado.
    unsafe {
        Info {
            signal: signal as u32,
            code: mem::read(address + 8, 4) as i32,
            pid: std::process::id(),
            value: mem::read(address + 24, 8),
        }
    }
}

/// rt_sigqueueinfo e rt_tgsigqueueinfo (`tid` só no segundo).
pub fn sigqueue(pid: u64, tid: Option<u64>, signal: u64, address: u64) -> i64 {
    if signal > MAX {
        return -EINVAL;
    }
    let info = guest_info(signal, address);
    // Códigos do kernel não podem ser forjados para outro processo.
    if info.code >= 0 && pid as u32 != tree::my() {
        return -EPERM;
    }
    match tid {
        Some(t) => match threads::find(t as u32) {
            Some(i) => {
                send_thread(i, info);
                0
            }
            None => -ESRCH,
        },
        None => tree::real(pid as u32).map_or(-ESRCH, |r| tree::send_signal(r, info)),
    }
}
