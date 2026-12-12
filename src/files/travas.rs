//! Travas de arquivo do Linux: `fcntl` (de registro, POSIX e OFD) e `flock`. O Windows não tem
//! essa semântica (a trava de bytes dele é obrigatória e é do processo), então a tabela é do
//! loader: uma seção de memória com nome, dividida por todos os processos do Elfo.
//!
//! Donos, como no Linux: a trava POSIX é do processo e cai quando ele fecha qualquer descritor do
//! arquivo; a OFD e a `flock` são da descrição aberta (duplicatas e filhos do fork a dividem) e
//! caem com o último descritor. Processo morto não segura nada: a limpeza é feita por quem
//! encontra o registro.

use crate::section::{self, Section};
use crate::sys::errno::{EAGAIN, EDEADLK, ENOLCK};
use std::collections::BTreeSet;
use std::fs::File;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, OnceLock};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, FILETIME, GetLastError, HANDLE, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetProcessTimes, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, ReleaseMutex, SetEvent,
    WaitForMultipleObjects, WaitForSingleObject,
};

/// Fim de uma trava que vai até o infinito (`l_len` 0).
pub const FIM: u64 = u64::MAX;
const REGISTROS: usize = 4096;
const ESPERAS: usize = 256;
/// Processos que podem dividir uma mesma descrição travada.
const DONOS: usize = 24;
const NOME: &str = "Local\\elfo-travas-1";

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Chave {
    pub vol: u64,
    pub ino: u64,
}

impl Chave {
    /// Arquivo do temp FS: o inode já é único entre processos.
    pub fn ram(ino: u64) -> Chave {
        Chave { vol: u64::MAX, ino }
    }

