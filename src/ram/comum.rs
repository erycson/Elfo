//! A memória que a árvore de processos divide para o temp FS: uma seção reservada, herdada pelo
//! fork no mesmo endereço (os ponteiros valem em todos), com alocador próprio e uma trava só.

use crate::section;
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::Memory::PAGE_READWRITE;
use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

/// Endereço reservado para os metadados; a memória é cobrada conforme o uso.
const TAMANHO: u64 = 1 << 30;
const GRAO: u64 = 1 << 16;
/// Classes de bloco: 2^4 a 2^29 bytes.
const MENOR: u32 = 4;
const CLASSES: usize = 26;

#[repr(C)]
struct Cabeca {
    /// Próximo byte nunca usado (deslocamento) e fim do commit.
    topo: u64,
    com: u64,
    /// Blocos devolvidos, por classe (endereço do primeiro; cada um guarda o próximo).
    livres: [u64; CLASSES],
    /// Lista de todos os arquivos.
    nos: u64,
    /// Descritores em trânsito por `SCM_RIGHTS`.
    passagem: u64,
    /// Os FIFOs abertos: (chave, anel).
    fifos: u64,
    /// As vigias do inotify (0 = nenhuma instância ainda).
    vigias: u64,
    /// O registro do IPC SysV e das filas POSIX (0 = nenhum ainda).
    sysv: u64,
    /// A tabela de permissões virtuais dos arquivos do disco (0 = nenhuma ainda).
    perm: u64,
}

struct Monte {
    base: u64,
    mutex: HANDLE,
}

// SAFETY: o endereço e o handle valem para o processo inteiro; o acesso é com a trava tomada.
unsafe impl Send for Monte {}
unsafe impl Sync for Monte {}

fn monte() -> &'static Monte {
    static MONTE: OnceLock<Monte> = OnceLock::new();
    MONTE.get_or_init(|| {
        let secao = section::create_reserve(TAMANHO).expect("memoria comum do temp FS");
        let base = section::map(&secao, 0, TAMANHO, PAGE_READWRITE, None)
            .expect("view da memoria comum")
            .base;
        section::commit(base, GRAO).expect("commit da memoria comum");
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 1,
        };
        // SAFETY: mutex anônimo herdável.
        let mutex = unsafe { CreateMutexW(&sa, 0, std::ptr::null()) };
        assert!(!mutex.is_null(), "mutex da memoria comum");
        // SAFETY: a primeira página acabou de ser commitada e está zerada.
        unsafe {
            let c = base as *mut Cabeca;
            (*c).topo = (size_of::<Cabeca>() as u64).next_multiple_of(16);
            (*c).com = GRAO;
        }
        // A view mantém a seção viva depois de o handle fechar.
        Monte { base, mutex }
    })
}

/// A trava da árvore (reentrante na mesma thread). Tudo o que está na memória comum é lido e
/// escrito com ela.
pub struct Trava(());

impl Drop for Trava {
    fn drop(&mut self) {
        // SAFETY: tomada em `trava`.
        unsafe { ReleaseMutex(monte().mutex) };
    }
}

pub fn trava() -> Trava {
    // SAFETY: mutex do processo. Abandonado (o dono morreu) também passa a ser nosso.
    unsafe { WaitForSingleObject(monte().mutex, u32::MAX) };
    Trava(())
}

fn cabeca() -> *mut Cabeca {
    monte().base as *mut Cabeca
}

fn classe(bytes: usize) -> u32 {
    bytes.next_power_of_two().trailing_zeros().max(MENOR)
}

/// Bloco zerado de pelo menos `bytes` (alinhado a 16). Com a trava tomada.
pub fn aloca(bytes: usize) -> Option<u64> {
    let k = classe(bytes);
    let i = (k - MENOR) as usize;
    if i >= CLASSES {
        return None;
    }
    let tam = 1u64 << k;
    // SAFETY: a trava dá acesso exclusivo; os blocos livres são nossos.
    unsafe {
        let c = cabeca();
        let livre = (*c).livres[i];
        if livre != 0 {
            (*c).livres[i] = (livre as *const u64).read();
            (livre as *mut u8).write_bytes(0, tam as usize);
            return Some(livre);
        }
        let ini = (*c).topo;
        let fim = ini.checked_add(tam).filter(|&f| f <= TAMANHO)?;
        if fim > (*c).com {
            let novo = fim.next_multiple_of(GRAO);
            section::commit(monte().base + (*c).com, novo - (*c).com).ok()?;
            (*c).com = novo;
        }
        (*c).topo = fim;
        Some(monte().base + ini)
    }
}

