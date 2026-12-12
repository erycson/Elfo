//! A memória que a árvore de processos divide para o temp FS: uma seção reservada, herdada pelo
//! fork no mesmo endereço (os ponteiros valem em todos), com alocador próprio e uma trava só.

use crate::section;
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::Memory::PAGE_READWRITE;
use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

/// Endereço reservado para os metadados; a memória é cobrada conforme o uso.
const SIZE: u64 = 1 << 30;
const GRAIN: u64 = 1 << 16;
/// Classes de bloco: 2^4 a 2^29 bytes.
const SMALLER: u32 = 4;
const CLASSES: usize = 26;

#[repr(C)]
struct Head {
    /// Próximo byte nunca usado (deslocamento) e fim do commit.
    top: u64,
    with: u64,
    /// Blocos devolvidos, por classe (endereço do primeiro; cada um guarda o próximo).
    free: [u64; CLASSES],
    /// Lista de todos os arquivos.
    nodes: u64,
    /// Descritores em trânsito por `SCM_RIGHTS`.
    passage: u64,
    /// Os FIFOs abertos: (chave, anel).
    fifos: u64,
    /// As vigias do inotify (0 = nenhuma instância ainda).
    watches: u64,
    /// O registro do IPC SysV e das filas POSIX (0 = nenhum ainda).
    sysv: u64,
    /// A tabela de permissões virtuais dos arquivos do disco (0 = nenhuma ainda).
    perm: u64,
}

struct Heap {
    base: u64,
    mutex: HANDLE,
}

// SAFETY: o endereço e o handle valem para o processo inteiro; o acesso é com a trava tomada.
unsafe impl Send for Heap {}
unsafe impl Sync for Heap {}

fn heap() -> &'static Heap {
    static HEAP: OnceLock<Heap> = OnceLock::new();
    HEAP.get_or_init(|| {
        let section = section::create_reserve(SIZE).expect("memoria comum do temp FS");
        let base = section::map(&section, 0, SIZE, PAGE_READWRITE, None)
            .expect("view da memoria comum")
            .base;
        section::commit(base, GRAIN).expect("commit da memoria comum");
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
            let c = base as *mut Head;
            (*c).top = (size_of::<Head>() as u64).next_multiple_of(16);
            (*c).with = GRAIN;
        }
        // A view mantém a seção viva depois de o handle fechar.
        Heap { base, mutex }
    })
}

/// A trava da árvore (reentrante na mesma thread). Tudo o que está na memória comum é lido e
/// escrito com ela.
pub struct Lock(());

impl Drop for Lock {
    fn drop(&mut self) {
        // SAFETY: tomada em `lock`.
        unsafe { ReleaseMutex(heap().mutex) };
    }
}

pub fn lock() -> Lock {
    // SAFETY: mutex do processo. Abandonado (o dono morreu) também passa a ser nosso.
    unsafe { WaitForSingleObject(heap().mutex, u32::MAX) };
    Lock(())
}

fn head() -> *mut Head {
    heap().base as *mut Head
}

fn class(bytes: usize) -> u32 {
    bytes.next_power_of_two().trailing_zeros().max(SMALLER)
}

/// Bloco zerado de pelo menos `bytes` (alinhado a 16). Com a trava tomada.
pub fn allocate(bytes: usize) -> Option<u64> {
    let k = class(bytes);
    let i = (k - SMALLER) as usize;
    if i >= CLASSES {
        return None;
    }
    let size = 1u64 << k;
    // SAFETY: a trava dá acesso exclusivo; os blocos livres são nossos.
    unsafe {
        let c = head();
        let free_slot = (*c).free[i];
        if free_slot != 0 {
            (*c).free[i] = (free_slot as *const u64).read();
            (free_slot as *mut u8).write_bytes(0, size as usize);
            return Some(free_slot);
        }
        let ini = (*c).top;
        let end = ini.checked_add(size).filter(|&f| f <= SIZE)?;
        if end > (*c).with {
            let new = end.next_multiple_of(GRAIN);
            section::commit(heap().base + (*c).with, new - (*c).with).ok()?;
            (*c).with = new;
        }
        (*c).top = end;
        Some(heap().base + ini)
    }
}

