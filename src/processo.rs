//! Processos do convidado: fork/vfork/clone são o clone nativo do NT (`RtlCloneUserProcess`),
//! que copia o espaço de endereços inteiro em cópia-na-escrita. As views compartilhadas continuam
//! compartilhadas, e os handles (descritores, pipes) são herdados.

use crate::fsemu;
use crate::sys::errno::{ECHILD, EFAULT, EINVAL, ENOMEM, ENOSYS, ERESTART, ESRCH};
use crate::{futex, mem, sinais, threads, trace};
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
use windows_sys::Win32::System::Threading::{
    ExitProcess, GetCurrentProcess, GetExitCodeProcess, GetProcessTimes, INFINITE, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION, TerminateProcess, TlsAlloc, WaitForMultipleObjects,
    WaitForSingleObject,
};

const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
const CLONE_SETTLS: u64 = 0x0008_0000;
const CLONE_THREAD: u64 = 0x0001_0000;
const CLONE_CHILD_SETTID: u64 = 0x0100_0000;

const WNOHANG: u64 = 1;
const WEXITED: u64 = 4;
const WNOWAIT: u64 = 0x0100_0000;
const P_ALL: u64 = 0;
const P_PID: u64 = 1;
const P_PGID: u64 = 2;
const SIGCHLD: u32 = 17;
const CLD_EXITED: u32 = 1;
const CLD_KILLED: u32 = 2;

/// Marca, no código de saída do Windows, a morte por sinal (o número fica no byte baixo).
const POR_SINAL: u32 = 0xE1F0_0000;
const STATUS_PROCESS_CLONED: i32 = 0x129;
const INHERIT_HANDLES: u32 = 2;
const PROCESS_HANDLE_INFORMATION: i32 = 51;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;

#[repr(C)]
struct InfoClone {
    len: u32,
    processo: HANDLE,
    thread: HANDLE,
    pid: usize,
    tid: usize,
    imagem: [u8; 128],
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlCloneUserProcess(
        flags: u32,
        processo_sd: *const c_void,
        thread_sd: *const c_void,
        porta_debug: HANDLE,
        info: *mut InfoClone,
    ) -> i32;
}

struct Filho {
    pid: u32,
    processo: usize,
}

static FILHOS: Mutex<Vec<Filho>> = Mutex::new(Vec::new());
/// Este processo nasceu de um fork. Ele não está registrado no CSRSS, então sai pelo NT.
static CLONADO: AtomicBool = AtomicBool::new(false);

fn filhos() -> std::sync::MutexGuard<'static, Vec<Filho>> {
    FILHOS.lock().expect("mutex de filhos envenenado")
}

