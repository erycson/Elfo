//! Processos do convidado: fork/vfork/clone são o clone nativo do NT (`RtlCloneUserProcess`),
//! que copia o espaço de endereços inteiro em cópia-na-escrita. As views compartilhadas continuam
//! compartilhadas, e os handles (descritores, pipes) são herdados.

use crate::files::travas;
use crate::fsemu;
use crate::sinais::Info;
use crate::sys::errno::{ECHILD, EFAULT, EINVAL, ENOMEM, ENOSYS, EPERM, ERESTART};
use crate::{arvore, futex, mem, sinais, threads, trace};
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
    clona(flags, pilha, ptid, ctid, tls, None)
}

/// Fork que o convidado não vê (HEALTHCHECK): sem SIGCHLD, fora de `wait4`. Devolve 0 no filho,
/// que continua nesta thread, e o pid no pai, com o handle do filho em `h` (de quem chama).
pub fn clone_hidden(h: &mut HANDLE) -> i64 {
    clona(17, 0, 0, 0, 0, Some(h))
}

/// O processo terminou com saída 0 (e não por sinal)?
pub fn exited_ok(codigo: u32) -> bool {
    decodifica(codigo) == (0, 0)
}

/// The exit status as a shell shows it: the code, or 128 + signal.
pub fn guest_exit_code(codigo: u32) -> i32 {
    match decodifica(codigo) {
        (0, c) => c as i32,
        (s, _) => 128 + s as i32,
    }
}

fn clona(
    flags: u64,
    pilha: u64,
    ptid: u64,
    ctid: u64,
    tls: u64,
    oculto: Option<&mut HANDLE>,
) -> i64 {
    if flags & CLONE_THREAD != 0 {
        return -ENOSYS;
    }
    // O filho só tem esta thread: nenhuma outra pode estar segurando uma trava do loader.
    threads::para_mundo();
    // No AppContainer o filho precisa do canal próprio com o broker de arquivos.
    let canal = crate::hostfs::canal_do_filho();
    // O filho veria o arquivo sem o que o cache de volume ainda não gravou.
    crate::files::sobre::tudo_agora();
    crate::files::cache::desliga_global("fork");
    // Zera o slot antes: o filho herda o TEB como está.
    toma_pilha_nova();
    let base_fs = fsemu::base();
    let console = Console::atual();
    // A trava do temp FS cobre o clone e o registro do filho (a memória é criada antes dele).
    let temp_fs = crate::ram::comum::trava();
    herdar_handles();
    let pai = std::process::id();
    let vaga = arvore::reserva();
    let travado = crate::files::tem_travas()
        .then(travas::Aviso::novo)
        .flatten();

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
        crate::hostfs::no_filho(canal);
        fsemu::set_base(if flags & CLONE_SETTLS != 0 {
            tls
        } else {
            base_fs
        });
        console.reanexar(pai);
        if let Some(v) = vaga {
            arvore::nasceu(v, std::process::id(), pai);
        }
        // A trava é do pai: aqui não há o que soltar.
        std::mem::forget(temp_fs);
        threads::no_filho();
        crate::vizinhos::no_filho();
        futex::no_filho();
        crate::files::no_filho();
        crate::sysv::no_filho();
        travas::no_filho();
        if let Some(aviso) = travado {
            crate::files::herda_travas();
            aviso.avisa();
        }
        sinais::no_filho();
        // Por último: recolhe os sinais que o pai já mandou, que a limpeza acima apagaria.
        if let Some(v) = vaga {
            arvore::no_filho(v);
        }
        // Os filhos do pai são irmãos deste processo, não filhos.
        for f in filhos().drain(..) {
            // SAFETY: cópia herdada do handle, só deste processo.
            unsafe { CloseHandle(f.processo as HANDLE) };
        }
        if oculto.is_some() {
            return 0;
        }
        if flags & CLONE_CHILD_SETTID != 0 && ctid != 0 {
            // SAFETY: int do convidado.
            unsafe { mem::write(ctid, 4, u64::from(arvore::meu())) };
        }
        pede_pilha(pilha);
        return 0;
    }
    if st >= 0 {
        // Já na árvore antes de soltar o temp FS: o que for criado a partir daqui chega a ele.
        if let Some(v) = vaga {
            arvore::nasceu(v, info.pid as u32, pai);
        }
        crate::ram::pro_filho(info.pid as u32);
        crate::files::passa::pro_filho(info.pid as u32);
        crate::files::fifo::pro_filho(info.pid as u32);
        crate::files::inotify::pro_filho(info.pid as u32);
        crate::sysv::pro_filho(info.pid as u32);
    }
    drop(temp_fs);
    threads::retoma_mundo();
    crate::hostfs::solta_canal_do_filho(canal);
    if st < 0 {
        trace!("RtlCloneUserProcess falhou: {st:#x}");
        if let Some(v) = vaga {
            arvore::desiste(v);
        }
        return -ENOMEM;
    }
    // Antes de o convidado voltar a rodar aqui: o filho precisa ter assumido as travas herdadas.
    if let Some(aviso) = travado {
        aviso.espera(info.processo);
    }
    // SAFETY: handles devolvidos ao pai.
    unsafe { CloseHandle(info.thread) };
    if let Some(h) = oculto {
        *h = info.processo;
        return info.pid as i64;
    }
    let virtual_do_filho = match arvore::virt(info.pid as u32) {
        0 => info.pid as u32,
        v => v,
    };
    vigia(info.processo, info.pid as u32);
    filhos().push(Filho {
        pid: info.pid as u32,
        processo: info.processo as usize,
    });
    if flags & CLONE_PARENT_SETTID != 0 && ptid != 0 {
        // SAFETY: int do convidado.
        unsafe { mem::write(ptid, 4, u64::from(virtual_do_filho)) };
    }
    i64::from(virtual_do_filho)
}

