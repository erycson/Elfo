//! A árvore de processos do convidado: uma tabela numa seção de memória compartilhada, herdada
//! pelo fork. Só quem está nela existe para o programa. Guarda pai, grupo, sessão, parada e os
//! sinais mandados de um processo para outro (cada processo tem um evento que os anuncia).

use crate::signals::{self, Info, SIGCONT, SIGHUP, SIGINT, SIGKILL, SIGQUIT, SIGSTOP, SIGTERM};
use crate::sys::errno::{EPERM, ESRCH};
use crate::{process, threads};
use std::sync::Mutex;
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering::SeqCst};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Console::{
    CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, OpenEventW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SUSPEND_RESUME, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, SetEvent, TerminateProcess,
    WaitForSingleObject,
};
use windows_sys::core::BOOL;

const SLOTS: usize = 1024;
const HISTORY: usize = 4096;
/// Como o `pid_max` do Linux: os pids virtuais dão a volta aqui.
const PID_MAX: u32 = 4_194_304;
const SI_USER: i32 = 0;
const EVENT_MODIFY_STATE: u32 = 2;
/// Bit de `stop`: voltou a rodar e o pai ainda não soube.
const CONTINUED: u32 = 0x100;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtSuspendProcess(process: HANDLE) -> i32;
    fn NtResumeProcess(process: HANDLE) -> i32;
}

struct Slot {
    pid: AtomicU32,
    /// pid que o convidado enxerga (1 para o primeiro processo, 2, 3… para os filhos).
    vpid: AtomicU32,
    ppid: AtomicU32,
    pgid: AtomicU32,
    sid: AtomicU32,
    /// Sinal que parou o processo (0 = rodando), `| 0x200` já informado ao pai, ou CONTINUOU.
    stop: AtomicU32,
    /// Há aviso de fila de mensagens (`mq_notify` com thread) para este processo entregar.
    warning_mq: AtomicU32,
    pending: AtomicU64,
    sender: [AtomicU32; 65],
    code: [AtomicU32; 65],
    value: [AtomicU64; 65],
}

#[repr(C)]
struct Table {
    root: AtomicU32,
    /// Último pid virtual distribuído (processos e threads).
    next: AtomicU32,
    /// Pares (pid real << 32 | pid virtual) dos processos que já nasceram, indexados pelo pid
    /// virtual: sobrevive à vaga, para o pid de um filho já morto ainda ser traduzido.
    history: [AtomicU64; HISTORY],
    slots: [Slot; SLOTS],
}

static TABLE: AtomicPtr<Table> = AtomicPtr::new(std::ptr::null_mut());
static MY: AtomicUsize = AtomicUsize::new(0);
static EVENT: AtomicUsize = AtomicUsize::new(0);
/// pid virtual deste processo (0 até a tabela existir).
static MY_VIRTUAL: AtomicU32 = AtomicU32::new(0);

fn table() -> Option<&'static Table> {
    // SAFETY: view mapeada em `start`, nunca desfeita; só atômicos.
    unsafe { TABLE.load(SeqCst).as_ref() }
}

fn self_pid() -> u32 {
    std::process::id()
}

fn name_event(root: u32, pid: u32) -> Vec<u16> {
    format!("Local\\elfo-{root}-{pid}\0")
        .encode_utf16()
        .collect()
}

/// No processo inicial: cria a tabela com ele como líder do próprio grupo.
pub fn start() {
    // SAFETY: seção anônima do tamanho da tabela; páginas zeradas são uma tabela vazia.
    let base = unsafe {
        let h = CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            PAGE_READWRITE,
            0,
            size_of::<Table>() as u32,
            std::ptr::null(),
        );
        if h.is_null() {
            return;
        }
        MapViewOfFile(h, FILE_MAP_ALL_ACCESS, 0, 0, 0).Value
    };
    if base.is_null() {
        return;
    }
    TABLE.store(base.cast(), SeqCst);
    let t = table().expect("tabela recém-mapeada");
    t.root.store(self_pid(), SeqCst);
    let v = &t.slots[0];
    v.pid.store(self_pid(), SeqCst);
    v.vpid.store(1, SeqCst);
    v.ppid.store(1, SeqCst);
    v.pgid.store(1, SeqCst);
    v.sid.store(1, SeqCst);
    t.next.store(1, SeqCst);
    register(self_pid(), 1);
    MY_VIRTUAL.store(1, SeqCst);
    listen();
}