    /// Objeto sem arquivo por trás (diretório, dispositivo): o caminho do convidado.
    fn nome(nome: &str) -> Chave {
        // FNV-1a: estável entre processos.
        let ino = nome.bytes().fold(0xCBF2_9CE4_8422_2325u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100_0000_01B3)
        });
        Chave {
            vol: u64::MAX - 1,
            ino,
        }
    }

    fn do_disco(h: HANDLE) -> Option<Chave> {
        // SAFETY: estrutura só de inteiros, preenchida pela chamada.
        let mut i: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: handle de arquivo vivo (de quem guarda a marca).
        if unsafe { GetFileInformationByHandle(h, &mut i) } == 0 {
            return None;
        }
        Some(Chave {
            vol: u64::from(i.dwVolumeSerialNumber),
            ino: (u64::from(i.nFileIndexHigh) << 32) | u64::from(i.nFileIndexLow),
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Classe {
    Posix = 1,
    Ofd = 2,
    Flock = 3,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Registro {
    /// 0 = livre; senão `Classe`.
    classe: u32,
    escrita: u32,
    vol: u64,
    ino: u64,
    ini: u64,
    /// Último byte (inclusive).
    fim: u64,
    /// POSIX: o processo (`quem`); OFD e flock: a descrição.
    dono: u64,
    /// Processos que seguram o registro (0 = vaga).
    donos: [u64; DONOS],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Espera {
    quem: u64,
    por: u64,
}

#[repr(C)]
struct Tabela {
    descricoes: u64,
    registros: [Registro; REGISTROS],
    esperas: [Espera; ESPERAS],
}

struct Comum {
    tabela: *mut Tabela,
    mutex: HANDLE,
    _secao: Section,
}

// SAFETY: o ponteiro só é usado com o mutex do sistema tomado.
unsafe impl Send for Comum {}
unsafe impl Sync for Comum {}

fn comum() -> Option<&'static Comum> {
    static COMUM: OnceLock<Option<Comum>> = OnceLock::new();
    COMUM
        .get_or_init(|| {
            let (secao, mutex) = section::com_nome(NOME, size_of::<Tabela>() as u64)?;
            let v = section::map(
                &secao,
                0,
                size_of::<Tabela>() as u64,
                windows_sys::Win32::System::Memory::PAGE_READWRITE,
                None,
            )
            .ok()?;
            Some(Comum {
                tabela: v.base as *mut Tabela,
                mutex,
                _secao: secao,
            })
        })
        .as_ref()
}

/// Roda `f` com a tabela travada entre processos.
fn com<R>(f: impl FnOnce(&mut Tabela) -> R) -> Option<R> {
    // As travas do próprio processo entram em fila antes (o mutex do NT é reentrante por thread).
    static LOCAL: Mutex<()> = Mutex::new(());
    let c = comum()?;
    let _l = LOCAL.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: mutex válido pelo resto do processo. Abandonado (dono morto) também é nosso.
    unsafe { WaitForSingleObject(c.mutex, u32::MAX) };
    // SAFETY: a seção tem o tamanho de `Tabela`, zerada é válida, e o mutex dá acesso exclusivo.
    let r = f(unsafe { &mut *c.tabela });
    // SAFETY: tomado acima.
    unsafe { ReleaseMutex(c.mutex) };
    Some(r)
}

fn criacao(h: HANDLE) -> u32 {
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut c, mut s, mut k, mut u) = (zero, zero, zero, zero);
    // SAFETY: handle de processo e quatro FILETIME de saída.
    unsafe { GetProcessTimes(h, &mut c, &mut s, &mut k, &mut u) };
    c.dwLowDateTime
}

/// Identidade de um processo: o pid na parte baixa e o instante de criação, contra pid reusado.
fn quem_de(h: HANDLE, pid: u32) -> u64 {
    (u64::from(criacao(h)) << 32) | u64::from(pid)
}

fn eu() -> u64 {
    static EU: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let v = EU.load(SeqCst);
    // No filho do fork o valor copiado é o do pai.
    if v as u32 == pid {
        return v;
    }
    // SAFETY: pseudo-handle do próprio processo.
    let v = quem_de(unsafe { GetCurrentProcess() }, pid);
    EU.store(v, SeqCst);
    v
}

fn vivo(quem: u64) -> bool {
    if quem == eu() {
        return true;
    }
    // SAFETY: handle fechado abaixo.
    let h = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            quem as u32,
        )
    };
    if h.is_null() {
        // SAFETY: leitura do erro da chamada acima.
        return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
    }
    // SAFETY: handle recém-aberto.
    let r =
        criacao(h) == (quem >> 32) as u32 && unsafe { WaitForSingleObject(h, 0) } == WAIT_TIMEOUT;
    // SAFETY: idem.
    unsafe { CloseHandle(h) };
    r
}

impl Registro {
    fn livre(&self) -> bool {
        self.classe == 0
    }

    fn do_arquivo(&self, c: Chave) -> bool {
        !self.livre() && self.vol == c.vol && self.ino == c.ino
    }

    fn flock(&self) -> bool {
        self.classe == Classe::Flock as u32
    }

    /// Tira os donos mortos; sem nenhum, o registro fica livre.
    fn varre(&mut self) -> bool {
        for d in &mut self.donos {
            if *d != 0 && !vivo(*d) {
                *d = 0;
            }
        }
        if self.donos.iter().all(|&d| d == 0) {
            self.classe = 0;
        }
        !self.livre()
    }

    fn larga(&mut self, quem: u64) {
        for d in &mut self.donos {
            if *d == quem {
                *d = 0;
            }
        }
        if self.donos.iter().all(|&d| d == 0) {
            self.classe = 0;
        }
    }
}

/// Um pedido de trava ou de destrava sobre um trecho.
#[derive(Clone, Copy)]
pub struct Pedido {
    pub classe: Classe,
    pub chave: Chave,
    pub ini: u64,
    pub fim: u64,
    /// `None` destrava.
    pub escrita: Option<bool>,
}

/// A trava que impede um pedido (para `F_GETLK`).
#[derive(Clone, Copy)]
pub struct Conflito {
    pub escrita: bool,
    pub ini: u64,
    pub fim: u64,
    /// pid do dono; `None` para OFD (o Linux devolve -1).
    pub pid: Option<u32>,
    dono: u64,
}

fn conflito(t: &mut Tabela, p: &Pedido, dono: u64) -> Option<Conflito> {
    let escrita = p.escrita?;
    let flock = p.classe == Classe::Flock;
    for r in &mut t.registros {
        if !r.do_arquivo(p.chave)
            || r.flock() != flock
            || r.dono == dono
            || r.ini > p.fim
            || r.fim < p.ini
            || (!escrita && r.escrita == 0)
            || !r.varre()
        {
            continue;
        }
        return Some(Conflito {
            escrita: r.escrita != 0,
            ini: r.ini,
            fim: r.fim,
            pid: (r.classe == Classe::Posix as u32).then_some(r.dono as u32),
            dono: r.dono,
        });
    }
    None
}

/// Troca o que `dono` tem no trecho pelo pedido, juntando e partindo como o Linux.
fn aplica_em(t: &mut Tabela, p: &Pedido, dono: u64, quem: u64) -> Result<(), i64> {
    let flock = p.classe == Classe::Flock;
    let (mut ini, mut fim) = (p.ini, p.fim);
    // Partir um trecho ao meio e gravar o novo pedem até duas vagas: conferidas antes de mexer.
    let mut vagas = t.registros.iter().filter(|r| r.livre()).take(2).count();
    if vagas < 2 {
        for r in &mut t.registros {
            if !r.livre() && !r.varre() {
                vagas += 1;
            }
        }
        if vagas < 2 {
            return Err(-ENOLCK);
        }
    }
    let mut donos = [0u64; DONOS];
    donos[0] = quem;
    let mut resto = None;
    for r in &mut t.registros {
        if !r.do_arquivo(p.chave) || r.flock() != flock || r.dono != dono {
            continue;
        }
        let mesmo = p.escrita == Some(r.escrita != 0);
        // Vizinho do mesmo tipo se junta.
        let toca = r.ini <= p.fim.saturating_add(u64::from(mesmo))
            && r.fim.saturating_add(u64::from(mesmo)) >= p.ini;
        if !toca {
            continue;
        }
        if r.donos.iter().any(|&d| d != 0 && d != quem) {
            donos = r.donos;
            if !donos.contains(&quem)
                && let Some(v) = donos.iter_mut().find(|d| **d == 0)
            {
                *v = quem;
            }
        }
        if mesmo {
            ini = ini.min(r.ini);
            fim = fim.max(r.fim);
            r.classe = 0;
        } else if r.ini < p.ini && r.fim > p.fim {
            resto = Some(Registro {
                ini: p.fim + 1,
                ..*r
            });
            r.fim = p.ini - 1;
        } else if r.ini < p.ini {
            r.fim = p.ini - 1;
        } else if r.fim > p.fim {
            r.ini = p.fim + 1;
        } else {
            r.classe = 0;
        }
    }
    let novo = p.escrita.map(|e| Registro {
        classe: p.classe as u32,
        escrita: u32::from(e),
        vol: p.chave.vol,
        ino: p.chave.ino,
        ini,
        fim,
        dono,
        donos,
    });
    for n in [resto, novo].into_iter().flatten() {
        let v = t.registros.iter_mut().find(|r| r.livre()).ok_or(-ENOLCK)?;
        *v = n;
    }
    Ok(())
}

/// Quem espera por `quem` fecha um ciclo? (só travas POSIX, como o Linux)
fn ciclo(t: &Tabela, eu: u64, mut por: u64) -> bool {
    for _ in 0..ESPERAS {
        if por == eu {
            return true;
        }
        match t.esperas.iter().find(|e| e.quem == por) {
            Some(e) => por = e.por,
            None => break,
        }
    }
    false
}

fn deixa_de_esperar(t: &mut Tabela, quem: u64) {
    for e in &mut t.esperas {
        if e.quem == quem {
            *e = Espera { quem: 0, por: 0 };
        }
    }
}

/// A marca de uma descrição de arquivo aberto.
struct Descricao {
    /// Identificação entre processos, dada no primeiro uso.
    id: AtomicU64,
    chave: OnceLock<Chave>,
}

/// Quem este processo é nas travas POSIX: se nunca travou, fechar um descritor não custa nada.
static TEM_POSIX: AtomicBool = AtomicBool::new(false);
static MEUS: Mutex<BTreeSet<Chave>> = Mutex::new(BTreeSet::new());

/// Um descritor de uma descrição. Vai junto no `Fd`, declarada antes do arquivo para ser solta
/// enquanto o handle ainda vale.
pub struct Marca {
    desc: Arc<Descricao>,
    /// Handle do arquivo do disco (0: a chave já é conhecida).
    h: usize,
}

impl Marca {
    fn nova(chave: Option<Chave>, h: usize) -> Marca {
        let c = OnceLock::new();
        if let Some(chave) = chave {
            let _ = c.set(chave);
        }
        Marca {
            desc: Arc::new(Descricao {
                id: AtomicU64::new(0),
                chave: c,
            }),
            h,
        }
    }

    pub fn disco(f: &File) -> Marca {
        Marca::nova(None, f.as_raw_handle() as usize)
    }

    pub fn ram(ino: u64) -> Marca {
        Marca::nova(Some(Chave::ram(ino)), 0)
    }

    pub fn nome(nome: &str) -> Marca {
        Marca::nova(Some(Chave::nome(nome)), 0)
    }

    /// Marca de uma duplicata; `f` é o handle novo, se for arquivo do disco.
    pub fn duplica(&self, f: Option<&File>) -> Marca {
        Marca {
            desc: Arc::clone(&self.desc),
            h: f.map_or(0, |f| f.as_raw_handle() as usize),
        }
    }

    pub fn chave(&self) -> Option<Chave> {
        if let Some(c) = self.desc.chave.get() {
            return Some(*c);
        }
        let c = Chave::do_disco(self.h as HANDLE)?;
        Some(*self.desc.chave.get_or_init(|| c))
    }

    /// A descrição de um descritor que chegou continua a de quem mandou.
    pub fn define_id(&self, id: u64) {
        self.desc.id.store(id, SeqCst);
    }

    pub fn id(&self) -> u64 {
        let v = self.desc.id.load(SeqCst);
        if v != 0 {
            return v;
        }
        let novo = com(|t| {
            t.descricoes += 1;
            t.descricoes
        })
        .unwrap_or(1);
        match self.desc.id.compare_exchange(0, novo, SeqCst, SeqCst) {
            Ok(_) => novo,
            Err(v) => v,
        }
    }

    fn dono(&self, classe: Classe) -> u64 {
        match classe {
            Classe::Posix => eu(),
            Classe::Ofd | Classe::Flock => self.id(),
        }
    }

    /// Uma tentativa, sem bloquear. `espera` registra que este processo vai insistir (EDEADLK).
    pub fn tenta(&self, p: Pedido, espera: bool) -> Result<(), i64> {
        let dono = self.dono(p.classe);
        let quem = eu();
        if p.classe == Classe::Posix {
            TEM_POSIX.store(true, SeqCst);
            MEUS.lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(p.chave);
        }
        com(|t| {
            // A conversão de `flock` solta a antiga antes de tentar.
            if p.classe == Classe::Flock {
                let solta = Pedido { escrita: None, ..p };
                aplica_em(t, &solta, dono, quem)?;
            }
            deixa_de_esperar(t, quem);
            if let Some(c) = conflito(t, &p, dono) {
                if espera && p.classe == Classe::Posix && c.pid.is_some() {
                    if ciclo(t, quem, c.dono) {
                        return Err(-EDEADLK);
                    }
                    if let Some(v) = t.esperas.iter_mut().find(|e| e.quem == 0) {
                        *v = Espera { quem, por: c.dono };
                    }
                }
                return Err(-EAGAIN);
            }
            aplica_em(t, &p, dono, quem)
        })
        .unwrap_or(Err(-ENOLCK))
    }

    /// Desistiu de esperar (sinal).
    pub fn desiste(&self) {
        com(|t| deixa_de_esperar(t, eu()));
    }

    /// `F_GETLK`: a primeira trava que impediria o pedido.
    pub fn consulta(&self, p: Pedido) -> Option<Conflito> {
        let dono = self.dono(p.classe);
        com(|t| conflito(t, &p, dono)).flatten()
    }
}

impl Drop for Marca {
    fn drop(&mut self) {
        // POSIX: fechar qualquer descritor do arquivo solta as travas do processo.
        if TEM_POSIX.load(SeqCst)
            && let Some(chave) = self.chave()
            && MEUS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&chave)
        {
            let quem = eu();
            com(|t| {
                for r in &mut t.registros {
                    if r.do_arquivo(chave) && r.classe == Classe::Posix as u32 && r.dono == quem {
                        r.classe = 0;
                    }
                }
            });
        }
    }
}

