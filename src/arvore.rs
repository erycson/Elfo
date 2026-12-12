//! A árvore de processos do convidado: uma tabela numa seção de memória compartilhada, herdada
//! pelo fork. Só quem está nela existe para o programa. Guarda pai, grupo, sessão, parada e os
//! sinais mandados de um processo para outro (cada processo tem um evento que os anuncia).

use crate::sinais::{self, Info, SIGCONT, SIGHUP, SIGINT, SIGKILL, SIGQUIT, SIGSTOP, SIGTERM};
use crate::sys::errno::{EPERM, ESRCH};
use crate::{processo, threads};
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

const VAGAS: usize = 1024;
const HISTORICO: usize = 4096;
/// Como o `pid_max` do Linux: os pids virtuais dão a volta aqui.
const PID_MAX: u32 = 4_194_304;
const SI_USER: i32 = 0;
const EVENT_MODIFY_STATE: u32 = 2;
/// Bit de `parada`: voltou a rodar e o pai ainda não soube.
const CONTINUOU: u32 = 0x100;

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtSuspendProcess(processo: HANDLE) -> i32;
    fn NtResumeProcess(processo: HANDLE) -> i32;
}

struct Vaga {
    pid: AtomicU32,
    /// pid que o convidado enxerga (1 para o primeiro processo, 2, 3… para os filhos).
    vpid: AtomicU32,
    ppid: AtomicU32,
    pgid: AtomicU32,
    sid: AtomicU32,
    /// Sinal que parou o processo (0 = rodando), `| 0x200` já informado ao pai, ou CONTINUOU.
    parada: AtomicU32,
    /// Há aviso de fila de mensagens (`mq_notify` com thread) para este processo entregar.
    aviso_mq: AtomicU32,
    pendentes: AtomicU64,
    remetente: [AtomicU32; 65],
    codigo: [AtomicU32; 65],
    valor: [AtomicU64; 65],
}

#[repr(C)]
struct Tabela {
    raiz: AtomicU32,
    /// Último pid virtual distribuído (processos e threads).
    proximo: AtomicU32,
    /// Pares (pid real << 32 | pid virtual) dos processos que já nasceram, indexados pelo pid
    /// virtual: sobrevive à vaga, para o pid de um filho já morto ainda ser traduzido.
    historico: [AtomicU64; HISTORICO],
    vagas: [Vaga; VAGAS],
}

static TABELA: AtomicPtr<Tabela> = AtomicPtr::new(std::ptr::null_mut());
static MINHA: AtomicUsize = AtomicUsize::new(0);
static EVENTO: AtomicUsize = AtomicUsize::new(0);
/// pid virtual deste processo (0 até a tabela existir).
static MEU_VIRTUAL: AtomicU32 = AtomicU32::new(0);

fn tabela() -> Option<&'static Tabela> {
    // SAFETY: view mapeada em `inicia`, nunca desfeita; só atômicos.
    unsafe { TABELA.load(SeqCst).as_ref() }
}

fn eu() -> u32 {
    std::process::id()
}

fn nome_evento(raiz: u32, pid: u32) -> Vec<u16> {
    format!("Local\\elfo-{raiz}-{pid}\0")
        .encode_utf16()
        .collect()
}