/// Próximo pid (ou tid) virtual: o do processo que nasce ou o de uma thread nova.
pub fn new_id() -> u32 {
    let Some(t) = table() else {
        return self_pid();
    };
    let n = t.next.fetch_add(1, SeqCst).wrapping_add(1);
    (n.wrapping_sub(2)) % (PID_MAX - 2) + 2
}

fn register(real: u32, virt: u32) {
    if let Some(t) = table() {
        t.history[virt as usize % HISTORY].store(u64::from(real) << 32 | u64::from(virt), SeqCst);
    }
}

/// O pid que o convidado vê para o processo Windows `real`; 0 se não é do convidado.
pub fn virt(real: u32) -> u32 {
    let Some(t) = table() else { return real };
    if real == self_pid() {
        return my();
    }
    // Se o Windows reaproveitou o pid, vale o par mais novo.
    t.history
        .iter()
        .map(|h| h.load(SeqCst))
        .filter(|&h| (h >> 32) as u32 == real)
        .map(|h| h as u32)
        .max()
        .unwrap_or(0)
}

/// O processo Windows do pid `virt` que o convidado usa; `None` se nunca existiu.
pub fn real(virt: u32) -> Option<u32> {
    let Some(t) = table() else { return Some(virt) };
    let h = t.history[virt as usize % HISTORY].load(SeqCst);
    (virt != 0 && h as u32 == virt).then_some((h >> 32) as u32)
}

/// O pid deste processo, como o convidado o vê.
pub fn my() -> u32 {
    match MY_VIRTUAL.load(SeqCst) {
        0 => self_pid(),
        v => v,
    }
}

/// Cria o evento do processo e a thread que traz os sinais dos outros; liga o console.
fn listen() {
    let Some(t) = table() else { return };
    // SAFETY: nome terminado em NUL; evento de reset automático.
    let e = unsafe {
        CreateEventW(
            std::ptr::null(),
            0,
            0,
            name_event(t.root.load(SeqCst), self_pid()).as_ptr(),
        )
    };
    EVENT.store(e as usize, SeqCst);
    let r = std::thread::Builder::new()
        .stack_size(64 << 10)
        .spawn(move || {
            let e = EVENT.load(SeqCst) as HANDLE;
            loop {
                // SAFETY: evento do processo.
                if unsafe { WaitForSingleObject(e, INFINITE) } != WAIT_OBJECT_0 {
                    return;
                }
                let _p = threads::port_host();
                receive();
            }
        });
    if r.is_err() {
        crate::trace!("sem thread para receber sinais de outros processos");
    }
    // SAFETY: função com a assinatura do handler de console.
    unsafe { SetConsoleCtrlHandler(Some(console), 1) };
}

unsafe extern "system" fn console(event: u32) -> BOOL {
    let signal = match event {
        CTRL_C_EVENT => SIGINT,
        CTRL_BREAK_EVENT => SIGQUIT,
        CTRL_CLOSE_EVENT => SIGHUP,
        _ => SIGTERM,
    };
    let _p = threads::port_host();
    signals::send(Info::new(signal, 128, 0));
    1
}

/// Quem estiver passando os sinais da vaga para a fila: o próximo espera terminar.
static RECEIVING: Mutex<()> = Mutex::new(());

/// Passa os sinais deixados na vaga deste processo para a fila dele. Também chamada antes de
/// contar o fim de um filho: o que ele mandou antes de sair chega antes, como no Linux.
pub fn receive() {
    let Some(t) = table() else { return };
    receive_signals(t);
    if t.slots[MY.load(SeqCst)].warning_mq.swap(0, SeqCst) != 0 {
        crate::sysv::delivery_warnings_mq();
    }
}