impl Drop for Descricao {
    fn drop(&mut self) {
        let id = *self.id.get_mut();
        if id == 0 {
            return;
        }
        let quem = eu();
        com(|t| {
            for r in &mut t.registros {
                if !r.livre() && r.classe != Classe::Posix as u32 && r.dono == id {
                    r.larga(quem);
                }
            }
        });
    }
}

/// A descrição já foi travada alguma vez?
pub fn marcada(m: &Marca) -> bool {
    m.desc.id.load(SeqCst) != 0
}

/// Fork, no filho: passa a segurar as travas das descrições que herdou (`marcas`).
pub fn herda<'a>(marcas: impl Iterator<Item = &'a Marca>) {
    let filho = eu();
    let ids: BTreeSet<u64> = marcas
        .map(|m| m.desc.id.load(SeqCst))
        .filter(|&i| i != 0)
        .collect();
    if ids.is_empty() {
        return;
    }
    com(|t| {
        for r in &mut t.registros {
            if !r.livre()
                && r.classe != Classe::Posix as u32
                && ids.contains(&r.dono)
                && !r.donos.contains(&filho)
                && let Some(v) = r.donos.iter_mut().find(|d| **d == 0)
            {
                *v = filho;
            }
        }
    });
}

/// Evento herdável que o filho do fork sinaliza depois de assumir as travas herdadas. Sem ele o
/// pai poderia fechar o descritor antes e a trava cair.
pub struct Aviso(HANDLE);