/// Devolve um bloco de `bytes` (o mesmo pedido a `allocate`). Com a trava tomada.
pub fn release(addr: u64, bytes: usize) {
    if addr == 0 {
        return;
    }
    let i = (class(bytes) - SMALLER) as usize;
    // SAFETY: bloco de `allocate`, sem mais ninguém usando.
    unsafe {
        let c = head();
        (addr as *mut u64).write((*c).free[i]);
        (*c).free[i] = addr;
    }
}

/// Onde fica a lista de arquivos (0 = ainda não criada). Com a trava tomada.
pub fn nodes_root() -> *mut u64 {
    // SAFETY: campo do cabeçalho.
    unsafe { &raw mut (*head()).nodes }
}

/// Onde fica o que está em trânsito (0 = ainda não criado). Com a trava tomada.
pub fn passage_root() -> *mut u64 {
    // SAFETY: campo do cabeçalho.
    unsafe { &raw mut (*head()).passage }
}

/// Onde ficam os FIFOs abertos (0 = ainda não criado). Com a trava tomada.
pub fn fifos_root() -> *mut u64 {
    // SAFETY: campo do cabeçalho.
    unsafe { &raw mut (*head()).fifos }
}

/// Onde ficam as vigias do inotify. Com a trava tomada, ou só para ver se já existem.
pub fn watches_root() -> *mut u64 {
    // SAFETY: campo do cabeçalho.
    unsafe { &raw mut (*head()).watches }
}

/// Onde fica o registro do IPC SysV. Com a trava tomada.
pub fn sysv_root() -> *mut u64 {
    // SAFETY: campo do cabeçalho.
    unsafe { &raw mut (*head()).sysv }
}

/// Onde fica a tabela de permissões virtuais. Com a trava tomada, ou só para ver se existe.
pub fn permissions_root() -> *mut u64 {
    // SAFETY: campo do cabeçalho.
    unsafe { &raw mut (*head()).perm }
}

/// Vetor na memória comum. Zerado é um vetor vazio. Só se mexe nele com a trava tomada.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Vector {
    ptr: u64,
    len: u64,
    cap: u64,
}

impl Vector {
    pub const EMPTY: Vector = Vector {
        ptr: 0,
        len: 0,
        cap: 0,
    };

    pub fn len(&self) -> usize {
        self.len as usize
    }

    /// # Safety
    /// `T` é o tipo com que o vetor foi preenchido; a fatia vale até a próxima mudança.
    pub unsafe fn slice<'a, T: Copy>(&self) -> &'a mut [T] {
        if self.len == 0 {
            return &mut [];
        }
        // SAFETY: `len` elementos escritos em `insert`.
        unsafe { std::slice::from_raw_parts_mut(self.ptr as *mut T, self.len()) }
    }

    pub fn insert<T: Copy>(&mut self, i: usize, v: T) -> Option<()> {
        const { assert!(align_of::<T>() <= 16) };
        if self.len == self.cap {
            let cap = (self.cap * 2).max(4);
            let new = allocate(cap as usize * size_of::<T>())?;
            // SAFETY: blocos distintos com pelo menos `len` elementos.
            unsafe {
                std::ptr::copy_nonoverlapping(self.ptr as *const T, new as *mut T, self.len());
            }
            release(self.ptr, self.cap as usize * size_of::<T>());
            (self.ptr, self.cap) = (new, cap);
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

    pub fn push<T: Copy>(&mut self, v: T) -> Option<()> {
        self.insert(self.len(), v)
    }

    pub fn remove<T: Copy>(&mut self, i: usize) {
        let p = self.ptr as *mut T;
        // SAFETY: `i < len`.
        unsafe { std::ptr::copy(p.add(i + 1), p.add(i), self.len() - i - 1) };
        self.len -= 1;
    }

    pub fn release<T>(&mut self) {
        release(self.ptr, self.cap as usize * size_of::<T>());
        *self = Vector::EMPTY;
    }
}