/// Acorda o processo `pid` para entregar os avisos de `mq_notify` dele.
pub fn warn_mq(pid: u32) {
    let Some(t) = table() else { return };
    let Some(v) = slot(pid) else { return };
    v.warning_mq.store(1, SeqCst);
    // SAFETY: abre o evento do destino, sinaliza e fecha.
    unsafe {
        let name = name_event(t.root.load(SeqCst), pid);
        let e = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
        if !e.is_null() {
            SetEvent(e);
            CloseHandle(e);
        }
    }
}

fn receive_signals(t: &Table) {
    let _um = RECEIVING.lock().expect("mutex de recepção envenenado");
    let v = &t.slots[MY.load(SeqCst)];
    let mut bits = v.pending.swap(0, SeqCst);
    while bits != 0 {
        let signal = bits.trailing_zeros() + 1;
        bits &= bits - 1;
        let i = signal as usize;
        signals::send(Info {
            signal,
            code: v.code[i].load(SeqCst) as i32,
            pid: v.sender[i].load(SeqCst),
            value: v.value[i].load(SeqCst),
        });
    }
}

fn alive(pid: u32) -> bool {
    // SAFETY: abre só para consultar; handle fechado em seguida.
    unsafe {
        let h = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        );
        if h.is_null() {
            return false;
        }
        let r = WaitForSingleObject(h, 0) != WAIT_OBJECT_0;
        CloseHandle(h);
        r
    }
}

fn slot(pid: u32) -> Option<&'static Slot> {
    let t = table()?;
    let v = t.slots.iter().find(|v| v.pid.load(SeqCst) == pid)?;
    // Quem caiu sem avisar libera a vaga aqui.
    if pid != self_pid() && !alive(pid) {
        v.pid.store(0, SeqCst);
        return None;
    }
    Some(v)
}

/// Antes do fork: uma vaga para o filho (marcada com `u32::MAX` até ele ter pid).
pub fn reserve() -> Option<usize> {
    let t = table()?;
    let free_slot = |v: &Slot| v.pid.compare_exchange(0, u32::MAX, SeqCst, SeqCst).is_ok();
    // Sinais deixados para quem usou a vaga antes não passam para o filho.
    let clear = |i: usize| {
        t.slots[i].pending.store(0, SeqCst);
        i
    };
    let number = |i: usize| {
        t.slots[i].vpid.store(new_id(), SeqCst);
        i
    };
    if let Some(i) = t.slots.iter().position(free_slot) {
        return Some(number(clear(i)));
    }
    for v in &t.slots {
        let pid = v.pid.load(SeqCst);
        if pid != u32::MAX && !alive(pid) {
            v.pid.store(0, SeqCst);
        }
    }
    t.slots.iter().position(free_slot).map(clear).map(number)
}

/// Preenche a vaga do filho; pai e filho chamam, com os mesmos valores.
pub fn was_born(i: usize, child: u32, parent: u32) {
    let (Some(t), Some(p)) = (table(), slot(parent)) else {
        return;
    };
    let v = &t.slots[i];
    if v.ppid.swap(parent, SeqCst) != parent || v.pid.load(SeqCst) == u32::MAX {
        v.pgid.store(p.pgid.load(SeqCst), SeqCst);
        v.sid.store(p.sid.load(SeqCst), SeqCst);
        v.stop.store(0, SeqCst);
        v.warning_mq.store(0, SeqCst);
        v.pid.store(child, SeqCst);
    }
    register(child, v.vpid.load(SeqCst));
}

pub fn give_up(i: usize) {
    if let Some(t) = table() {
        t.slots[i].pid.store(0, SeqCst);
    }
}

/// No filho do fork: passa a usar a vaga reservada.
pub fn in_child(i: usize) {
    // SAFETY: handle herdado do evento do pai.
    unsafe { CloseHandle(EVENT.swap(0, SeqCst) as HANDLE) };
    MY.store(i, SeqCst);
    if let Some(t) = table() {
        MY_VIRTUAL.store(t.slots[i].vpid.load(SeqCst), SeqCst);
    }
    listen();
    // Sinais que chegaram antes de o evento existir.
    receive();
}