/// Deslocamento no TEB da pilha pedida pelo clone: o trampolim troca o rsp quando não é zero.
pub fn teb_pilha_nova() -> u32 {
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
pub fn toma_pilha_nova() -> u64 {
    let off = u64::from(teb_pilha_nova());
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

fn pede_pilha(sp: u64) {
    let off = u64::from(teb_pilha_nova());
    // SAFETY: o slot de TLS é do loader.
    unsafe {
        std::arch::asm!("mov qword ptr gs:[{o}], {v}", o = in(reg) off, v = in(reg) sp,
            options(nostack, preserves_flags));
    }
}

/// fork, vfork e clone sem CLONE_THREAD. `pilha` != 0 é o rsp do filho.
pub fn clone(flags: u64, pilha: u64, ptid: u64, ctid: u64, tls: u64) -> i64 {
    if flags & CLONE_THREAD != 0 {
        return -ENOSYS;
    }
    // O filho só tem esta thread: nenhuma outra pode estar segurando uma trava do loader.
    threads::para_mundo();
    // Zera o slot antes: o filho herda o TEB como está.
    toma_pilha_nova();
    let base_fs = fsemu::base();
    let console = Console::atual();
    herdar_handles();
    let pai = std::process::id();

    let mut info = InfoClone {
        len: size_of::<InfoClone>() as u32,
        processo: ptr::null_mut(),
        thread: ptr::null_mut(),
        pid: 0,
        tid: 0,
        imagem: [0; 128],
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
        CLONADO.store(true, Ordering::Relaxed);
        fsemu::set_base(if flags & CLONE_SETTLS != 0 {
            tls
        } else {
            base_fs
        });
        console.reanexar(pai);
        threads::no_filho();
        futex::no_filho();
        crate::files::no_filho();
        sinais::no_filho();
        // Os filhos do pai são irmãos deste processo, não filhos.
        for f in filhos().drain(..) {
            // SAFETY: cópia herdada do handle, só deste processo.
            unsafe { CloseHandle(f.processo as HANDLE) };
        }
        if flags & CLONE_CHILD_SETTID != 0 && ctid != 0 {
            // SAFETY: int do convidado.
            unsafe { mem::write(ctid, 4, u64::from(std::process::id())) };
        }
        pede_pilha(pilha);
        return 0;
    }
    threads::retoma_mundo();
    if st < 0 {
        trace!("RtlCloneUserProcess falhou: {st:#x}");
        return -ENOMEM;
    }
    // SAFETY: handles devolvidos ao pai.
    unsafe { CloseHandle(info.thread) };
    vigia(info.processo);
    filhos().push(Filho {
        pid: info.pid as u32,
        processo: info.processo as usize,
    });
    if flags & CLONE_PARENT_SETTID != 0 && ptid != 0 {
        // SAFETY: int do convidado.
        unsafe { mem::write(ptid, 4, info.pid as u64) };
    }
    info.pid as i64
}

/// Gera o SIGCHLD quando o filho terminar.
fn vigia(processo: HANDLE) {
    let mut copia: HANDLE = ptr::null_mut();
    // SAFETY: duplica o handle para a thread ter o seu, independente de quem colhe o filho.
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            processo,
            GetCurrentProcess(),
            &mut copia,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if ok == 0 {
        return;
    }
    let h = copia as usize;
    let r = std::thread::Builder::new()
        .stack_size(64 << 10)
        .spawn(move || {
            // SAFETY: handle exclusivo desta thread.
            unsafe {
                WaitForSingleObject(h as HANDLE, INFINITE);
                CloseHandle(h as HANDLE);
            }
            sinais::envia(sinais::SIGCHLD);
        });
    if r.is_err() {
        trace!("sem thread para vigiar o filho: nao havera SIGCHLD");
    }
}

/// Este processo faz parte de uma árvore de fork (pode dividir memória com outro).
pub fn tem_parentes() -> bool {
    CLONADO.load(Ordering::Relaxed) || !filhos().is_empty()
}

pub fn existe(pid: u32) -> bool {
    if filhos().iter().any(|f| f.pid == pid) {
        return true;
    }
    // SAFETY: abre só para saber se existe.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return false;
        }
        CloseHandle(h);
    }
    true
}

/// Mata um filho como o sinal faria.
pub fn mata(pid: u32, sinal: u32) -> i64 {
    let lista = filhos();
    let Some(f) = lista.iter().find(|f| f.pid == pid) else {
        return -ESRCH;
    };
    // SAFETY: handle de processo da lista.
    unsafe { TerminateProcess(f.processo as HANDLE, POR_SINAL | sinal) };
    0
}

