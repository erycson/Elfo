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
pub const END: u64 = u64::MAX;
const RECORDS: usize = 4096;
const WAITS: usize = 256;
/// Processos que podem dividir uma mesma descrição travada.
const OWNERS: usize = 24;
const NAME: &str = "Local\\elfo-travas-1";

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Key {
    pub vol: u64,
    pub ino: u64,
}

impl Key {
    /// Arquivo do temp FS: o inode já é único entre processos.
    pub fn ram(ino: u64) -> Key {
        Key { vol: u64::MAX, ino }
    }

    /// Objeto sem arquivo por trás (diretório, dispositivo): o caminho do convidado.
    fn name(name: &str) -> Key {
        // FNV-1a: estável entre processos.
        let ino = name.bytes().fold(0xCBF2_9CE4_8422_2325u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100_0000_01B3)
        });
        Key {
            vol: u64::MAX - 1,
            ino,
        }
    }

    fn from_disk(h: HANDLE) -> Option<Key> {
        // SAFETY: estrutura só de inteiros, preenchida pela chamada.
        let mut i: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: handle de arquivo vivo (de quem guarda a marca).
        if unsafe { GetFileInformationByHandle(h, &mut i) } == 0 {
            return None;
        }
        Some(Key {
            vol: u64::from(i.dwVolumeSerialNumber),
            ino: (u64::from(i.nFileIndexHigh) << 32) | u64::from(i.nFileIndexLow),
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Class {
    Posix = 1,
    Ofd = 2,
    Flock = 3,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Registry {
    /// 0 = livre; senão `Class`.
    class: u32,
    write: u32,
    vol: u64,
    ino: u64,
    ini: u64,
    /// Último byte (inclusive).
    end: u64,
    /// POSIX: o processo (`who`); OFD e flock: a descrição.
    owner: u64,
    /// Processos que seguram o registro (0 = vaga).
    owners: [u64; OWNERS],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Wait {
    who: u64,
    por: u64,
}

#[repr(C)]
struct Table {
    descriptions: u64,
    records: [Registry; RECORDS],
    waits: [Wait; WAITS],
}

struct Common {
    table: *mut Table,
    mutex: HANDLE,
    _section: Section,
}

// SAFETY: o ponteiro só é usado com o mutex do sistema tomado.
unsafe impl Send for Common {}
unsafe impl Sync for Common {}

fn common() -> Option<&'static Common> {
    static COMMON: OnceLock<Option<Common>> = OnceLock::new();
    COMMON
        .get_or_init(|| {
            let (section, mutex) = section::with_name(NAME, size_of::<Table>() as u64)?;
            let v = section::map(
                &section,
                0,
                size_of::<Table>() as u64,
                windows_sys::Win32::System::Memory::PAGE_READWRITE,
                None,
            )
            .ok()?;
            Some(Common {
                table: v.base as *mut Table,
                mutex,
                _section: section,
            })
        })
        .as_ref()
}

/// Roda `f` com a tabela travada entre processos.
fn with<R>(f: impl FnOnce(&mut Table) -> R) -> Option<R> {
    // As travas do próprio processo entram em fila antes (o mutex do NT é reentrante por thread).
    static LOCAL: Mutex<()> = Mutex::new(());
    let c = common()?;
    let _l = LOCAL.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: mutex válido pelo resto do processo. Abandonado (dono morto) também é nosso.
    unsafe { WaitForSingleObject(c.mutex, u32::MAX) };
    // SAFETY: a seção tem o tamanho de `Table`, zerada é válida, e o mutex dá acesso exclusivo.
    let r = f(unsafe { &mut *c.table });
    // SAFETY: tomado acima.
    unsafe { ReleaseMutex(c.mutex) };
    Some(r)
}

fn creation(h: HANDLE) -> u32 {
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
fn who_of(h: HANDLE, pid: u32) -> u64 {
    (u64::from(creation(h)) << 32) | u64::from(pid)
}

fn self_pid() -> u64 {
    static EU: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let v = EU.load(SeqCst);
    // No filho do fork o valor copiado é o do pai.
    if v as u32 == pid {
        return v;
    }
    // SAFETY: pseudo-handle do próprio processo.
    let v = who_of(unsafe { GetCurrentProcess() }, pid);
    EU.store(v, SeqCst);
    v
}

fn alive(who: u64) -> bool {
    if who == self_pid() {
        return true;
    }
    // SAFETY: handle fechado abaixo.
    let h = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            who as u32,
        )
    };
    if h.is_null() {
        // SAFETY: leitura do erro da chamada acima.
        return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
    }
    // SAFETY: handle recém-aberto.
    let r =
        creation(h) == (who >> 32) as u32 && unsafe { WaitForSingleObject(h, 0) } == WAIT_TIMEOUT;
    // SAFETY: idem.
    unsafe { CloseHandle(h) };
    r
}

impl Registry {
    fn free_slot(&self) -> bool {
        self.class == 0
    }

    fn matches_file(&self, c: Key) -> bool {
        !self.free_slot() && self.vol == c.vol && self.ino == c.ino
    }

    fn flock(&self) -> bool {
        self.class == Class::Flock as u32
    }

    /// Tira os donos mortos; sem nenhum, o registro fica livre.
    fn scan(&mut self) -> bool {
        for d in &mut self.owners {
            if *d != 0 && !alive(*d) {
                *d = 0;
            }
        }
        if self.owners.iter().all(|&d| d == 0) {
            self.class = 0;
        }
        !self.free_slot()
    }

    fn release(&mut self, who: u64) {
        for d in &mut self.owners {
            if *d == who {
                *d = 0;
            }
        }
        if self.owners.iter().all(|&d| d == 0) {
            self.class = 0;
        }
    }
}

/// Um pedido de trava ou de destrava sobre um trecho.
#[derive(Clone, Copy)]
pub struct Request {
    pub class: Class,
    pub key: Key,
    pub ini: u64,
    pub end: u64,
    /// `None` destrava.
    pub write: Option<bool>,
}

/// A trava que impede um pedido (para `F_GETLK`).
#[derive(Clone, Copy)]
pub struct Conflict {
    pub write: bool,
    pub ini: u64,
    pub end: u64,
    /// pid do dono; `None` para OFD (o Linux devolve -1).
    pub pid: Option<u32>,
    owner: u64,
}

fn conflict(t: &mut Table, p: &Request, owner: u64) -> Option<Conflict> {
    let write = p.write?;
    let flock = p.class == Class::Flock;
    for r in &mut t.records {
        if !r.matches_file(p.key)
            || r.flock() != flock
            || r.owner == owner
            || r.ini > p.end
            || r.end < p.ini
            || (!write && r.write == 0)
            || !r.scan()
        {
            continue;
        }
        return Some(Conflict {
            write: r.write != 0,
            ini: r.ini,
            end: r.end,
            pid: (r.class == Class::Posix as u32).then_some(r.owner as u32),
            owner: r.owner,
        });
    }
    None
}

/// Troca o que `owner` tem no trecho pelo pedido, juntando e partindo como o Linux.
fn apply_in(t: &mut Table, p: &Request, owner: u64, who: u64) -> Result<(), i64> {
    let flock = p.class == Class::Flock;
    let (mut ini, mut end) = (p.ini, p.end);
    // Partir um trecho ao meio e gravar o novo pedem até duas vagas: conferidas antes de mexer.
    let mut slots = t.records.iter().filter(|r| r.free_slot()).take(2).count();
    if slots < 2 {
        for r in &mut t.records {
            if !r.free_slot() && !r.scan() {
                slots += 1;
            }
        }
        if slots < 2 {
            return Err(-ENOLCK);
        }
    }
    let mut owners = [0u64; OWNERS];
    owners[0] = who;
    let mut rest = None;
    for r in &mut t.records {
        if !r.matches_file(p.key) || r.flock() != flock || r.owner != owner {
            continue;
        }
        let same = p.write == Some(r.write != 0);
        // Vizinho do mesmo tipo se junta.
        let touch = r.ini <= p.end.saturating_add(u64::from(same))
            && r.end.saturating_add(u64::from(same)) >= p.ini;
        if !touch {
            continue;
        }
        if r.owners.iter().any(|&d| d != 0 && d != who) {
            owners = r.owners;
            if !owners.contains(&who)
                && let Some(v) = owners.iter_mut().find(|d| **d == 0)
            {
                *v = who;
            }
        }
        if same {
            ini = ini.min(r.ini);
            end = end.max(r.end);
            r.class = 0;
        } else if r.ini < p.ini && r.end > p.end {
            rest = Some(Registry {
                ini: p.end + 1,
                ..*r
            });
            r.end = p.ini - 1;
        } else if r.ini < p.ini {
            r.end = p.ini - 1;
        } else if r.end > p.end {
            r.ini = p.end + 1;
        } else {
            r.class = 0;
        }
    }
    let new = p.write.map(|e| Registry {
        class: p.class as u32,
        write: u32::from(e),
        vol: p.key.vol,
        ino: p.key.ino,
        ini,
        end,
        owner,
        owners,
    });
    for n in [rest, new].into_iter().flatten() {
        let v = t
            .records
            .iter_mut()
            .find(|r| r.free_slot())
            .ok_or(-ENOLCK)?;
        *v = n;
    }
    Ok(())
}

/// Quem espera por `who` fecha um ciclo? (só travas POSIX, como o Linux)
fn cycle(t: &Table, self_pid: u64, mut por: u64) -> bool {
    for _ in 0..WAITS {
        if por == self_pid {
            return true;
        }
        match t.waits.iter().find(|e| e.who == por) {
            Some(e) => por = e.por,
            None => break,
        }
    }
    false
}

fn wait_let(t: &mut Table, who: u64) {
    for e in &mut t.waits {
        if e.who == who {
            *e = Wait { who: 0, por: 0 };
        }
    }
}

/// A marca de uma descrição de arquivo aberto.
struct Description {
    /// Identificação entre processos, dada no primeiro uso.
    id: AtomicU64,
    key: OnceLock<Key>,
}

/// Quem este processo é nas travas POSIX: se nunca travou, fechar um descritor não custa nada.
static HAS_POSIX: AtomicBool = AtomicBool::new(false);
static MY: Mutex<BTreeSet<Key>> = Mutex::new(BTreeSet::new());

/// Um descritor de uma descrição. Vai junto no `Fd`, declarada antes do arquivo para ser solta
/// enquanto o handle ainda vale.
pub struct Mark {
    desc: Arc<Description>,
    /// Handle do arquivo do disco (0: a chave já é conhecida).
    h: usize,
}

impl Mark {
    fn new(key: Option<Key>, h: usize) -> Mark {
        let c = OnceLock::new();
        if let Some(key) = key {
            let _ = c.set(key);
        }
        Mark {
            desc: Arc::new(Description {
                id: AtomicU64::new(0),
                key: c,
            }),
            h,
        }
    }

    pub fn disk(f: &File) -> Mark {
        Mark::new(None, f.as_raw_handle() as usize)
    }

    pub fn ram(ino: u64) -> Mark {
        Mark::new(Some(Key::ram(ino)), 0)
    }

    pub fn name(name: &str) -> Mark {
        Mark::new(Some(Key::name(name)), 0)
    }

    /// Marca de uma duplicata; `f` é o handle novo, se for arquivo do disco.
    pub fn duplicate(&self, f: Option<&File>) -> Mark {
        Mark {
            desc: Arc::clone(&self.desc),
            h: f.map_or(0, |f| f.as_raw_handle() as usize),
        }
    }

    pub fn key(&self) -> Option<Key> {
        if let Some(c) = self.desc.key.get() {
            return Some(*c);
        }
        let c = Key::from_disk(self.h as HANDLE)?;
        Some(*self.desc.key.get_or_init(|| c))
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
        let new = with(|t| {
            t.descriptions += 1;
            t.descriptions
        })
        .unwrap_or(1);
        match self.desc.id.compare_exchange(0, new, SeqCst, SeqCst) {
            Ok(_) => new,
            Err(v) => v,
        }
    }

    fn owner(&self, class: Class) -> u64 {
        match class {
            Class::Posix => self_pid(),
            Class::Ofd | Class::Flock => self.id(),
        }
    }

    /// Uma tentativa, sem bloquear. `wait` registra que este processo vai insistir (EDEADLK).
    pub fn attempt(&self, p: Request, wait: bool) -> Result<(), i64> {
        let owner = self.owner(p.class);
        let who = self_pid();
        if p.class == Class::Posix {
            HAS_POSIX.store(true, SeqCst);
            MY.lock().unwrap_or_else(|e| e.into_inner()).insert(p.key);
        }
        with(|t| {
            // A conversão de `flock` solta a antiga antes de tentar.
            if p.class == Class::Flock {
                let release = Request { write: None, ..p };
                apply_in(t, &release, owner, who)?;
            }
            wait_let(t, who);
            if let Some(c) = conflict(t, &p, owner) {
                if wait && p.class == Class::Posix && c.pid.is_some() {
                    if cycle(t, who, c.owner) {
                        return Err(-EDEADLK);
                    }
                    if let Some(v) = t.waits.iter_mut().find(|e| e.who == 0) {
                        *v = Wait { who, por: c.owner };
                    }
                }
                return Err(-EAGAIN);
            }
            apply_in(t, &p, owner, who)
        })
        .unwrap_or(Err(-ENOLCK))
    }

    /// Desistiu de esperar (sinal).
    pub fn give_up(&self) {
        with(|t| wait_let(t, self_pid()));
    }

    /// `F_GETLK`: a primeira trava que impediria o pedido.
    pub fn query(&self, p: Request) -> Option<Conflict> {
        let owner = self.owner(p.class);
        with(|t| conflict(t, &p, owner)).flatten()
    }
}

impl Drop for Mark {
    fn drop(&mut self) {
        // POSIX: fechar qualquer descritor do arquivo solta as travas do processo.
        if HAS_POSIX.load(SeqCst)
            && let Some(key) = self.key()
            && MY.lock().unwrap_or_else(|e| e.into_inner()).remove(&key)
        {
            let who = self_pid();
            with(|t| {
                for r in &mut t.records {
                    if r.matches_file(key) && r.class == Class::Posix as u32 && r.owner == who {
                        r.class = 0;
                    }
                }
            });
        }
    }
}

impl Drop for Description {
    fn drop(&mut self) {
        let id = *self.id.get_mut();
        if id == 0 {
            return;
        }
        let who = self_pid();
        with(|t| {
            for r in &mut t.records {
                if !r.free_slot() && r.class != Class::Posix as u32 && r.owner == id {
                    r.release(who);
                }
            }
        });
    }
}

/// A descrição já foi travada alguma vez?
pub fn marked(m: &Mark) -> bool {
    m.desc.id.load(SeqCst) != 0
}

/// Fork, no filho: passa a segurar as travas das descrições que herdou (`marks`).
pub fn inherit<'a>(marks: impl Iterator<Item = &'a Mark>) {
    let child = self_pid();
    let ids: BTreeSet<u64> = marks
        .map(|m| m.desc.id.load(SeqCst))
        .filter(|&i| i != 0)
        .collect();
    if ids.is_empty() {
        return;
    }
    with(|t| {
        for r in &mut t.records {
            if !r.free_slot()
                && r.class != Class::Posix as u32
                && ids.contains(&r.owner)
                && !r.owners.contains(&child)
                && let Some(v) = r.owners.iter_mut().find(|d| **d == 0)
            {
                *v = child;
            }
        }
    });
}

/// Evento herdável que o filho do fork sinaliza depois de assumir as travas herdadas. Sem ele o
/// pai poderia fechar o descritor antes e a trava cair.
pub struct Warning(HANDLE);

impl Warning {
    pub fn new() -> Option<Warning> {
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 1,
        };
        // SAFETY: evento anônimo, sem sinal.
        let h = unsafe { CreateEventW(&sa, 1, 0, std::ptr::null()) };
        (!h.is_null()).then_some(Warning(h))
    }

    pub fn warn(self) {
        // SAFETY: handle vivo.
        unsafe { SetEvent(self.0) };
    }

    /// No pai: até o filho avisar ou morrer.
    pub fn wait(self, child: HANDLE) {
        let h = [self.0, child];
        // SAFETY: dois handles vivos.
        unsafe { WaitForMultipleObjects(2, h.as_ptr(), 0, u32::MAX) };
    }
}

impl Drop for Warning {
    fn drop(&mut self) {
        // SAFETY: handle criado em `new`, fechado uma vez por processo.
        unsafe { CloseHandle(self.0) };
    }
}

/// Fork, no filho: as travas POSIX do pai não são herdadas.
pub fn in_child() {
    HAS_POSIX.store(false, SeqCst);
    MY.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(m: &Mark, class: Class, ini: u64, end: u64, write: Option<bool>) -> Request {
        Request {
            class,
            key: m.key().unwrap(),
            ini,
            end,
            write,
        }
    }

    #[test]
    fn ofd_splits_merges_and_conflicts_between_descriptions() {
        let name = format!("/teste-{}", std::process::id());
        let (a, b) = (Mark::name(&name), Mark::name(&name));
        let ofd = |m: &Mark, i, f, e| m.attempt(request(m, Class::Ofd, i, f, e), false);
        assert_eq!(ofd(&a, 0, 99, Some(true)), Ok(()));
        assert_eq!(ofd(&b, 50, 60, Some(false)), Err(-EAGAIN));
        // Destravar o meio parte o trecho.
        assert_eq!(ofd(&a, 40, 59, None), Ok(()));
        assert_eq!(ofd(&b, 40, 59, Some(true)), Ok(()));
        assert_eq!(ofd(&b, 39, 39, Some(false)), Err(-EAGAIN));
        let c = b
            .query(request(&b, Class::Ofd, 0, END, Some(true)))
            .unwrap();
        assert_eq!((c.ini, c.end, c.write, c.pid), (0, 39, true, None));
        // Rebaixar para leitura deixa outra leitura entrar.
        assert_eq!(ofd(&a, 0, 39, Some(false)), Ok(()));
        assert_eq!(ofd(&b, 0, 10, Some(false)), Ok(()));
        drop(a);
        assert_eq!(ofd(&b, 0, END, Some(true)), Ok(()));
    }

    #[test]
    fn flock_and_fcntl_do_not_see_each_other_and_the_duplicate_holds_the_lock() {
        let name = format!("/teste-flock-{}", std::process::id());
        let (a, b) = (Mark::name(&name), Mark::name(&name));
        let f = |m: &Mark, class, e| m.attempt(request(m, class, 0, END, e), false);
        assert_eq!(f(&a, Class::Flock, Some(true)), Ok(()));
        assert_eq!(f(&b, Class::Ofd, Some(true)), Ok(()));
        assert_eq!(f(&b, Class::Flock, Some(false)), Err(-EAGAIN));
        let dup = a.duplicate(None);
        drop(a);
        assert_eq!(f(&b, Class::Flock, Some(false)), Err(-EAGAIN));
        drop(dup);
        assert_eq!(f(&b, Class::Flock, Some(false)), Ok(()));
    }
}
