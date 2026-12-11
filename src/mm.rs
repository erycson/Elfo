//! Memória do convidado. Uma arena de endereços é reservada uma vez (sem commit) e todo
//! mapeamento anônimo, de arquivo, ou de imagem (ET_DYN) sai dela. MAP_FIXED dentro da arena
//! faz decommit+commit no mesmo lugar, o que zera o conteúdo como no Linux.
//! Páginas executáveis: a região é escrita em RW, reescrita (int3 nas syscalls e nos fs:)
//! e só depois fica RX (W^X). Região RWX é recusada.

use crate::sys::errno::{EINVAL, EIO, ENOMEM};
use crate::{files, rewrite, trace, veh};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::fs::OpenOptions;
use std::os::windows::fs::FileExt;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_DECOMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_NOACCESS, PAGE_READONLY,
    PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect,
};

pub const PAGE: u64 = 4096;
/// Alinhamento de reserva do Windows (VirtualAlloc usa blocos de 64 KB).
const GRAN: u64 = 0x10000;
/// Espaço de endereços reservado para a arena inteira (sem custo de memória até o commit).
const ARENA_SIZE: u64 = 8 << 30;
const HEAP_RESERVE: u64 = 256 << 20;

pub const PROT_READ: u64 = 1;
pub const PROT_WRITE: u64 = 2;
pub const PROT_EXEC: u64 = 4;
const MAP_FIXED: u64 = 0x10;
const MAP_SHARED: u64 = 0x01;
const MAP_ANONYMOUS: u64 = 0x20;

/// Um mapeamento visível em /proc/self/maps.
#[derive(Clone)]
pub struct Region {
    pub end: u64,
    pub perms: u64,
    pub name: String,
}

struct State {
    arena_base: u64,
    arena_end: u64,
    next: u64,
    heap_base: u64,
    brk: u64,
    heap_committed: u64,
    regions: BTreeMap<u64, Region>,
    /// Mapeamentos MAP_SHARED com escrita: o conteúdo volta para `path` em munmap, msync e saída.
    shared: Vec<Shared>,
}

/// Intervalo [start, end) de um mapeamento compartilhado; `off` é o deslocamento no arquivo.
struct Shared {
    start: u64,
    end: u64,
    path: PathBuf,
    off: u64,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn lock() -> MutexGuard<'static, Option<State>> {
    STATE.lock().expect("mutex de memoria envenenado")
}

fn align_up(v: u64, a: u64) -> u64 {
    (v + a - 1) & !(a - 1)
}

/// Reserva a arena e o heap. Deve ser chamado antes de qualquer outra função deste módulo.
pub fn init() -> Result<(), String> {
    // SAFETY: reserva de endereço sem commit; o resultado é checado.
    let base = unsafe {
        VirtualAlloc(
            std::ptr::null(),
            ARENA_SIZE as usize,
            MEM_RESERVE,
            PAGE_NOACCESS,
        )
    };
    if base.is_null() {
        return Err(format!(
            "nao consegui reservar a arena: {}",
            std::io::Error::last_os_error()
        ));
    }
    let base = base as u64;
    let mut st = State {
        arena_base: base,
        arena_end: base + ARENA_SIZE,
        next: align_up(base, GRAN),
        heap_base: 0,
        brk: 0,
        heap_committed: 0,
        regions: BTreeMap::new(),
        shared: Vec::new(),
    };
    let heap = reserve_in(&mut st, HEAP_RESERVE)?;
    st.heap_base = heap;
    st.brk = heap;
    st.heap_committed = heap;
    *lock() = Some(st);
    trace!("arena em 0x{base:x}, heap em 0x{heap:x}");
    Ok(())
}

fn reserve_in(st: &mut State, len: u64) -> Result<u64, String> {
    let at = st.next;
    let end = at
        .checked_add(align_up(len, GRAN))
        .ok_or("arena esgotada")?;
    if end > st.arena_end {
        return Err("arena esgotada".into());
    }
    st.next = end;
    Ok(at)
}

/// Reserva `len` bytes de endereço (ainda sem commit) na arena, alinhados a 64 KB.
pub fn reserve(len: u64) -> Result<u64, String> {
    reserve_in(lock().as_mut().expect("mm::init nao foi chamado"), len)
}