/// O clone herda só os handles herdáveis: o fork do Linux herda todos.
fn herdar_handles() {
    let mut buf = vec![0u64; 1024];
    loop {
        let mut usado = 0;
        // SAFETY: buffer gravável do tamanho informado; -1 é o próprio processo.
        let st = unsafe {
            NtQueryInformationProcess(
                GetCurrentProcess(),
                PROCESS_HANDLE_INFORMATION,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
                &mut usado,
            )
        };
        if st == STATUS_INFO_LENGTH_MISMATCH {
            let n = (usado as usize / 8 + 512).max(buf.len() * 2);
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

const PADROES: [STD_HANDLE; 3] = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];

/// Quais dos handles padrão são o console. O clone não está ligado ao console e precisa se
/// reanexar a ele.
struct Console {
    handles: [HANDLE; 3],
    console: [bool; 3],
}

impl Console {
    fn atual() -> Console {
        // SAFETY: sem pré-condições.
        let handles = PADROES.map(|id| unsafe { GetStdHandle(id) });
        let console = handles.map(|h| {
            let mut modo = 0;
            // SAFETY: handle qualquer; falha se não for console.
            unsafe { GetConsoleMode(h, &mut modo) != 0 }
        });
        Console { handles, console }
    }

    fn reanexar(&self, pai: u32) {
        if !self.console.contains(&true) {
            return;
        }
        // SAFETY: troca o console do próprio processo.
        unsafe {
            FreeConsole();
            if AttachConsole(pai) == 0 {
                return;
            }
        }
        for (i, id) in PADROES.into_iter().enumerate() {
            let h = if self.console[i] {
                let nome: Vec<u16> = if i == 0 { "CONIN$\0" } else { "CONOUT$\0" }
                    .encode_utf16()
                    .collect();
                // SAFETY: nome terminado em NUL.
                unsafe {
                    CreateFileW(
                        nome.as_ptr(),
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
fn termina(codigo: u32) -> ! {
    crate::files::fecha_soquetes();
    // Mapeamentos compartilhados com escrita precisam voltar para o arquivo antes de sair.
    crate::mm::flush_shared();
    // SAFETY: encerra o processo inteiro; não há estado a preservar.
    unsafe {
        if CLONADO.load(Ordering::Relaxed) {
            TerminateProcess(GetCurrentProcess(), codigo);
        }
        ExitProcess(codigo)
    }
}

/// exit / exit_group.
pub fn sair(codigo: u64) -> ! {
    termina(codigo as u32 & 0xff)
}

/// Morte por sinal. O processo raiz sai com 128+sinal, como um shell mostraria.
pub fn morrer_por_sinal(sinal: u32) -> ! {
    if CLONADO.load(Ordering::Relaxed) {
        termina(POR_SINAL | sinal)
    }
    termina(128 + sinal)
}

/// Estado no formato do wait: (sinal ou 0, código de saída).
fn decodifica(codigo: u32) -> (u32, u32) {
    if codigo & 0xFFFF_FF00 == POR_SINAL {
        return (codigo & 0x7f, 0);
    }
    match codigo {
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

/// Filho terminado que `serve` aceita: (pid, código do Windows, handle). `None` com WNOHANG.
/// `colhe` tira o filho da lista (o zumbi deixa de existir).
fn espera(serve: impl Fn(u32) -> bool, nohang: bool, colhe: bool) -> Result<Option<Colhido>, i64> {
    loop {
        let handles: Vec<HANDLE> = {
            let mut lista = filhos();
            let candidatos: Vec<usize> = (0..lista.len()).filter(|&i| serve(lista[i].pid)).collect();
            if candidatos.is_empty() {
                return Err(-ECHILD);
            }
            for &i in &candidatos {
                let h = lista[i].processo as HANDLE;
                // SAFETY: handle de processo da lista.
                if unsafe { WaitForSingleObject(h, 0) } == WAIT_OBJECT_0 {
                    let pid = lista[i].pid;
                    let colhido = colher(pid, h);
                    if colhe {
                        lista.remove(i);
                        // SAFETY: ninguém mais usa o handle.
                        unsafe { CloseHandle(h) };
                    }
                    return Ok(Some(colhido));
                }
            }
            candidatos
                .iter()
                .map(|&i| lista[i].processo as HANDLE)
                .collect()
        };
        if nohang {
            return Ok(None);
        }
        if threads::morrendo() || sinais::pendente() {
            return Err(-ERESTART);
        }
        let n = handles.len().min(63);
        // Com mais filhos não cabe numa espera só: volta a olhar todos de tempo em tempo.
        let ms = if handles.len() > n { 10 } else { INFINITE };
        // O evento da thread acorda a espera quando chega um sinal.
        let mut alvos = handles[..n].to_vec();
        alvos.push(threads::evento());
        // SAFETY: handles válidos.
        threads::bloqueia(|| unsafe {
            WaitForMultipleObjects(alvos.len() as u32, alvos.as_ptr(), 0, ms)
        });
    }
}

struct Colhido {
    pid: u32,
    sinal: u32,
    codigo: u32,
    /// (usuário, sistema) em unidades de 100 ns.
    tempos: (u64, u64),
}

fn colher(pid: u32, h: HANDLE) -> Colhido {
    let mut bruto = 0;
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut c, mut s, mut k, mut u) = (zero, zero, zero, zero);
    // SAFETY: handle de processo terminado e ponteiros de saída válidos.
    unsafe {
        GetExitCodeProcess(h, &mut bruto);
        GetProcessTimes(h, &mut c, &mut s, &mut k, &mut u);
    }
    let t = |f: FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
    let (sinal, codigo) = decodifica(bruto);
    Colhido {
        pid,
        sinal,
        codigo,
        tempos: (t(u), t(k)),
    }
}

/// struct rusage: só os dois tempos de CPU são conhecidos.
fn grava_rusage(end: u64, tempos: (u64, u64)) {
    if end == 0 {
        return;
    }
    // SAFETY: struct rusage de 144 bytes do convidado.
    let b = unsafe { mem::slice_mut(end, 144) };
    b.fill(0);
    for (i, t) in [tempos.0, tempos.1].into_iter().enumerate() {
        b[16 * i..16 * i + 8].copy_from_slice(&(t / 10_000_000).to_le_bytes());
        b[16 * i + 8..16 * i + 16].copy_from_slice(&(t % 10_000_000 / 10).to_le_bytes());
    }
}

/// wait4(pid, status, options, rusage). Sem grupos de processos: 0 e < -1 valem qualquer filho.
pub fn wait4(pid: u64, status: u64, opcoes: u64, rusage: u64) -> i64 {
    let alvo = pid as i32;
    let serve = |p: u32| alvo <= 0 || p == alvo as u32;
    match espera(serve, opcoes & WNOHANG != 0, true) {
        Ok(Some(c)) => {
            if status != 0 {
                let v = if c.sinal != 0 { c.sinal } else { c.codigo << 8 };
                // SAFETY: int do convidado.
                unsafe { mem::write(status, 4, u64::from(v)) };
            }
            grava_rusage(rusage, c.tempos);
            i64::from(c.pid)
        }
        Ok(None) => 0,
        Err(e) => e,
    }
}

/// waitid(idtype, id, siginfo, options, rusage).
pub fn waitid(tipo: u64, id: u64, info: u64, opcoes: u64, rusage: u64) -> i64 {
    if opcoes & WEXITED == 0 || !matches!(tipo, P_ALL | P_PID | P_PGID) {
        return -EINVAL;
    }
    if info == 0 {
        return -EFAULT;
    }
    let serve = |p: u32| tipo != P_PID || p == id as u32;
    let r = espera(serve, opcoes & WNOHANG != 0, opcoes & WNOWAIT == 0);
    // SAFETY: siginfo_t de 128 bytes do convidado.
    let b = unsafe { mem::slice_mut(info, 128) };
    match r {
        Ok(c) => {
            b.fill(0);
            if let Some(c) = c {
                let (como, valor) = if c.sinal != 0 {
                    (CLD_KILLED, c.sinal)
                } else {
                    (CLD_EXITED, c.codigo)
                };
                for (off, v) in [(0, SIGCHLD), (8, como), (16, c.pid), (24, valor)] {
                    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
                }
                grava_rusage(rusage, c.tempos);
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
    fn codigo_do_windows_vira_sinal_ou_saida() {
        assert_eq!(decodifica(3), (0, 3));
        assert_eq!(decodifica(0x103), (0, 3));
        assert_eq!(decodifica(POR_SINAL | 13), (13, 0));
        assert_eq!(decodifica(0xC000_0005), (11, 0));
    }
}