/// Devolve um bloco de `bytes` (o mesmo pedido a `aloca`). Com a trava tomada.
pub fn solta(addr: u64, bytes: usize) {
    if addr == 0 {
        return;
    }
    let i = (classe(bytes) - MENOR) as usize;
    // SAFETY: bloco de `aloca`, sem mais ninguém usando.
    unsafe {
        let c = cabeca();
        (addr as *mut u64).write((*c).livres[i]);
        (*c).livres[i] = addr;
    }
}

/// Onde fica a lista de arquivos (0 = ainda não criada). Com a trava tomada.
pub fn raiz_dos_nos() -> *mut u64 {
    // SAFETY: campo do cabeçalho.
    unsafe { &raw mut (*cabeca()).nos }
}

/// Onde fica o que está em trânsito (0 = ainda não criado). Com a trava tomada.
pub fn raiz_da_passagem() -> *mut u64 {
    // SAFETY: campo do cabeçalho.
    unsafe { &raw mut (*cabeca()).passagem }
}

/// Onde ficam os FIFOs abertos (0 = ainda não criado). Com a trava tomada.
pub fn raiz_dos_fifos() -> *mut u64 {
    // SAFETY: campo do cabeçalho.
    unsafe { &raw mut (*cabeca()).fifos }
}

/// Onde ficam as vigias do inotify. Com a trava tomada, ou só para ver se já existem.
pub fn raiz_dos_vigias() -> *mut u64 {
    // SAFETY: campo do cabeçalho.
    unsafe { &raw mut (*cabeca()).vigias }
}

/// Onde fica o registro do IPC SysV. Com a trava tomada.
pub fn raiz_do_sysv() -> *mut u64 {
    // SAFETY: campo do cabeçalho.
    unsafe { &raw mut (*cabeca()).sysv }
}

/// Onde fica a tabela de permissões virtuais. Com a trava tomada, ou só para ver se existe.
pub fn raiz_das_permissoes() -> *mut u64 {
    // SAFETY: campo do cabeçalho.
    unsafe { &raw mut (*cabeca()).perm }
}

/// Vetor na memória comum. Zerado é um vetor vazio. Só se mexe nele com a trava tomada.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Vetor {
    ptr: u64,
    len: u64,
    cap: u64,
}

impl Vetor {
    pub const VAZIO: Vetor = Vetor {
        ptr: 0,
        len: 0,
        cap: 0,
    };

    pub fn len(&self) -> usize {
        self.len as usize
    }

    /// # Safety
    /// `T` é o tipo com que o vetor foi preenchido; a fatia vale até a próxima mudança.
    pub unsafe fn fatia<'a, T: Copy>(&self) -> &'a mut [T] {
        if self.len == 0 {
            return &mut [];
        }
        // SAFETY: `len` elementos escritos em `insere`.
        unsafe { std::slice::from_raw_parts_mut(self.ptr as *mut T, self.len()) }
    }

    pub fn insere<T: Copy>(&mut self, i: usize, v: T) -> Option<()> {
        const { assert!(align_of::<T>() <= 16) };
        if self.len == self.cap {
            let cap = (self.cap * 2).max(4);
            let novo = aloca(cap as usize * size_of::<T>())?;
            // SAFETY: blocos distintos com pelo menos `len` elementos.
            unsafe {
                std::ptr::copy_nonoverlapping(self.ptr as *const T, novo as *mut T, self.len());
            }
            solta(self.ptr, self.cap as usize * size_of::<T>());
            (self.ptr, self.cap) = (novo, cap);
        }
        let p = self.ptr as *mut T;
        // SAFETY: há capacidade para mais um; `i <= len`.
        unsafe {
            std::ptr::copy(p.add(i), p.add(i + 1), self.len() - i);
            p.add(i).write(v);
        }
        self.len += 1;
        Some(())
    }

    pub fn empurra<T: Copy>(&mut self, v: T) -> Option<()> {
        self.insere(self.len(), v)
    }

    pub fn remove<T: Copy>(&mut self, i: usize) {
        let p = self.ptr as *mut T;
        // SAFETY: `i < len`.
        unsafe { std::ptr::copy(p.add(i + 1), p.add(i), self.len() - i - 1) };
        self.len -= 1;
    }

    pub fn solta<T>(&mut self) {
        solta(self.ptr, self.cap as usize * size_of::<T>());
        *self = Vetor::VAZIO;
    }
}