/// Gera o SIGCHLD quando o filho terminar.
fn vigia(processo: HANDLE, pid: u32) {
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
            let mut codigo = 0;
            unsafe {
                WaitForSingleObject(h as HANDLE, INFINITE);
                GetExitCodeProcess(h as HANDLE, &mut codigo);
                CloseHandle(h as HANDLE);
            }
            let (sinal, saida) = decodifica(codigo);
            let (como, valor) = if sinal != 0 {
                (CLD_KILLED, sinal)
            } else {
                (CLD_EXITED, saida)
            };
            let mut info = Info::novo(sinais::SIGCHLD, como as i32, pid);
            info.valor = u64::from(valor);
            let _p = threads::porta_host();
            arvore::recebe();
            crate::ram::varre();
            if sinais::colhe_sozinho() {
                colhe_terminados();
                threads::acorda_todas();
            }
            sinais::envia(info);
        });
    if r.is_err() {
        trace!("sem thread para vigiar o filho: nao havera SIGCHLD");
    }
}

/// Tira da lista, sem contar a ninguém, os filhos que já terminaram.
fn colhe_terminados() {
    filhos().retain(|f| {
        let h = f.processo as HANDLE;
        // SAFETY: handle de processo da lista; fechado uma vez, ao sair dela.
        let saiu = unsafe { WaitForSingleObject(h, 0) } == WAIT_OBJECT_0;
        if saiu {
            unsafe { CloseHandle(h) };
        }
        !saiu
    });
}

/// `pid` é um filho ainda não colhido?
pub fn e_filho(pid: u32) -> bool {
    filhos().iter().any(|f| f.pid == pid)
}

/// Este processo faz parte de uma árvore de fork (pode dividir memória com outro).
pub fn tem_parentes() -> bool {
    CLONADO.load(Ordering::Relaxed) || !filhos().is_empty()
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
    crate::status::unregister();
    arvore::saiu();
    crate::files::fecha_soquetes();
    crate::files::sobre::tudo();
    crate::files::cache::ao_sair();
    crate::sysv::encerra();
    // Mapeamentos compartilhados com escrita precisam voltar para o arquivo antes de sair.
    crate::mm::flush_shared();
    // `build` de um Dockerfile: o que o RUN deixou na RAM vira a camada seguinte.
    if !CLONADO.load(Ordering::Relaxed)
        && let Some(p) = std::env::var_os("ELFO_DUMP")
    {
        let camada = crate::imagem::camada_de(&crate::files::despeja());
        if let Err(e) = std::fs::write(&p, camada) {
            eprintln!("[loader] ELFO_DUMP: {e}");
        }
    }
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
    // SIGKILL não deixa o processo arrumar nada: o cache de volume fica para a recuperação, e o
    // arquivo novo que ainda só estava na RAM se perde.
    if sinal == crate::sinais::SIGKILL {
        crate::files::sobre::abandona();
        crate::files::cache::abandona();
    }
    if CLONADO.load(Ordering::Relaxed) {
        termina(POR_SINAL | sinal)
    }
    termina(128 + sinal)
}