impl Aviso {
    pub fn novo() -> Option<Aviso> {
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 1,
        };
        // SAFETY: evento anônimo, sem sinal.
        let h = unsafe { CreateEventW(&sa, 1, 0, std::ptr::null()) };
        (!h.is_null()).then_some(Aviso(h))
    }

    pub fn avisa(self) {
        // SAFETY: handle vivo.
        unsafe { SetEvent(self.0) };
    }

    /// No pai: até o filho avisar ou morrer.
    pub fn espera(self, filho: HANDLE) {
        let h = [self.0, filho];
        // SAFETY: dois handles vivos.
        unsafe { WaitForMultipleObjects(2, h.as_ptr(), 0, u32::MAX) };
    }
}

impl Drop for Aviso {
    fn drop(&mut self) {
        // SAFETY: handle criado em `novo`, fechado uma vez por processo.
        unsafe { CloseHandle(self.0) };
    }
}

/// Fork, no filho: as travas POSIX do pai não são herdadas.
pub fn no_filho() {
    TEM_POSIX.store(false, SeqCst);
    MEUS.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

#[cfg(test)]
mod testes {
    use super::*;

    fn pedido(m: &Marca, classe: Classe, ini: u64, fim: u64, escrita: Option<bool>) -> Pedido {
        Pedido {
            classe,
            chave: m.chave().unwrap(),
            ini,
            fim,
            escrita,
        }
    }

    #[test]
    fn ofd_parte_junta_e_conflita_entre_descricoes() {
        let nome = format!("/teste-{}", std::process::id());
        let (a, b) = (Marca::nome(&nome), Marca::nome(&nome));
        let ofd = |m: &Marca, i, f, e| m.tenta(pedido(m, Classe::Ofd, i, f, e), false);
        assert_eq!(ofd(&a, 0, 99, Some(true)), Ok(()));
        assert_eq!(ofd(&b, 50, 60, Some(false)), Err(-EAGAIN));
        // Destravar o meio parte o trecho.
        assert_eq!(ofd(&a, 40, 59, None), Ok(()));
        assert_eq!(ofd(&b, 40, 59, Some(true)), Ok(()));
        assert_eq!(ofd(&b, 39, 39, Some(false)), Err(-EAGAIN));
        let c = b
            .consulta(pedido(&b, Classe::Ofd, 0, FIM, Some(true)))
            .unwrap();
        assert_eq!((c.ini, c.fim, c.escrita, c.pid), (0, 39, true, None));
        // Rebaixar para leitura deixa outra leitura entrar.
        assert_eq!(ofd(&a, 0, 39, Some(false)), Ok(()));
        assert_eq!(ofd(&b, 0, 10, Some(false)), Ok(()));
        drop(a);
        assert_eq!(ofd(&b, 0, FIM, Some(true)), Ok(()));
    }

    #[test]
    fn flock_e_fcntl_nao_se_veem_e_a_duplicata_segura_a_trava() {
        let nome = format!("/teste-flock-{}", std::process::id());
        let (a, b) = (Marca::nome(&nome), Marca::nome(&nome));
        let f = |m: &Marca, classe, e| m.tenta(pedido(m, classe, 0, FIM, e), false);
        assert_eq!(f(&a, Classe::Flock, Some(true)), Ok(()));
        assert_eq!(f(&b, Classe::Ofd, Some(true)), Ok(()));
        assert_eq!(f(&b, Classe::Flock, Some(false)), Err(-EAGAIN));
        let dup = a.duplica(None);
        drop(a);
        assert_eq!(f(&b, Classe::Flock, Some(false)), Err(-EAGAIN));
        drop(dup);
        assert_eq!(f(&b, Classe::Flock, Some(false)), Ok(()));
    }
}