/// Na saída do processo.
pub fn left() {
    if let Some(t) = table() {
        let v = &t.slots[MY.load(SeqCst)];
        let _ = v.pid.compare_exchange(self_pid(), 0, SeqCst, SeqCst);
    }
}

/// O pid do processo que começou a árvore.
pub fn root() -> u32 {
    table().map_or_else(self_pid, |t| t.root.load(SeqCst))
}

pub fn exist(pid: u32) -> bool {
    slot(pid).is_some()
}

pub fn pids() -> Vec<u32> {
    table().map_or_else(Vec::new, |t| {
        t.slots
            .iter()
            .map(|v| v.pid.load(SeqCst))
            .filter(|&p| p != 0 && p != u32::MAX)
            .filter(|&p| slot(p).is_some())
            .collect()
    })
}

/// Pai do processo (real); 1 se ele já terminou.
fn ppid_real(pid: u32) -> u32 {
    let p = slot(pid).map_or(1, |v| v.ppid.load(SeqCst));
    if p != 1 && slot(p).is_none() { 1 } else { p }
}

/// Pai do processo, no pid do convidado: 0 para o primeiro processo (que não tem pai dentro do
/// contêiner) e 1 quando o pai já terminou.
pub fn ppid(pid: u32) -> u32 {
    if pid == root() {
        return 0;
    }
    match ppid_real(pid) {
        1 => 1,
        p => virt(p).max(1),
    }
}

pub fn group(pid: u32) -> Option<u32> {
    slot(pid).map(|v| v.pgid.load(SeqCst))
}

pub fn session(pid: u32) -> Option<u32> {
    slot(pid).map(|v| v.sid.load(SeqCst))
}

/// setpgid(pid, pgid): o próprio processo ou um filho.
pub fn define_group(pid: u32, pgid: u32) -> i64 {
    let pid = if pid == 0 { my() } else { pid };
    let pgid = if pgid == 0 { pid } else { pgid };
    let Some(real) = real(pid) else { return -ESRCH };
    let Some(v) = slot(real) else { return -ESRCH };
    if real != self_pid() && v.ppid.load(SeqCst) != self_pid() {
        return -ESRCH;
    }
    if v.sid.load(SeqCst) == pid {
        return -EPERM;
    }
    v.pgid.store(pgid, SeqCst);
    0
}

pub fn new_session() -> i64 {
    let Some(v) = slot(self_pid()) else {
        return i64::from(my());
    };
    if v.pgid.load(SeqCst) == my() {
        return -EPERM;
    }
    v.pgid.store(my(), SeqCst);
    v.sid.store(my(), SeqCst);
    i64::from(my())
}

/// Parada (SIGSTOP e afins) do próprio processo ou de outro: o pai é avisado e o processo
/// suspenso.
pub fn para(pid: u32, signal: u32) {
    let Some(v) = slot(pid) else { return };
    v.stop.store(signal, SeqCst);
    send_to(v.ppid.load(SeqCst), Info::new(signals::SIGCHLD, 5, pid));
    // SAFETY: handle aberto e fechado aqui.
    unsafe {
        let h = OpenProcess(PROCESS_SUSPEND_RESUME, 0, pid);
        if !h.is_null() {
            NtSuspendProcess(h);
            CloseHandle(h);
        }
    }
}

fn proceed(pid: u32) {
    let Some(v) = slot(pid) else { return };
    if v.stop.load(SeqCst) & !CONTINUED == 0 {
        return;
    }
    v.stop.store(CONTINUED, SeqCst);
    // SAFETY: handle aberto e fechado aqui.
    unsafe {
        let h = OpenProcess(PROCESS_SUSPEND_RESUME, 0, pid);
        if !h.is_null() {
            NtResumeProcess(h);
            CloseHandle(h);
        }
    }
    send_to(v.ppid.load(SeqCst), Info::new(signals::SIGCHLD, 6, pid));
}