/// Código de saída do Windows para um processo morto de fora pelo sinal.
pub fn codigo_por_sinal(sinal: u32, raiz: bool) -> u32 {
    if raiz { 128 + sinal } else { POR_SINAL | sinal }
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

/// O que o wait pode contar.
struct Quer {
    terminados: bool,
    parados: bool,
    continuados: bool,
    nohang: bool,
    /// Tira o que contou (o zumbi deixa de existir).
    colhe: bool,
}

/// Filho que `serve` aceita e mudou de estado. `None` com WNOHANG.
fn espera(serve: impl Fn(u32) -> bool, q: Quer) -> Result<Option<Colhido>, i64> {
    loop {
        if sinais::colhe_sozinho() {
            colhe_terminados();
        }
        let handles: Vec<HANDLE> = {
            let mut lista = filhos();
            let candidatos: Vec<usize> =
                (0..lista.len()).filter(|&i| serve(lista[i].pid)).collect();
            if candidatos.is_empty() {
                return Err(-ECHILD);
            }
            for &i in &candidatos {
                let h = lista[i].processo as HANDLE;
                let pid = lista[i].pid;
                // SAFETY: handle de processo da lista.
                if q.terminados && unsafe { WaitForSingleObject(h, 0) } == WAIT_OBJECT_0 {
                    arvore::recebe();
                    let colhido = colher(pid, h);
                    if q.colhe {
                        lista.remove(i);
                        // SAFETY: ninguém mais usa o handle.
                        unsafe { CloseHandle(h) };
                    }
                    return Ok(Some(colhido));
                }
                if let Some(parou) = arvore::mudanca(pid, q.parados, q.continuados, q.colhe) {
                    return Ok(Some(Colhido {
                        pid,
                        estado: match parou {
                            Some(s) => Estado::Parado(s),
                            None => Estado::Continuado,
                        },
                        tempos: (0, 0),
                    }));
                }
            }
            candidatos
                .iter()
                .map(|&i| lista[i].processo as HANDLE)
                .collect()
        };
        if q.nohang {
            return Ok(None);
        }
        if threads::morrendo() || sinais::entrega() {
            return Err(-ERESTART);
        }
        let n = handles.len().min(63);
        // Com mais filhos não cabe numa espera só: volta a olhar todos de tempo em tempo.
        // Paradas não sinalizam o handle; o SIGCHLD acorda o evento, com uma folga de garantia.
        let ms = if handles.len() > n {
            10
        } else if q.parados || q.continuados {
            50
        } else {
            INFINITE
        };
        // O evento da thread acorda a espera quando chega um sinal.
        let mut alvos = handles[..n].to_vec();
        alvos.push(threads::evento());
        // SAFETY: handles válidos.
        threads::bloqueia(|| unsafe {
            WaitForMultipleObjects(alvos.len() as u32, alvos.as_ptr(), 0, ms)
        });
    }
}

#[derive(Clone, Copy)]
enum Estado {
    Saiu(u32),
    Morto(u32),
    Parado(u32),
    Continuado,
}

struct Colhido {
    pid: u32,
    estado: Estado,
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
        estado: if sinal != 0 {
            Estado::Morto(sinal)
        } else {
            Estado::Saiu(codigo)
        },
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

/// wait4(pid, status, options, rusage).
pub fn wait4(pid: u64, status: u64, opcoes: u64, rusage: u64) -> i64 {
    let alvo = pid as i32;
    let eu = std::process::id();
    let serve = |p: u32| match alvo {
        -1 => true,
        a if a > 0 => arvore::virt(p) == a as u32,
        // 0 é o próprio grupo; < -1, o grupo -pid. Sem registro (já morto) vale.
        a => {
            let g = if a == 0 {
                arvore::grupo(eu)
            } else {
                Some(a.unsigned_abs())
            };
            arvore::grupo(p).is_none_or(|x| Some(x) == g)
        }
    };
    let quer = Quer {
        terminados: true,
        parados: opcoes & WUNTRACED != 0,
        continuados: opcoes & WCONTINUED != 0,
        nohang: opcoes & WNOHANG != 0,
        colhe: true,
    };
    match espera(serve, quer) {
        Ok(Some(c)) => {
            if status != 0 {
                let v = match c.estado {
                    Estado::Saiu(codigo) => codigo << 8,
                    Estado::Morto(sinal) => sinal,
                    Estado::Parado(sinal) => sinal << 8 | 0x7f,
                    Estado::Continuado => 0xffff,
                };
                // SAFETY: int do convidado.
                unsafe { mem::write(status, 4, u64::from(v)) };
            }
            grava_rusage(rusage, c.tempos);
            i64::from(arvore::virt(c.pid))
        }
        Ok(None) => 0,
        Err(e) => e,
    }
}

/// waitid(idtype, id, siginfo, options, rusage).
/// process_vm_readv/writev entre os vetores de `local` (neste processo) e `remoto` (em `pid`).
pub fn copia_memoria(
    pid: u32,
    local: &[(u64, usize)],
    remoto: &[(u64, usize)],
    escreve: bool,
) -> i64 {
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
    let eu = unsafe { GetCurrentProcess() };
    let mut falhou = false;
    while i < local.len() && j < remoto.len() {
        let n = (local[i].1 - a).min(remoto[j].1 - b).min(buf.len());
        let (l, r) = (local[i].0 + a as u64, remoto[j].0 + b as u64);
        let ((de, de_h), (para, para_h)) = if escreve {
            ((l, eu), (r, h))
        } else {
            ((r, h), (l, eu))
        };
        let mut feito = 0;
        // SAFETY: o Windows confere os dois endereços; `buf` tem `n` bytes.
        let ok = n == 0
            || unsafe {
                ReadProcessMemory(de_h, de as _, buf.as_mut_ptr().cast(), n, &mut feito) != 0
                    && WriteProcessMemory(para_h, para as _, buf.as_ptr().cast(), n, &mut feito)
                        != 0
            };
        if !ok {
            falhou = true;
            break;
        }
        total += n;
        a += n;
        b += n;
        if a == local[i].1 {
            (i, a) = (i + 1, 0);
        }
        if b == remoto[j].1 {
            (j, b) = (j + 1, 0);
        }
    }
    // SAFETY: handle aberto acima.
    unsafe { CloseHandle(h) };
    if falhou && total == 0 {
        -EFAULT
    } else {
        total as i64
    }
}

pub fn waitid(tipo: u64, id: u64, info: u64, opcoes: u64, rusage: u64) -> i64 {
    // No waitid o 2 é WSTOPPED.
    if opcoes & (WEXITED | WUNTRACED | WCONTINUED) == 0 || !matches!(tipo, P_ALL | P_PID | P_PGID) {
        return -EINVAL;
    }
    if info == 0 {
        return -EFAULT;
    }
    let serve = |p: u32| match tipo {
        P_PID => arvore::virt(p) == id as u32,
        P_PGID => arvore::grupo(p).is_none_or(|g| g == id as u32),
        _ => true,
    };
    let quer = Quer {
        terminados: opcoes & WEXITED != 0,
        parados: opcoes & WUNTRACED != 0,
        continuados: opcoes & WCONTINUED != 0,
        nohang: opcoes & WNOHANG != 0,
        colhe: opcoes & WNOWAIT == 0,
    };
    let r = espera(serve, quer);
    // SAFETY: siginfo_t de 128 bytes do convidado.
    let b = unsafe { mem::slice_mut(info, 128) };
    match r {
        Ok(c) => {
            b.fill(0);
            if let Some(c) = c {
                let (como, valor) = match c.estado {
                    Estado::Saiu(codigo) => (CLD_EXITED, codigo),
                    Estado::Morto(sinal) => (CLD_KILLED, sinal),
                    Estado::Parado(sinal) => (CLD_STOPPED, sinal),
                    Estado::Continuado => (CLD_CONTINUED, sinais::SIGCONT),
                };
                let mut si = Info::novo(sinais::SIGCHLD, como as i32, c.pid);
                si.valor = u64::from(valor);
                b.copy_from_slice(&si.bytes());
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