/// Commit RW de `addr..addr+len`, que deve estar dentro da arena.
pub fn commit_rw(addr: u64, len: u64) -> Result<(), String> {
    // SAFETY: intervalo reservado pela arena; VirtualAlloc falha sem efeito se não for válido.
    let p = unsafe {
        VirtualAlloc(
            addr as *const c_void,
            len as usize,
            MEM_COMMIT,
            PAGE_READWRITE,
        )
    };
    if p.is_null() {
        return Err(format!(
            "commit falhou em 0x{addr:x}: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

/// Um intervalo cabe na arena se começa e termina dentro dela.
fn in_arena(st: &State, addr: u64, len: u64) -> bool {
    addr >= st.arena_base && addr.checked_add(len).is_some_and(|e| e <= st.arena_end)
}

fn to_win(prot: u64) -> u32 {
    match (
        prot & PROT_READ != 0,
        prot & PROT_WRITE != 0,
        prot & PROT_EXEC != 0,
    ) {
        (_, true, _) => PAGE_READWRITE,
        (_, false, true) => PAGE_EXECUTE_READ,
        (true, false, false) => PAGE_READONLY,
        (false, false, false) => PAGE_NOACCESS,
    }
}

/// Aplica a proteção final de uma região já escrita. Região executável é reescrita antes.
fn finish(addr: u64, len: u64, prot: u64) -> Result<(), i64> {
    if prot & PROT_WRITE != 0 && prot & PROT_EXEC != 0 {
        eprintln!("[loader] mapeamento RWX recusado (W^X)");
        return Err(-ENOMEM);
    }
    if prot & PROT_EXEC != 0 {
        veh::add_sites(rewrite::rewrite_range(addr, len as usize));
    }
    let mut old = 0u32;
    // SAFETY: região commitada pela própria arena (ou pela imagem); VirtualProtect valida o intervalo.
    let ok = unsafe { VirtualProtect(addr as *const c_void, len as usize, to_win(prot), &mut old) };
    if ok == 0 { Err(-ENOMEM) } else { Ok(()) }
}

/// Mapeia `len` bytes em `addr`, anônimo ou do arquivo `fd` (MAP_PRIVATE, lido a partir de `off`).
pub fn mmap(addr: u64, len: u64, prot: u64, flags: u64, fd: u64, off: u64) -> i64 {
    if len == 0 {
        return -EINVAL;
    }
    let len = align_up(len, PAGE);
    let fixed = flags & MAP_FIXED != 0;
    let anon = flags & MAP_ANONYMOUS != 0;
    let target = {
        let mut g = lock();
        let st = g.as_mut().expect("mm::init nao foi chamado");
        if fixed {
            if !in_arena(st, addr, len) {
                eprintln!("[loader] MAP_FIXED fora da arena ainda nao suportado (0x{addr:x})");
                return -ENOMEM;
            }
            // Pode não haver commit ainda: a falha de decommit não impede o commit abaixo.
            // SAFETY: intervalo dentro da arena.
            unsafe { VirtualFree(addr as *mut c_void, len as usize, MEM_DECOMMIT) };
            addr
        } else {
            match reserve_in(st, len) {
                Ok(a) => a,
                Err(_) => return -ENOMEM,
            }
        }
    };
    if commit_rw(target, len).is_err() {
        return -ENOMEM;
    }
    if !anon && let Err(e) = fill_from_file(fd, off, target, len) {
        return e;
    }
    if let Err(e) = finish(target, len, prot) {
        return e;
    }
    if !anon && flags & MAP_SHARED != 0 && prot & PROT_WRITE != 0 {
        let Some(path) = files::host_file_path(fd) else {
            return -EINVAL;
        };
        let mut g = lock();
        let st = g.as_mut().expect("mm::init nao foi chamado");
        st.shared.push(Shared {
            start: target,
            end: target + len,
            path,
            off,
        });
    }
    let name = if anon { "[anon]" } else { "[file]" };
    record(target, len, prot, name);
    target as i64
}

fn fill_from_file(fd: u64, off: u64, addr: u64, len: u64) -> Result<(), i64> {
    // SAFETY: região commitada em RW por `mmap`, sem alias.
    let dst = unsafe { crate::mem::slice_mut(addr, len as usize) };
    let mut done = 0usize;
    while done < dst.len() {
        let n = files::pread(fd, off + done as u64, &mut dst[done..])?;
        if n == 0 {
            break;
        }
        done += n;
    }
    Ok(())
}

/// munmap: devolve as páginas ao sistema (decommit). O endereço não é reutilizado.
pub fn munmap(addr: u64, len: u64) -> i64 {
    let len = align_up(len, PAGE);
    let end = addr + len;
    let mut g = lock();
    let st = g.as_mut().expect("mm::init nao foi chamado");
    if !in_arena(st, addr, len) {
        return 0;
    }
    if let Err(e) = writeback(st, addr, end) {
        return e;
    }
    // SAFETY: intervalo dentro da arena.
    unsafe { VirtualFree(addr as *mut c_void, len as usize, MEM_DECOMMIT) };
    split_shared(st, addr, end);
    forget(st, addr, end);
    0
}

/// mremap(old, old_len, new_len): encolhe no lugar ou move para um intervalo novo (MREMAP_MAYMOVE).
/// Mapeamento compartilhado que se move é re-registrado no novo endereço, com o mesmo arquivo.
pub fn mremap(old: u64, old_len: u64, new_len: u64) -> i64 {
    let old_len = align_up(old_len, PAGE);
    let new_len = align_up(new_len, PAGE);
    if new_len == old_len {
        return old as i64;
    }
    if new_len < old_len {
        munmap(old + new_len, old_len - new_len);
        return old as i64;
    }
    let shared = {
        let g = lock();
        let st = g.as_ref().expect("mm::init nao foi chamado");
        st.shared
            .iter()
            .find(|sh| sh.start == old && sh.end == old + old_len)
            .map(|sh| (sh.path.clone(), sh.off))
    };
    let novo = mmap(
        0,
        new_len,
        PROT_READ | PROT_WRITE,
        MAP_ANONYMOUS,
        u64::MAX,
        0,
    );
    if novo < 0 {
        return novo;
    }
    let novo = novo as u64;
    // SAFETY: [old, old+old_len) é um mapeamento commitado e [novo, novo+old_len) é recém-commitado.
    unsafe {
        let src = crate::mem::slice(old, old_len as usize);
        crate::mem::slice_mut(novo, old_len as usize).copy_from_slice(src);
    }
    munmap(old, old_len);
    if let Some((path, off)) = shared {
        let mut g = lock();
        let st = g.as_mut().expect("mm::init nao foi chamado");
        st.shared.push(Shared {
            start: novo,
            end: novo + new_len,
            path,
            off,
        });
    }
    novo as i64
}

/// msync: grava no arquivo o conteúdo de um intervalo compartilhado.
pub fn msync(addr: u64, len: u64) -> i64 {
    let len = align_up(len, PAGE);
    let g = lock();
    let st = g.as_ref().expect("mm::init nao foi chamado");
    match writeback(st, addr, addr + len) {
        Ok(()) => 0,
        Err(e) => e,
    }
}

/// Grava no arquivo todos os mapeamentos compartilhados (chamado na saída do processo).
pub fn flush_shared() {
    let g = lock();
    if let Some(st) = g.as_ref()
        && let Err(e) = writeback(st, 0, u64::MAX)
    {
        eprintln!("[loader] write-back na saida falhou (errno {e})");
    }
}

/// Copia o conteúdo de [lo, hi) de cada mapeamento compartilhado para o seu arquivo.
fn writeback(st: &State, lo: u64, hi: u64) -> Result<(), i64> {
    for sh in &st.shared {
        let a = sh.start.max(lo);
        let b = sh.end.min(hi);
        if a >= b {
            continue;
        }
        // SAFETY: [a, b) está dentro de um mapeamento commitado em RW registrado em `shared`.
        let data = unsafe { crate::mem::slice(a, (b - a) as usize) };
        let file = OpenOptions::new()
            .write(true)
            .open(&sh.path)
            .map_err(|_| -EIO)?;
        let mut done = 0usize;
        let pos = sh.off + (a - sh.start);
        while done < data.len() {
            let n = file
                .seek_write(&data[done..], pos + done as u64)
                .map_err(|_| -EIO)?;
            if n == 0 {
                return Err(-EIO);
            }
            done += n;
        }
    }
    Ok(())
}

/// Remove de `shared` o intervalo [lo, hi), mantendo as sobras das pontas.
fn split_shared(st: &mut State, lo: u64, hi: u64) {
    let mut kept = Vec::with_capacity(st.shared.len());
    for sh in st.shared.drain(..) {
        if sh.end <= lo || sh.start >= hi {
            kept.push(sh);
            continue;
        }
        if sh.start < lo {
            kept.push(Shared {
                start: sh.start,
                end: lo,
                path: sh.path.clone(),
                off: sh.off,
            });
        }
        if sh.end > hi {
            kept.push(Shared {
                start: hi,
                end: sh.end,
                off: sh.off + (hi - sh.start),
                path: sh.path,
            });
        }
    }
    st.shared = kept;
}

/// mprotect: troca a proteção de um intervalo commitado. Para PROT_EXEC, reescreve antes.
pub fn mprotect(addr: u64, len: u64, prot: u64) -> i64 {
    let len = align_up(len, PAGE);
    if prot & PROT_WRITE != 0 && prot & PROT_EXEC != 0 {
        return -ENOMEM;
    }
    if prot & PROT_EXEC != 0 {
        // Volta a RW para poder reescrever o código, depois `finish` aplica a proteção final.
        let mut old = 0u32;
        // SAFETY: intervalo informado pelo convidado; VirtualProtect falha sem efeito se inválido.
        unsafe {
            VirtualProtect(
                addr as *const c_void,
                len as usize,
                PAGE_READWRITE,
                &mut old,
            )
        };
    }
    match finish(addr, len, prot) {
        Ok(()) => {
            record(addr, len, prot, "[anon]");
            0
        }
        Err(e) => e,
    }
}

/// brk(addr): addr == 0 consulta a quebra atual; falha devolve a quebra atual (semântica do Linux).
pub fn brk(addr: u64) -> i64 {
    let mut g = lock();
    let st = g.as_mut().expect("mm::init nao foi chamado");
    if addr == 0 || addr < st.heap_base || addr > st.heap_base + HEAP_RESERVE {
        return st.brk as i64;
    }
    let want = align_up(addr, PAGE);
    if want > st.heap_committed {
        let len = want - st.heap_committed;
        if commit_rw(st.heap_committed, len).is_err() {
            return st.brk as i64;
        }
        st.heap_committed = want;
        let (base, committed) = (st.heap_base, st.heap_committed);
        forget(st, base, committed);
        st.regions.insert(
            base,
            Region {
                end: committed,
                perms: PROT_READ | PROT_WRITE,
                name: "[heap]".into(),
            },
        );
    }
    st.brk = addr;
    addr as i64
}

/// Registra um mapeamento para /proc/self/maps.
pub fn record(addr: u64, len: u64, perms: u64, name: &str) {
    let mut g = lock();
    let st = g.as_mut().expect("mm::init nao foi chamado");
    forget(st, addr, addr + len);
    st.regions.insert(
        addr,
        Region {
            end: addr + len,
            perms,
            name: name.to_string(),
        },
    );
}

/// Remove o intervalo [start, end) do registro, partindo regiões que cruzam a borda.
fn forget(st: &mut State, start: u64, end: u64) {
    let hit: Vec<u64> = st
        .regions
        .range(..end)
        .filter(|(_, r)| r.end > start)
        .map(|(s, _)| *s)
        .collect();
    for s in hit {
        let r = st
            .regions
            .remove(&s)
            .expect("regiao sumiu durante a remocao");
        if s < start {
            st.regions.insert(
                s,
                Region {
                    end: start,
                    ..r.clone()
                },
            );
        }
        if r.end > end {
            st.regions.insert(end, Region { end: r.end, ..r });
        }
    }
}

/// Texto no formato de /proc/self/maps.
pub fn maps_text() -> String {
    let g = lock();
    let Some(st) = g.as_ref() else {
        return String::new();
    };
    let mut out = String::new();
    for (start, r) in &st.regions {
        let perm = |bit: u64, c: char| if r.perms & bit != 0 { c } else { '-' };
        out.push_str(&format!(
            "{:08x}-{:08x} {}{}{}p 00000000 00:00 0          {}\n",
            start,
            r.end,
            perm(PROT_READ, 'r'),
            perm(PROT_WRITE, 'w'),
            perm(PROT_EXEC, 'x'),
            r.name
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const O_RDWR: u64 = 2;
    const O_CREAT: u64 = 0o100;
    const O_TRUNC: u64 = 0o1000;

    #[test]
    fn mapeamento_compartilhado_grava_no_arquivo() {
        let dir = std::env::temp_dir().join(format!("elfo-mm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        files::init(dir.clone(), &[]);
        init().unwrap();
        let fd = files::open("/dado.bin", O_RDWR | O_CREAT | O_TRUNC);
        assert!(fd >= 0, "open devolveu {fd}");
        let zeros = vec![0u8; PAGE as usize];
        assert_eq!(files::write(fd as u64, &zeros), PAGE as i64);
        let addr = mmap(0, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, fd as u64, 0);
        assert!(addr > 0, "mmap devolveu {addr}");
        // SAFETY: página recém-mapeada em RW dentro da arena.
        unsafe { *(addr as *mut u8) = 0xAB };
        assert_eq!(munmap(addr as u64, PAGE), 0);
        let conteudo = std::fs::read(dir.join("dado.bin")).unwrap();
        assert_eq!(
            conteudo[0], 0xAB,
            "write-back do munmap nao chegou ao arquivo"
        );
        files::close(fd as u64);
        std::fs::remove_dir_all(&dir).ok();
    }
}