/// Mudança de estado que o wait ainda não viu: o sinal de parada, ou None se continuou.
pub fn change(pid: u32, stops: bool, continued: bool, consume: bool) -> Option<Option<u32>> {
    const SEEN: u32 = 0x200;
    let v = slot(pid)?;
    let e = v.stop.load(SeqCst);
    if stops && e != 0 && e & (CONTINUED | SEEN) == 0 {
        if consume {
            v.stop.store(e | SEEN, SeqCst);
        }
        return Some(Some(e));
    }
    if continued && e == CONTINUED {
        if consume {
            v.stop.store(0, SeqCst);
        }
        return Some(None);
    }
    None
}

/// Entrega `info` a outro processo da árvore (ou a este).
fn send_to(pid: u32, info: Info) -> i64 {
    if pid == self_pid() {
        if info.signal != 0 {
            signals::send(info);
        }
        return 0;
    }
    let Some(v) = slot(pid) else { return -ESRCH };
    let Some(t) = table() else { return -ESRCH };
    let i = info.signal as usize;
    v.code[i].store(info.code as u32, SeqCst);
    v.sender[i].store(info.pid, SeqCst);
    v.value[i].store(info.value, SeqCst);
    v.pending.fetch_or(1 << (info.signal - 1), SeqCst);
    // SAFETY: abre o evento do destino, sinaliza e fecha.
    unsafe {
        let name = name_event(t.root.load(SeqCst), pid);
        let e = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
        if !e.is_null() {
            SetEvent(e);
            CloseHandle(e);
        }
    }
    0
}

/// Um sinal para o processo `pid`, com os efeitos que não passam pelo programa (matar, parar,
/// continuar). `info.signal` 0 só consulta.
pub fn send_signal(pid: u32, info: Info) -> i64 {
    if !exist(pid) {
        // Um filho morto e ainda não colhido existe, e o sinal não faz nada nele.
        return if process::is_child(pid) { 0 } else { -ESRCH };
    }
    match info.signal {
        0 => 0,
        SIGKILL => {
            if pid == self_pid() {
                process::die_by_signal(SIGKILL);
            }
            // SAFETY: processo da árvore; handle fechado em seguida.
            unsafe {
                let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
                if h.is_null() {
                    return -ESRCH;
                }
                let root = table().is_some_and(|t| t.root.load(SeqCst) == pid);
                TerminateProcess(h, process::code_by_signal(SIGKILL, root));
                CloseHandle(h);
            }
            0
        }
        SIGSTOP => {
            para(pid, SIGSTOP);
            0
        }
        SIGCONT => {
            proceed(pid);
            send_to(pid, info)
        }
        _ => send_to(pid, info),
    }
}

/// kill(pid, sinal): um processo, um grupo (0 ou -pgid) ou todos (-1).
pub fn kill(pid: i32, signal: u32) -> i64 {
    let info = Info::new(signal, SI_USER, self_pid());
    if pid > 0 {
        return real(pid as u32).map_or(-ESRCH, |r| send_signal(r, info));
    }
    let mut targets = pids();
    if pid == -1 {
        // Como no Linux, quem chama fica de fora.
        targets.retain(|&p| p != self_pid());
    } else {
        let g = if pid == 0 {
            group(self_pid()).unwrap_or(0)
        } else {
            pid.unsigned_abs()
        };
        targets.retain(|&p| group(p) == Some(g));
    }
    // O próprio processo por último: o sinal pode matá-lo.
    targets.sort_by_key(|&p| p == self_pid());
    let mut r = -ESRCH;
    for p in targets {
        if send_signal(p, info) == 0 {
            r = 0;
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_translation_is_cheap() {
        start();
        assert_eq!(virt(self_pid()), 1);
        assert_eq!(real(1), Some(self_pid()));
        // Mil processos que nasceram e morreram: o histórico continua traduzindo os últimos.
        for k in 0..1000u32 {
            register(100_000 + k, new_id());
        }
        let last = new_id() - 1;
        assert_eq!(virt(100_999), last);
        assert_eq!(real(last), Some(100_999));
        assert_eq!(virt(7), 0);
        let t = std::time::Instant::now();
        for _ in 0..10_000 {
            std::hint::black_box(virt(std::hint::black_box(100_500)));
        }
        let ns = t.elapsed().as_nanos() / 10_000;
        eprintln!("virt: {ns} ns por chamada");
        assert!(ns < 20_000, "{ns} ns");
    }
}