/// No processo inicial: cria a tabela com ele como líder do próprio grupo.
pub fn inicia() {
    // SAFETY: seção anônima do tamanho da tabela; páginas zeradas são uma tabela vazia.
    let base = unsafe {
        let h = CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            PAGE_READWRITE,
            0,
            size_of::<Tabela>() as u32,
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
    TABELA.store(base.cast(), SeqCst);
    let t = tabela().expect("tabela recém-mapeada");
    t.raiz.store(eu(), SeqCst);
    let v = &t.vagas[0];
    v.pid.store(eu(), SeqCst);
    v.vpid.store(1, SeqCst);
    v.ppid.store(1, SeqCst);
    v.pgid.store(1, SeqCst);
    v.sid.store(1, SeqCst);
    t.proximo.store(1, SeqCst);
    registra(eu(), 1);
    MEU_VIRTUAL.store(1, SeqCst);
    escuta();
}

/// Próximo pid (ou tid) virtual: o do processo que nasce ou o de uma thread nova.
pub fn novo_id() -> u32 {
    let Some(t) = tabela() else {
        return eu();
    };
    let n = t.proximo.fetch_add(1, SeqCst).wrapping_add(1);
    (n.wrapping_sub(2)) % (PID_MAX - 2) + 2
}

fn registra(real: u32, virt: u32) {
    if let Some(t) = tabela() {
        t.historico[virt as usize % HISTORICO]
            .store(u64::from(real) << 32 | u64::from(virt), SeqCst);
    }
}

/// O pid que o convidado vê para o processo Windows `real`; 0 se não é do convidado.
pub fn virt(real: u32) -> u32 {
    let Some(t) = tabela() else { return real };
    if real == eu() {
        return meu();
    }
    // Se o Windows reaproveitou o pid, vale o par mais novo.
    t.historico
        .iter()
        .map(|h| h.load(SeqCst))
        .filter(|&h| (h >> 32) as u32 == real)
        .map(|h| h as u32)
        .max()
        .unwrap_or(0)
}

/// O processo Windows do pid `virt` que o convidado usa; `None` se nunca existiu.
pub fn real(virt: u32) -> Option<u32> {
    let Some(t) = tabela() else { return Some(virt) };
    let h = t.historico[virt as usize % HISTORICO].load(SeqCst);
    (virt != 0 && h as u32 == virt).then_some((h >> 32) as u32)
}

/// O pid deste processo, como o convidado o vê.
pub fn meu() -> u32 {
    match MEU_VIRTUAL.load(SeqCst) {
        0 => eu(),
        v => v,
    }
}

/// Cria o evento do processo e a thread que traz os sinais dos outros; liga o console.
fn escuta() {
    let Some(t) = tabela() else { return };
    // SAFETY: nome terminado em NUL; evento de reset automático.
    let e = unsafe {
        CreateEventW(
            std::ptr::null(),
            0,
            0,
            nome_evento(t.raiz.load(SeqCst), eu()).as_ptr(),
        )
    };
    EVENTO.store(e as usize, SeqCst);
    let r = std::thread::Builder::new()
        .stack_size(64 << 10)
        .spawn(move || {
            let e = EVENTO.load(SeqCst) as HANDLE;
            loop {
                // SAFETY: evento do processo.
                if unsafe { WaitForSingleObject(e, INFINITE) } != WAIT_OBJECT_0 {
                    return;
                }
                let _p = threads::porta_host();
                recebe();
            }
        });
    if r.is_err() {
        crate::trace!("sem thread para receber sinais de outros processos");
    }
    // SAFETY: função com a assinatura do handler de console.
    unsafe { SetConsoleCtrlHandler(Some(console), 1) };
}

unsafe extern "system" fn console(evento: u32) -> BOOL {
    let sinal = match evento {
        CTRL_C_EVENT => SIGINT,
        CTRL_BREAK_EVENT => SIGQUIT,
        CTRL_CLOSE_EVENT => SIGHUP,
        _ => SIGTERM,
    };
    let _p = threads::porta_host();
    sinais::envia(Info::novo(sinal, 128, 0));
    1
}

/// Quem estiver passando os sinais da vaga para a fila: o próximo espera terminar.
static RECEBENDO: Mutex<()> = Mutex::new(());

/// Passa os sinais deixados na vaga deste processo para a fila dele. Também chamada antes de
/// contar o fim de um filho: o que ele mandou antes de sair chega antes, como no Linux.
pub fn recebe() {
    let Some(t) = tabela() else { return };
    recebe_sinais(t);
    if t.vagas[MINHA.load(SeqCst)].aviso_mq.swap(0, SeqCst) != 0 {
        crate::sysv::entrega_avisos_mq();
    }
}

/// Acorda o processo `pid` para entregar os avisos de `mq_notify` dele.
pub fn avisa_mq(pid: u32) {
    let Some(t) = tabela() else { return };
    let Some(v) = vaga(pid) else { return };
    v.aviso_mq.store(1, SeqCst);
    // SAFETY: abre o evento do destino, sinaliza e fecha.
    unsafe {
        let nome = nome_evento(t.raiz.load(SeqCst), pid);
        let e = OpenEventW(EVENT_MODIFY_STATE, 0, nome.as_ptr());
        if !e.is_null() {
            SetEvent(e);
            CloseHandle(e);
        }
    }
}

fn recebe_sinais(t: &Tabela) {
    let _um = RECEBENDO.lock().expect("mutex de recepção envenenado");
    let v = &t.vagas[MINHA.load(SeqCst)];
    let mut bits = v.pendentes.swap(0, SeqCst);
    while bits != 0 {
        let sinal = bits.trailing_zeros() + 1;
        bits &= bits - 1;
        let i = sinal as usize;
        sinais::envia(Info {
            sinal,
            codigo: v.codigo[i].load(SeqCst) as i32,
            pid: v.remetente[i].load(SeqCst),
            valor: v.valor[i].load(SeqCst),
        });
    }
}

fn vivo(pid: u32) -> bool {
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

fn vaga(pid: u32) -> Option<&'static Vaga> {
    let t = tabela()?;
    let v = t.vagas.iter().find(|v| v.pid.load(SeqCst) == pid)?;
    // Quem caiu sem avisar libera a vaga aqui.
    if pid != eu() && !vivo(pid) {
        v.pid.store(0, SeqCst);
        return None;
    }
    Some(v)
}

/// Antes do fork: uma vaga para o filho (marcada com `u32::MAX` até ele ter pid).
pub fn reserva() -> Option<usize> {
    let t = tabela()?;
    let livre = |v: &Vaga| v.pid.compare_exchange(0, u32::MAX, SeqCst, SeqCst).is_ok();
    // Sinais deixados para quem usou a vaga antes não passam para o filho.
    let limpa = |i: usize| {
        t.vagas[i].pendentes.store(0, SeqCst);
        i
    };
    let numera = |i: usize| {
        t.vagas[i].vpid.store(novo_id(), SeqCst);
        i
    };
    if let Some(i) = t.vagas.iter().position(livre) {
        return Some(numera(limpa(i)));
    }
    for v in &t.vagas {
        let pid = v.pid.load(SeqCst);
        if pid != u32::MAX && !vivo(pid) {
            v.pid.store(0, SeqCst);
        }
    }
    t.vagas.iter().position(livre).map(limpa).map(numera)
}

/// Preenche a vaga do filho; pai e filho chamam, com os mesmos valores.
pub fn nasceu(i: usize, filho: u32, pai: u32) {
    let (Some(t), Some(p)) = (tabela(), vaga(pai)) else {
        return;
    };
    let v = &t.vagas[i];
    if v.ppid.swap(pai, SeqCst) != pai || v.pid.load(SeqCst) == u32::MAX {
        v.pgid.store(p.pgid.load(SeqCst), SeqCst);
        v.sid.store(p.sid.load(SeqCst), SeqCst);
        v.parada.store(0, SeqCst);
        v.aviso_mq.store(0, SeqCst);
        v.pid.store(filho, SeqCst);
    }
    registra(filho, v.vpid.load(SeqCst));
}

pub fn desiste(i: usize) {
    if let Some(t) = tabela() {
        t.vagas[i].pid.store(0, SeqCst);
    }
}

/// No filho do fork: passa a usar a vaga reservada.
pub fn no_filho(i: usize) {
    // SAFETY: handle herdado do evento do pai.
    unsafe { CloseHandle(EVENTO.swap(0, SeqCst) as HANDLE) };
    MINHA.store(i, SeqCst);
    if let Some(t) = tabela() {
        MEU_VIRTUAL.store(t.vagas[i].vpid.load(SeqCst), SeqCst);
    }
    escuta();
    // Sinais que chegaram antes de o evento existir.
    recebe();
}

/// Na saída do processo.
pub fn saiu() {
    if let Some(t) = tabela() {
        let v = &t.vagas[MINHA.load(SeqCst)];
        let _ = v.pid.compare_exchange(eu(), 0, SeqCst, SeqCst);
    }
}

/// O pid do processo que começou a árvore.
pub fn raiz() -> u32 {
    tabela().map_or_else(eu, |t| t.raiz.load(SeqCst))
}

pub fn existe(pid: u32) -> bool {
    vaga(pid).is_some()
}

pub fn pids() -> Vec<u32> {
    tabela().map_or_else(Vec::new, |t| {
        t.vagas
            .iter()
            .map(|v| v.pid.load(SeqCst))
            .filter(|&p| p != 0 && p != u32::MAX)
            .filter(|&p| vaga(p).is_some())
            .collect()
    })
}

/// Pai do processo (real); 1 se ele já terminou.
fn ppid_real(pid: u32) -> u32 {
    let p = vaga(pid).map_or(1, |v| v.ppid.load(SeqCst));
    if p != 1 && vaga(p).is_none() { 1 } else { p }
}

/// Pai do processo, no pid do convidado: 0 para o primeiro processo (que não tem pai dentro do
/// contêiner) e 1 quando o pai já terminou.
pub fn ppid(pid: u32) -> u32 {
    if pid == raiz() {
        return 0;
    }
    match ppid_real(pid) {
        1 => 1,
        p => virt(p).max(1),
    }
}

pub fn grupo(pid: u32) -> Option<u32> {
    vaga(pid).map(|v| v.pgid.load(SeqCst))
}

pub fn sessao(pid: u32) -> Option<u32> {
    vaga(pid).map(|v| v.sid.load(SeqCst))
}

/// setpgid(pid, pgid): o próprio processo ou um filho.
pub fn define_grupo(pid: u32, pgid: u32) -> i64 {
    let pid = if pid == 0 { meu() } else { pid };
    let pgid = if pgid == 0 { pid } else { pgid };
    let Some(real) = real(pid) else { return -ESRCH };
    let Some(v) = vaga(real) else { return -ESRCH };
    if real != eu() && v.ppid.load(SeqCst) != eu() {
        return -ESRCH;
    }
    if v.sid.load(SeqCst) == pid {
        return -EPERM;
    }
    v.pgid.store(pgid, SeqCst);
    0
}

pub fn nova_sessao() -> i64 {
    let Some(v) = vaga(eu()) else {
        return i64::from(meu());
    };
    if v.pgid.load(SeqCst) == meu() {
        return -EPERM;
    }
    v.pgid.store(meu(), SeqCst);
    v.sid.store(meu(), SeqCst);
    i64::from(meu())
}

/// Parada (SIGSTOP e afins) do próprio processo ou de outro: o pai é avisado e o processo
/// suspenso.
pub fn para(pid: u32, sinal: u32) {
    let Some(v) = vaga(pid) else { return };
    v.parada.store(sinal, SeqCst);
    manda(v.ppid.load(SeqCst), Info::novo(sinais::SIGCHLD, 5, pid));
    // SAFETY: handle aberto e fechado aqui.
    unsafe {
        let h = OpenProcess(PROCESS_SUSPEND_RESUME, 0, pid);
        if !h.is_null() {
            NtSuspendProcess(h);
            CloseHandle(h);
        }
    }
}

fn continua(pid: u32) {
    let Some(v) = vaga(pid) else { return };
    if v.parada.load(SeqCst) & !CONTINUOU == 0 {
        return;
    }
    v.parada.store(CONTINUOU, SeqCst);
    // SAFETY: handle aberto e fechado aqui.
    unsafe {
        let h = OpenProcess(PROCESS_SUSPEND_RESUME, 0, pid);
        if !h.is_null() {
            NtResumeProcess(h);
            CloseHandle(h);
        }
    }
    manda(v.ppid.load(SeqCst), Info::novo(sinais::SIGCHLD, 6, pid));
}

/// Mudança de estado que o wait ainda não viu: o sinal de parada, ou None se continuou.
pub fn mudanca(pid: u32, paradas: bool, continuadas: bool, consome: bool) -> Option<Option<u32>> {
    const VISTO: u32 = 0x200;
    let v = vaga(pid)?;
    let e = v.parada.load(SeqCst);
    if paradas && e != 0 && e & (CONTINUOU | VISTO) == 0 {
        if consome {
            v.parada.store(e | VISTO, SeqCst);
        }
        return Some(Some(e));
    }
    if continuadas && e == CONTINUOU {
        if consome {
            v.parada.store(0, SeqCst);
        }
        return Some(None);
    }
    None
}

/// Entrega `info` a outro processo da árvore (ou a este).
fn manda(pid: u32, info: Info) -> i64 {
    if pid == eu() {
        if info.sinal != 0 {
            sinais::envia(info);
        }
        return 0;
    }
    let Some(v) = vaga(pid) else { return -ESRCH };
    let Some(t) = tabela() else { return -ESRCH };
    let i = info.sinal as usize;
    v.codigo[i].store(info.codigo as u32, SeqCst);
    v.remetente[i].store(info.pid, SeqCst);
    v.valor[i].store(info.valor, SeqCst);
    v.pendentes.fetch_or(1 << (info.sinal - 1), SeqCst);
    // SAFETY: abre o evento do destino, sinaliza e fecha.
    unsafe {
        let nome = nome_evento(t.raiz.load(SeqCst), pid);
        let e = OpenEventW(EVENT_MODIFY_STATE, 0, nome.as_ptr());
        if !e.is_null() {
            SetEvent(e);
            CloseHandle(e);
        }
    }
    0
}

/// Um sinal para o processo `pid`, com os efeitos que não passam pelo programa (matar, parar,
/// continuar). `info.sinal` 0 só consulta.
pub fn sinaliza(pid: u32, info: Info) -> i64 {
    if !existe(pid) {
        // Um filho morto e ainda não colhido existe, e o sinal não faz nada nele.
        return if processo::e_filho(pid) { 0 } else { -ESRCH };
    }
    match info.sinal {
        0 => 0,
        SIGKILL => {
            if pid == eu() {
                processo::morrer_por_sinal(SIGKILL);
            }
            // SAFETY: processo da árvore; handle fechado em seguida.
            unsafe {
                let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
                if h.is_null() {
                    return -ESRCH;
                }
                let raiz = tabela().is_some_and(|t| t.raiz.load(SeqCst) == pid);
                TerminateProcess(h, processo::codigo_por_sinal(SIGKILL, raiz));
                CloseHandle(h);
            }
            0
        }
        SIGSTOP => {
            para(pid, SIGSTOP);
            0
        }
        SIGCONT => {
            continua(pid);
            manda(pid, info)
        }
        _ => manda(pid, info),
    }
}

/// kill(pid, sinal): um processo, um grupo (0 ou -pgid) ou todos (-1).
pub fn kill(pid: i32, sinal: u32) -> i64 {
    let info = Info::novo(sinal, SI_USER, eu());
    if pid > 0 {
        return real(pid as u32).map_or(-ESRCH, |r| sinaliza(r, info));
    }
    let mut alvos = pids();
    if pid == -1 {
        // Como no Linux, quem chama fica de fora.
        alvos.retain(|&p| p != eu());
    } else {
        let g = if pid == 0 {
            grupo(eu()).unwrap_or(0)
        } else {
            pid.unsigned_abs()
        };
        alvos.retain(|&p| grupo(p) == Some(g));
    }
    // O próprio processo por último: o sinal pode matá-lo.
    alvos.sort_by_key(|&p| p == eu());
    let mut r = -ESRCH;
    for p in alvos {
        if sinaliza(p, info) == 0 {
            r = 0;
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traducao_de_pid_e_barata() {
        inicia();
        assert_eq!(virt(eu()), 1);
        assert_eq!(real(1), Some(eu()));
        // Mil processos que nasceram e morreram: o histórico continua traduzindo os últimos.
        for k in 0..1000u32 {
            registra(100_000 + k, novo_id());
        }
        let ultimo = novo_id() - 1;
        assert_eq!(virt(100_999), ultimo);
        assert_eq!(real(ultimo), Some(100_999));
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
