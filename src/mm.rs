//! Memória do convidado. Uma arena de endereços é reservada uma vez (sem commit) e todo
//! mapeamento anônimo, de arquivo, ou de imagem (ET_DYN) sai dela. MAP_FIXED dentro da arena
//! faz decommit+commit no mesmo lugar, o que zera o conteúdo como no Linux.
//! Páginas executáveis: a região é escrita em RW, reescrita (int3 nas syscalls e nos fs:)
//! e só depois fica RX (W^X). Região RWX é recusada.

use crate::files::{Fonte, MapSrc};
use crate::ram::Mapa;
use crate::section;
use crate::sys::errno::{EACCES, EINVAL, ENOMEM, EOPNOTSUPP};
use crate::{files, rewrite, trace, veh};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::{Arc, Mutex, MutexGuard};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_DECOMMIT, MEM_PRIVATE, MEM_RESERVE, PAGE_EXECUTE, PAGE_EXECUTE_READ,
    PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect,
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
    /// Views de seção (arquivos e temp FS) que o convidado enxerga.
    views: Vec<SecView>,
    /// Cópias privadas de arquivo, por endereço inicial.
    copias: BTreeMap<u64, Copia>,
}

/// Trecho da arena que é cópia de um arquivo a partir de `off` (mapeamento privado).
#[derive(Clone)]
struct Copia {
    end: u64,
    fonte: Arc<Fonte>,
    off: u64,
    /// Pedida com `MAP_SHARED`: escrever nela não chegaria ao arquivo.
    compartilhada: bool,
}

/// View de seção registrada: o intervalo [start, end) do convidado mostra `src` a partir de `off`.
/// `mapa` são as views do NT (arquivo em RAM pode ter várias). Um `munmap` parcial divide o
/// registro e os pedaços compartilham o mesmo `mapa`; `perms` são os bits PROT_* do convidado.
#[derive(Clone)]
struct SecView {
    start: u64,
    end: u64,
    mapa: Arc<Mapa>,
    off: u64,
    src: MapSrc,
    shared: bool,
    writable: bool,
    perms: u64,
}

impl SecView {
    /// Só view de arquivo do disco, compartilhada e com escrita, tem o que gravar de volta.
    fn do_disco(&self) -> bool {
        self.shared && self.writable && matches!(self.src, MapSrc::File(_))
    }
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
        views: Vec::new(),
        copias: BTreeMap::new(),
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
    // A faixa pode juntar mais de uma reserva, e o VirtualAlloc não atravessa a emenda.
    section::regioes(addr, len, |a, n, _| {
        // SAFETY: intervalo reservado pela arena; VirtualAlloc falha sem efeito se não for válido.
        let p = unsafe { VirtualAlloc(a as *const c_void, n as usize, MEM_COMMIT, PAGE_READWRITE) };
        if p.is_null() { Err(-ENOMEM) } else { Ok(()) }
    })
    .map_err(|_| {
        format!(
            "commit falhou em 0x{addr:x}: {}",
            std::io::Error::last_os_error()
        )
    })
}

/// Devolve a memória privada de [addr, addr+len); views e trechos sem commit ficam como estão.
fn decommit(addr: u64, len: u64) {
    // Falha só em intervalo inválido, e aí não há o que devolver.
    let _ = section::regioes(addr, len, |a, n, info| {
        if info.State == MEM_COMMIT && info.Type == MEM_PRIVATE {
            // SAFETY: região privada commitada da arena do convidado.
            unsafe { VirtualFree(a as *mut c_void, n as usize, MEM_DECOMMIT) };
        }
        Ok(())
    });
}

/// VirtualProtect pedaço a pedaço; erro se algum trecho não estiver mapeado.
fn protege_regioes(addr: u64, len: u64, prot: u32) -> Result<(), i64> {
    section::regioes(addr, len, |a, n, info| {
        if info.State != MEM_COMMIT {
            return Err(-ENOMEM);
        }
        section::protege(a, n, prot)
    })
}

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
    protege_regioes(addr, len, to_win(prot))
}

/// Antes de um `MAP_FIXED`: tira o que houver em [addr, addr+len), que precisa estar na arena.
fn limpa_fixo(st: &mut State, addr: u64, len: u64) -> Result<(), i64> {
    if !addr.is_multiple_of(PAGE) {
        return Err(-EINVAL);
    }
    if !in_arena(st, addr, len) {
        eprintln!("[loader] MAP_FIXED fora da arena ainda nao suportado (0x{addr:x})");
        return Err(-ENOMEM);
    }
    // Recusa antes de mexer em qualquer coisa: de uma view só dá para tirar blocos de 64 KB.
    let end = addr + len;
    let corta = st.views.iter().any(|v| {
        v.start < end
            && v.end > addr
            && ((addr > v.start && !addr.is_multiple_of(GRAN))
                || (end < v.end && !end.is_multiple_of(GRAN)))
    });
    if corta {
        eprintln!("[loader] MAP_FIXED corta uma view fora de 64 KB (0x{addr:x})");
        return Err(-ENOMEM);
    }
    unmap_views(st, addr, end)?;
    decommit(addr, len);
    esquece_copias(st, addr, addr + len);
    Ok(())
}

/// Mapeia `len` bytes em `addr` ou em endereço escolhido pelo sistema, de anônimo ou de arquivo.
/// Arquivo compartilhado com escrita, sem endereço fixo, é uma view da seção do próprio arquivo:
/// sem cópia e sem writeback. O resto vai para a arena como cópia (ver comentários abaixo).
pub fn mmap(addr: u64, len: u64, prot: u64, flags: u64, fd: u64, off: u64) -> i64 {
    if len == 0 {
        return -EINVAL;
    }
    let len = align_up(len, PAGE);
    let fixed = flags & MAP_FIXED != 0;
    // Mapear /dev/zero é o mesmo que pedir memória anônima.
    let anon = flags & MAP_ANONYMOUS != 0 || files::is_zero(fd);
    let shared = flags & MAP_SHARED != 0;
    if !anon && shared && prot & PROT_EXEC == 0 {
        if !fixed {
            return map_file_view(fd, off, len, prot, flags, None);
        }
        // O NT só põe view em endereço e deslocamento múltiplos de 64 KB.
        if addr.is_multiple_of(GRAN) && off.is_multiple_of(GRAN) {
            return map_file_view(fd, off, len, prot, flags, Some(addr));
        }
        if prot & PROT_WRITE != 0 {
            eprintln!("[loader] MAP_FIXED compartilhado com escrita fora de 64 KB (0x{addr:x})");
            return -ENOMEM;
        }
    }
    // Restante vai para a arena como cópia: anônimo, arquivo privado (cópia-na-escrita: nunca grava
    // no arquivo), arquivo executável (reescrito para W^X) e compartilhado só de leitura.
    // A fonte vem antes de mexer no destino: um erro não pode destruir o que o MAP_FIXED cobriria.
    let fonte = if anon {
        None
    } else {
        match files::fonte(fd) {
            Ok(f) => Some(Arc::new(f)),
            Err(e) => return e,
        }
    };
    let target = {
        let mut g = lock();
        let st = g.as_mut().expect("mm::init nao foi chamado");
        let alvo = if fixed {
            if let Err(e) = limpa_fixo(st, addr, len) {
                return e;
            }
            addr
        } else {
            match reserve_in(st, len) {
                Ok(a) => a,
                Err(_) => return -ENOMEM,
            }
        };
        esquece_copias(st, alvo, alvo + len);
        alvo
    };
    if commit_rw(target, len).is_err() {
        return -ENOMEM;
    }
    if let Some(fonte) = fonte {
        // SAFETY: região commitada em RW logo acima, sem alias.
        let dst = unsafe { crate::mem::slice_mut(target, len as usize) };
        if let Err(e) = fonte.le(off, dst) {
            return e;
        }
        let copia = Copia {
            end: target + len,
            fonte,
            off,
            compartilhada: shared,
        };
        let mut g = lock();
        let st = g.as_mut().expect("mm::init nao foi chamado");
        st.copias.insert(target, copia);
    }
    if let Err(e) = finish(target, len, prot) {
        return e;
    }
    let name = if anon { "[anon]" } else { "[file]" };
    record(target, len, prot, name);
    target as i64
}

/// Mapeamento de arquivo por view de seção. O endereço é escolhido pelo sistema (64 KB).
fn map_file_view(fd: u64, off: u64, len: u64, prot: u64, flags: u64, fixo: Option<u64>) -> i64 {
    let shared = flags & MAP_SHARED != 0;
    let writable = prot & PROT_WRITE != 0;
    let src = match files::map_source(fd, shared, writable) {
        Ok(s) => s,
        Err(e) => return e,
    };
    if let Some(a) = fixo {
        let mut g = lock();
        let st = g.as_mut().expect("mm::init nao foi chamado");
        if let Err(e) = limpa_fixo(st, a, len).and_then(|()| section::solta_reserva(a, len)) {
            return e;
        }
    }
    let view = match map_src(&src, off, len, shared, writable, fixo) {
        Ok(v) => v,
        Err(e) => {
            if let Some(a) = fixo {
                section::reserva_de_volta(a, len);
            }
            return e;
        }
    };
    let user = view.user;
    lock()
        .as_mut()
        .expect("mm::init nao foi chamado")
        .views
        .push(SecView {
            start: user,
            end: user + len,
            mapa: view,
            off,
            src,
            shared,
            writable,
            perms: prot,
        });
    record(user, len, prot, "[file]");
    user as i64
}

/// Cria o mapeamento de `src` em [off, off+len).
fn map_src(
    src: &MapSrc,
    off: u64,
    len: u64,
    shared: bool,
    writable: bool,
    at: Option<u64>,
) -> Result<Arc<Mapa>, i64> {
    let prot = section::file_prot(shared, writable);
    match src {
        MapSrc::File(arquivo) => Mapa::de_disco(Arc::clone(arquivo), off, len, prot, at),
        MapSrc::Ram(node) => node.map_em(off, len, prot, at),
    }
}

/// Pedaços de cópias privadas dentro de [start, end): (início, cópia já recortada).
fn copias_em(st: &State, start: u64, end: u64) -> Vec<(u64, Copia)> {
    st.copias
        .range(..end)
        .filter(|(_, c)| c.end > start)
        .map(|(&s, c)| {
            let a = s.max(start);
            let recorte = Copia {
                end: c.end.min(end),
                compartilhada: c.compartilhada,
                fonte: Arc::clone(&c.fonte),
                off: c.off + (a - s),
            };
            (a, recorte)
        })
        .collect()
}

/// Tira [start, end) das cópias privadas, partindo as que cruzam a borda.
fn esquece_copias(st: &mut State, start: u64, end: u64) {
    let hit: Vec<u64> = st
        .copias
        .range(..end)
        .filter(|(_, c)| c.end > start)
        .map(|(s, _)| *s)
        .collect();
    for s in hit {
        let c = st.copias.remove(&s).expect("copia sumiu durante a remocao");
        if s < start {
            st.copias.insert(
                s,
                Copia {
                    end: start,
                    ..c.clone()
                },
            );
        }
        if c.end > end {
            let off = c.off + (end - s);
            st.copias.insert(end, Copia { off, ..c });
        }
    }
}

/// Retira [lo, hi) das views: o trecho fica inacessível e os blocos de 64 KB inteiros dele voltam
/// ao sistema (`Mapa::solta`). Devolve true se alguma
/// view foi tocada.
fn unmap_views(st: &mut State, lo: u64, hi: u64) -> Result<bool, i64> {
    let mut hit = false;
    let mut i = 0;
    while i < st.views.len() {
        let v = &st.views[i];
        if v.start >= hi || v.end <= lo {
            i += 1;
            continue;
        }
        hit = true;
        let sobra = v.start < lo || v.end > hi;
        if sobra || Arc::strong_count(&v.mapa) > 1 {
            let (a, b) = (v.start.max(lo), v.end.min(hi));
            v.mapa.protege(a, b - a, PAGE_NOACCESS)?;
            // Se o trecho vai até o fim desta view, a sobra da última página sai junto.
            let ate = if b == v.end {
                b.next_multiple_of(PAGE)
            } else {
                b
            };
            v.mapa.solta(a, ate)?;
        }
        let v = st.views.remove(i);
        if v.start < lo {
            let mut antes = v.clone();
            antes.end = lo;
            st.views.insert(i, antes);
            i += 1;
        }
        if v.end > hi {
            let mut depois = v.clone();
            depois.start = hi;
            depois.off = v.off + (hi - v.start);
            st.views.insert(i, depois);
            i += 1;
        }
    }
    Ok(hit)
}

/// munmap: devolve as páginas da arena (decommit) ou desfaz as views. O endereço não é reutilizado.
pub fn munmap(addr: u64, len: u64) -> i64 {
    let len = align_up(len, PAGE);
    let end = addr + len;
    let mut g = lock();
    let st = g.as_mut().expect("mm::init nao foi chamado");
    // Views primeiro: as de endereço fixo devolvem o trecho à arena ao sair.
    let tocou = match unmap_views(st, addr, end) {
        Ok(t) => t,
        Err(e) => return e,
    };
    if in_arena(st, addr, len) {
        decommit(addr, len);
        forget(st, addr, end);
        esquece_copias(st, addr, end);
    } else if tocou {
        forget(st, addr, end);
    }
    0
}

/// mremap(old, old_len, new_len): encolhe no lugar ou move para um intervalo novo (MREMAP_MAYMOVE).
/// View de arquivo que se move continua sendo view da mesma seção (mesmo conteúdo).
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
    {
        let mut g = lock();
        let st = g.as_mut().expect("mm::init nao foi chamado");
        if let Some(i) = st
            .views
            .iter()
            .position(|v| v.start == old && v.end.next_multiple_of(PAGE) == old + old_len)
        {
            let (src, off, shared, writable, perms) = {
                let v = &st.views[i];
                (v.src.clone(), v.off, v.shared, v.writable, v.perms)
            };
            let view = match map_src(&src, off, new_len, shared, writable, None) {
                Ok(v) => v,
                Err(e) => return e,
            };
            // Se outro pedaço ainda usa as views antigas, este trecho precisa ficar inacessível.
            if Arc::strong_count(&st.views[i].mapa) > 1
                && let Err(e) = st.views[i].mapa.protege(old, old_len, PAGE_NOACCESS)
            {
                return e;
            }
            let novo = view.user;
            st.views[i] = SecView {
                start: novo,
                end: novo + new_len,
                mapa: view,
                off,
                src,
                shared,
                writable,
                perms,
            };
            forget(st, old, old + old_len);
            drop(g);
            record(novo, new_len, perms, "[file]");
            return novo as i64;
        }
    }
    let (copias, perms, nome) = {
        let g = lock();
        let st = g.as_ref().expect("mm::init nao foi chamado");
        let (perms, nome) = st
            .regions
            .range(..=old)
            .next_back()
            .filter(|(_, r)| r.end > old)
            .map_or((PROT_READ | PROT_WRITE, "[anon]".into()), |(_, r)| {
                (r.perms, r.name.clone())
            });
        (copias_em(st, old, old + old_len), perms, nome)
    };
    // A origem precisa ser legível para a cópia.
    if let Err(e) = finish(old, old_len, perms | PROT_READ & !PROT_EXEC) {
        return e;
    }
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
    for (a, c) in copias {
        let (ini, mut fim) = (novo + (a - old), novo + (c.end - old));
        // Mapeamento de arquivo que cresce mostra mais do arquivo, não zeros.
        if c.end == old + old_len {
            let ja = c.off + (c.end - a);
            // SAFETY: [fim, novo+new_len) é a parte recém-commitada, ainda sem uso.
            let dst = unsafe { crate::mem::slice_mut(fim, (new_len - old_len) as usize) };
            if let Err(e) = c.fonte.le(ja, dst) {
                return e;
            }
            fim = novo + new_len;
        }
        let mut g = lock();
        let st = g.as_mut().expect("mm::init nao foi chamado");
        st.copias.insert(ini, Copia { end: fim, ..c });
    }
    if let Err(e) = finish(novo, new_len, perms) {
        return e;
    }
    record(novo, new_len, perms, &nome);
    munmap(old, old_len);
    novo as i64
}

/// msync: escreve no arquivo o intervalo das views compartilhadas com escrita (NtFlushVirtualMemory).
pub fn msync(addr: u64, len: u64) -> i64 {
    let len = align_up(len, PAGE);
    let end = addr + len;
    let g = lock();
    let st = g.as_ref().expect("mm::init nao foi chamado");
    for v in st
        .views
        .iter()
        .filter(|v| v.do_disco() && v.start < end && v.end > addr)
    {
        let a = v.start.max(addr);
        let b = v.end.min(end);
        if let Err(e) = v.mapa.grava(a, b) {
            return e;
        }
    }
    0
}

/// Escreve no arquivo todas as views compartilhadas com escrita (chamado na saída do processo).
pub fn flush_shared() {
    let g = lock();
    if let Some(st) = g.as_ref() {
        for v in st.views.iter().filter(|v| v.do_disco()) {
            if let Err(e) = v.mapa.grava(v.start, v.end) {
                eprintln!("[loader] flush das views na saida falhou (errno {e})");
            }
        }
    }
}

/// mprotect: troca a proteção de um intervalo commitado. Para PROT_EXEC, reescreve antes.
pub fn mprotect(addr: u64, len: u64, prot: u64) -> i64 {
    let len = align_up(len, PAGE);
    if prot & PROT_WRITE != 0 && prot & PROT_EXEC != 0 {
        return -ENOMEM;
    }
    if prot & PROT_WRITE != 0
        && lock().as_ref().is_some_and(|st| {
            copias_em(st, addr, addr + len)
                .iter()
                .any(|(_, c)| c.compartilhada)
        })
    {
        eprintln!("[loader] mprotect de escrita em mapa compartilhado copiado (0x{addr:x})");
        return -EACCES;
    }
    if prot & PROT_EXEC != 0 {
        // Volta a RW para poder reescrever o código, depois `finish` aplica a proteção final.
        // Trecho não mapeado é recusado logo abaixo, por `finish`.
        let _ = protege_regioes(addr, len, PAGE_READWRITE);
    }
    let resultado = protege_faixa(addr, len, prot);
    match resultado {
        Ok(()) => {
            reprotege(addr, len, prot);
            0
        }
        Err(e) => e,
    }
}

/// A faixa do mprotect pode juntar arena e mapeamentos de arquivo. Em cada view (várias seções e
/// placeholders) o próprio mapa aplica pedaço a pedaço e guarda o ajuste; o resto vai por `finish`.
fn protege_faixa(addr: u64, len: u64, prot: u64) -> Result<(), i64> {
    if prot & PROT_EXEC != 0 {
        return finish(addr, len, prot);
    }
    let end = addr.checked_add(len).ok_or(-ENOMEM)?;
    let mut partes: Vec<(Arc<Mapa>, u64, u64)> = lock()
        .as_ref()
        .expect("mm::init nao foi chamado")
        .views
        .iter()
        .filter(|v| v.start < end && v.end > addr)
        .map(|v| (Arc::clone(&v.mapa), v.start.max(addr), v.end.min(end)))
        .collect();
    partes.sort_by_key(|p| p.1);
    let mut feito = addr;
    for (mapa, a, b) in partes {
        if feito < a {
            finish(feito, a - feito, prot)?;
        }
        mapa.protege(a, b - a, to_win(prot))?;
        feito = b;
    }
    if feito < end {
        finish(feito, end - feito, prot)?;
    }
    Ok(())
}

/// Troca as permissões registradas em [addr, addr+len) sem perder o nome de cada região.
fn reprotege(addr: u64, len: u64, perms: u64) {
    let mut g = lock();
    let st = g.as_mut().expect("mm::init nao foi chamado");
    let end = addr + len;
    let trechos: Vec<(u64, u64, String)> = st
        .regions
        .range(..end)
        .filter(|(_, r)| r.end > addr)
        .map(|(&s, r)| (s.max(addr), r.end.min(end), r.name.clone()))
        .collect();
    forget(st, addr, end);
    let anon = |fim| Region {
        end: fim,
        perms,
        name: "[anon]".into(),
    };
    let mut pos = addr;
    for (a, b, name) in trechos {
        if a > pos {
            st.regions.insert(pos, anon(a));
        }
        st.regions.insert(
            a,
            Region {
                end: b,
                perms,
                name,
            },
        );
        pos = b;
    }
    if pos < end {
        st.regions.insert(pos, anon(end));
    }
}

const MADV_DONTNEED: u64 = 4;
const MADV_FREE: u64 = 8;
const MADV_REMOVE: u64 = 9;

/// madvise: devolve memória sem desmapear. `DONTNEED` em memória anônima faz a próxima leitura
/// ver zeros, e em cópia privada de arquivo relê o arquivo; `FREE` (só anônima) deixa o Windows
/// descartar quando precisar; `REMOVE` fura o arquivo em RAM. Os demais conselhos são só dicas.
pub fn madvise(addr: u64, len: u64, advice: u64) -> i64 {
    if !addr.is_multiple_of(PAGE) || !matches!(advice, 0..=4 | 8..=21) {
        return -EINVAL;
    }
    let len = align_up(len, PAGE);
    let Some(end) = addr.checked_add(len) else {
        return -EINVAL;
    };
    let mut anon = Vec::new();
    let mut arquivos = Vec::new();
    let copias;
    {
        let g = lock();
        let st = g.as_ref().expect("mm::init nao foi chamado");
        let mut coberto = 0;
        for (&s, r) in st.regions.range(..end).filter(|(_, r)| r.end > addr) {
            let (a, b) = (s.max(addr), r.end.min(end));
            coberto += b - a;
            if matches!(r.name.as_str(), "[anon]" | "[heap]" | "[stack]") && in_arena(st, a, b - a)
            {
                anon.push((a, b - a));
            }
        }
        if coberto < len {
            return -ENOMEM;
        }
        for v in st.views.iter().filter(|v| v.start < end && v.end > addr) {
            let a = v.start.max(addr);
            let n = v.end.min(end) - a;
            arquivos.push((v.src.clone(), v.shared, v.off + (a - v.start), n));
        }
        copias = copias_em(st, addr, end);
    }
    match advice {
        MADV_FREE if !copias.is_empty() || !arquivos.is_empty() => return -EINVAL,
        MADV_DONTNEED | MADV_FREE => {
            for (a, c) in copias {
                if let Err(e) = recarrega(a, &c) {
                    return e;
                }
            }
            for (a, n) in anon {
                if let Err(e) = devolve(a, n, advice == MADV_FREE) {
                    return e;
                }
            }
        }
        MADV_REMOVE => {
            if !copias.is_empty() {
                return -EACCES;
            }
            if !anon.is_empty() {
                return -EINVAL;
            }
            for (src, shared, off, n) in arquivos {
                let r = match src {
                    MapSrc::Ram(node) if shared => node.fura(off, n),
                    MapSrc::File(f) if shared => files::fura_mapeado(&f, off, n),
                    _ => Err(-EOPNOTSUPP),
                };
                if let Err(e) = r {
                    return e;
                }
            }
        }
        _ => {}
    }
    0
}

/// Descarta o que foi escrito na cópia privada [addr, c.end) e lê o arquivo de novo, mantendo a
/// proteção de cada trecho.
fn recarrega(addr: u64, c: &Copia) -> Result<(), i64> {
    section::regioes(addr, c.end - addr, |a, n, info| {
        if info.State != MEM_COMMIT {
            return Ok(());
        }
        // SAFETY: região commitada da arena do convidado.
        unsafe { VirtualFree(a as *mut c_void, n as usize, MEM_DECOMMIT) };
        commit_rw(a, n).map_err(|_| -ENOMEM)?;
        // SAFETY: recém-commitada em RW, sem alias.
        let dst = unsafe { crate::mem::slice_mut(a, n as usize) };
        c.fonte.le(c.off + (a - addr), dst)?;
        // Código volta com as instruções originais: reescreve antes de proteger.
        if info.Protect & (PAGE_EXECUTE | PAGE_EXECUTE_READ) != 0 {
            veh::add_sites(rewrite::rewrite_range(a, n as usize));
        }
        let mut old = 0u32;
        // SAFETY: o mesmo trecho, commitado.
        let ok = unsafe { VirtualProtect(a as *const c_void, n as usize, info.Protect, &mut old) };
        if ok == 0 { Err(-ENOMEM) } else { Ok(()) }
    })
}

/// Páginas commitadas de memória anônima: `preguicoso` só as marca como descartáveis; senão são
/// devolvidas já e voltam zeradas, com a mesma proteção.
fn devolve(addr: u64, len: u64, preguicoso: bool) -> Result<(), i64> {
    section::regioes(addr, len, |a, n, info| {
        if info.State != MEM_COMMIT {
            return Ok(());
        }
        if preguicoso {
            section::descarta(a, n);
            return Ok(());
        }
        // SAFETY: região commitada da arena do convidado.
        unsafe { VirtualFree(a as *mut c_void, n as usize, MEM_DECOMMIT) };
        // SAFETY: o mesmo intervalo, ainda reservado.
        let p = unsafe { VirtualAlloc(a as *const c_void, n as usize, MEM_COMMIT, info.Protect) };
        if p.is_null() { Err(-ENOMEM) } else { Ok(()) }
    })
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
    /// Os testes deste módulo usam o estado global de `mm`: rodam um de cada vez.
    static TRAVA: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn mapeamento_privado_do_disco_nao_grava_no_arquivo() {
        let _t = TRAVA.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("elfo-mmp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        files::init(dir.clone(), &["/tmp".to_string()]);
        init().unwrap();
        let mut conteudo = vec![0u8; PAGE as usize];
        conteudo[..4].copy_from_slice(b"ABCD");
        let fd = files::open("/priv.bin", O_RDWR | O_CREAT | O_TRUNC);
        assert!(fd >= 0, "open devolveu {fd}");
        assert_eq!(files::write(fd as u64, &conteudo), PAGE as i64);
        // Privado: cópia na arena (não é view). A escrita fica na cópia e msync não toca o arquivo.
        let addr = mmap(0, PAGE, PROT_READ | PROT_WRITE, 0x02, fd as u64, 0);
        assert!(addr > 0, "mmap privado devolveu {addr}");
        // SAFETY: página privada mapeada em RW.
        unsafe {
            assert_eq!(*(addr as *const u8), b'A');
            *(addr as *mut u8) = b'Z';
            assert_eq!(
                *(addr as *const u8),
                b'Z',
                "a cópia privada não aceitou a escrita"
            );
        }
        assert_eq!(msync(addr as u64, PAGE), 0);
        assert_eq!(&std::fs::read(dir.join("priv.bin")).unwrap()[..4], b"ABCD");
        assert_eq!(munmap(addr as u64, PAGE), 0);
        files::close(fd as u64);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mapeamento_compartilhado_do_disco_e_do_temp_fs_por_secao() {
        let _t = TRAVA.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("elfo-mm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        files::init(dir.clone(), &["/tmp".to_string()]);
        init().unwrap();
        let zeros = vec![0u8; PAGE as usize];

        // Disco: a view é a seção do arquivo; a escrita pelo ponteiro aparece no arquivo.
        let fd = files::open("/dado.bin", O_RDWR | O_CREAT | O_TRUNC);
        assert!(fd >= 0, "open devolveu {fd}");
        assert_eq!(files::write(fd as u64, &zeros), PAGE as i64);
        let addr = mmap(0, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, fd as u64, 0);
        assert!(addr > 0, "mmap devolveu {addr}");
        // SAFETY: página mapeada em RW por uma view viva.
        unsafe { *(addr as *mut u8) = 0xAB };
        assert_eq!(msync(addr as u64, PAGE), 0);
        assert_eq!(std::fs::read(dir.join("dado.bin")).unwrap()[0], 0xAB);
        assert_eq!(munmap(addr as u64, PAGE), 0);
        files::close(fd as u64);

        // Temp FS: a faixa é feita das seções dos segmentos; crescer o arquivo não mexe nela.
        let fd = files::open("/tmp/x.bin", O_RDWR | O_CREAT | O_TRUNC);
        assert!(fd >= 0, "open devolveu {fd}");
        assert_eq!(files::write(fd as u64, &zeros), PAGE as i64);
        let addr = mmap(0, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, fd as u64, 0);
        assert!(addr > 0, "mmap em RAM devolveu {addr}");
        // SAFETY: página mapeada em RW por uma view viva.
        unsafe { *(addr as *mut u8) = 0xCD };
        // Cresce o arquivo com o mapeamento ativo.
        assert_eq!(
            files::pwrite(fd as u64, 5 * PAGE, &[7u8; PAGE as usize]),
            Ok(PAGE as usize)
        );
        // SAFETY: o mapeamento não muda quando o arquivo cresce.
        assert_eq!(
            unsafe { *(addr as *const u8) },
            0xCD,
            "view perdeu o conteudo ao crescer"
        );
        let mut buf = [0u8; 1];
        assert_eq!(files::pread(fd as u64, 0, &mut buf), Ok(1));
        assert_eq!(buf[0], 0xCD);
        assert_eq!(munmap(addr as u64, PAGE), 0);
        files::close(fd as u64);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn munmap_parcial_do_disco_devolve_o_endereco() {
        let _t = TRAVA.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("elfo-mmu-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        files::init(dir.clone(), &["/tmp".to_string()]);
        init().unwrap();
        let fd = files::open("/grande.bin", O_RDWR | O_CREAT | O_TRUNC);
        assert!(fd >= 0, "open devolveu {fd}");
        // Tamanho fora de múltiplo de página, para a view terminar numa página parcial.
        let conteudo = vec![9u8; (256 << 10) + 100];
        assert_eq!(files::write(fd as u64, &conteudo), conteudo.len() as i64);
        let tam = conteudo.len() as u64;
        let addr = mmap(0, tam, PROT_READ | PROT_WRITE, MAP_SHARED, fd as u64, 0);
        assert!(addr > 0, "mmap devolveu {addr}");
        let addr = addr as u64;
        assert_eq!(munmap(addr + (64 << 10), 128 << 10), 0);
        assert!(!detido(addr + (64 << 10)));
        assert!(!detido(addr + (192 << 10) - PAGE));
        // SAFETY: as duas pontas continuam mapeadas em RW.
        unsafe {
            assert_eq!(*(addr as *const u8), 9);
            *((addr + (200 << 10)) as *mut u8) = 1;
        }
        assert_eq!(msync(addr + (192 << 10), 4 << 10), 0);
        assert_eq!(std::fs::read(dir.join("grande.bin")).unwrap()[200 << 10], 1);
        // O resto sai por inteiro, inclusive a última página parcial.
        assert_eq!(munmap(addr, 64 << 10), 0);
        assert_eq!(munmap(addr + (192 << 10), tam - (192 << 10)), 0);
        assert!(!detido(addr + (256 << 10)));
        files::close(fd as u64);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn dontneed_em_copia_privada_rele_o_arquivo() {
        const MADV_NORMAL: u64 = 0;
        let _t = TRAVA.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("elfo-mmd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        files::init(dir.clone(), &["/tmp".to_string()]);
        init().unwrap();
        let conteudo: Vec<u8> = (0..4 * PAGE).map(|i| (i / PAGE) as u8 + 1).collect();
        for caminho in ["/priv.bin", "/tmp/priv.bin"] {
            let fd = files::open(caminho, O_RDWR | O_CREAT | O_TRUNC);
            assert!(fd >= 0, "{caminho}: open devolveu {fd}");
            assert_eq!(files::write(fd as u64, &conteudo), conteudo.len() as i64);
            // Duas páginas do arquivo a partir da segunda.
            let a = mmap(0, 2 * PAGE, PROT_READ | PROT_WRITE, 0x02, fd as u64, PAGE);
            assert!(a > 0, "{caminho}: mmap devolveu {a}");
            let a = a as u64;
            files::close(fd as u64);
            let byte = |x: u64| {
                // SAFETY: página mapeada e legível.
                unsafe { *(x as *const u8) }
            };
            let escreve = |x: u64| {
                // SAFETY: página mapeada em RW.
                unsafe { *(x as *mut u8) = 99 }
            };
            escreve(a);
            escreve(a + PAGE);
            assert_eq!(madvise(a, PAGE, MADV_NORMAL), 0);
            assert_eq!(byte(a), 99);
            assert_eq!(madvise(a, PAGE, MADV_FREE), -EINVAL);
            // Só a segunda página, e ela era só de leitura.
            assert_eq!(mprotect(a + PAGE, PAGE, PROT_READ), 0);
            assert_eq!(madvise(a + PAGE, PAGE, MADV_DONTNEED), 0);
            assert_eq!((byte(a), byte(a + PAGE)), (99, 3), "{caminho}");
            let mut protecao = 0;
            section::regioes(a + PAGE, PAGE, |_, _, info| {
                protecao = info.Protect;
                Ok(())
            })
            .unwrap();
            assert_eq!(protecao, PAGE_READONLY);
            // mremap leva a origem junto e o crescimento mostra o resto do arquivo.
            assert_eq!(mprotect(a + PAGE, PAGE, PROT_READ | PROT_WRITE), 0);
            let b = mremap(a, 2 * PAGE, 3 * PAGE);
            assert!(b > 0, "mremap devolveu {b}");
            let b = b as u64;
            assert_eq!((byte(b), byte(b + PAGE), byte(b + 2 * PAGE)), (99, 3, 4));
            escreve(b + 2 * PAGE);
            assert_eq!(madvise(b, 3 * PAGE, MADV_DONTNEED), 0);
            assert_eq!((byte(b), byte(b + PAGE), byte(b + 2 * PAGE)), (2, 3, 4));
            assert_eq!(munmap(b, 3 * PAGE), 0);
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A página em `a` aceita escrita.
    fn gravavel(a: u64) -> bool {
        use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: VirtualQuery só consulta o endereço.
        unsafe {
            VirtualQuery(
                a as *const c_void,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        info.Protect == PAGE_READWRITE
    }

    /// Algum mapeamento de arquivo ainda detém `a`.
    fn detido(a: u64) -> bool {
        lock()
            .as_ref()
            .expect("mm::init nao foi chamado")
            .views
            .iter()
            .any(|v| v.mapa.cobre(a))
    }

    /// A página em `a` é view acessível (o contrário é placeholder: o acesso falha).
    fn acessivel(a: u64) -> bool {
        let mut ok = false;
        section::regioes(a, PAGE, |_, _, info| {
            ok = info.State == MEM_COMMIT && info.Protect != PAGE_NOACCESS;
            Ok(())
        })
        .unwrap();
        ok
    }

    #[test]
    fn view_do_disco_acompanha_o_tamanho_do_arquivo() {
        let _t = TRAVA.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("elfo-mmc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        files::init(dir.clone(), &["/tmp".to_string()]);
        init().unwrap();
        let host = dir.join("cresce.bin");
        let fd = files::open("/cresce.bin", O_RDWR | O_CREAT | O_TRUNC) as u64;
        // Arquivo vazio mapeado em 1 MB: nada é acessível ainda.
        let a = mmap(0, 1 << 20, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        assert!(a > 0, "mmap devolveu {a}");
        let a = a as u64;
        let byte = |x: u64| {
            // SAFETY: só chamado em página que o teste confirmou ser view.
            unsafe { *(x as *const u8) }
        };
        let confere = |tam: u64| {
            let fim = tam.next_multiple_of(PAGE);
            if tam > 0 {
                assert!(acessivel(a + fim - PAGE), "tam={tam}");
            }
            assert!(!acessivel(a + fim), "tam={tam}");
        };
        confere(0);
        // Cresce por ftruncate e por escrita.
        assert_eq!(files::truncate(fd, 100), 0);
        crate::ram::acompanha_disco();
        confere(100);
        // SAFETY: primeira página é view em RW.
        unsafe { *(a as *mut u8) = 7 };
        assert_eq!(files::pwrite(fd, 70_000, b"fim"), Ok(3));
        crate::ram::acompanha_disco();
        confere(70_003);
        assert_eq!((byte(a), byte(a + 70_000)), (7, b'f'));
        // mprotect cruzando view e placeholder, mantido quando o arquivo cresce.
        assert_eq!(mprotect(a, 1 << 20, PROT_READ), 0);
        assert_eq!(files::truncate(fd, 200_000), 0);
        crate::ram::acompanha_disco();
        let mut protecao = 0;
        section::regioes(a + 150_000, PAGE, |_, _, info| {
            protecao = info.Protect;
            Ok(())
        })
        .unwrap();
        assert_eq!(protecao, PAGE_READONLY);
        assert_eq!(mprotect(a, 1 << 20, PROT_READ | PROT_WRITE), 0);
        // SAFETY: página dentro do arquivo, em RW.
        unsafe { *((a + 150_000) as *mut u8) = 8 };
        // Corte com a view ativa (o Windows recusaria sem soltá-la).
        assert_eq!(files::truncate(fd, 5000), 0);
        confere(5000);
        assert_eq!(std::fs::metadata(&host).unwrap().len(), 5000);
        assert_eq!((byte(a), byte(a + 4999)), (7, 0));
        // PUNCH_HOLE e MADV_REMOVE no arquivo mapeado.
        // SAFETY: página dentro do arquivo, em RW.
        unsafe { *((a + 4097) as *mut u8) = 9 };
        assert_eq!(files::fallocate(fd, 3, 4096, 904), 0);
        assert_eq!((byte(a), byte(a + 4097)), (7, 0));
        assert_eq!(madvise(a, PAGE, MADV_REMOVE), 0);
        assert_eq!(byte(a), 0);
        // O_TRUNC por outra abertura.
        let outro = files::open("/cresce.bin", O_RDWR | O_TRUNC);
        assert!(outro >= 0, "open com O_TRUNC devolveu {outro}");
        crate::ram::acompanha_disco();
        confere(0);
        assert_eq!(files::pwrite(fd, 0, b"volta"), Ok(5));
        crate::ram::acompanha_disco();
        confere(5);
        assert_eq!(byte(a), b'v');
        // SAFETY: primeira página é view em RW.
        unsafe { *(a as *mut u8) = b'V' };
        assert_eq!(msync(a, 1 << 20), 0);
        assert_eq!(std::fs::read(&host).unwrap(), b"Volta");
        // Parte desmapeada não volta quando o arquivo cresce.
        assert_eq!(munmap(a + (64 << 10), 64 << 10), 0);
        assert_eq!(files::truncate(fd, 1 << 20), 0);
        crate::ram::acompanha_disco();
        assert!(!detido(a + (64 << 10)) && acessivel(a + (128 << 10)));
        assert!(acessivel(a + (64 << 10) - PAGE));
        assert_eq!(munmap(a, 1 << 20), 0);
        files::close(fd);
        files::close(outro as u64);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn map_fixed_compartilhado_e_view_de_verdade() {
        const G: u64 = 0x10000;
        let _t = TRAVA.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("elfo-mmf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        files::init(dir.clone(), &["/tmp".to_string()]);
        init().unwrap();
        let byte = |x: u64| {
            // SAFETY: página mapeada e legível.
            unsafe { *(x as *const u8) }
        };
        let poe = |x: u64, v: u8| {
            // SAFETY: página mapeada em RW.
            unsafe { *(x as *mut u8) = v }
        };
        for caminho in ["/fixo.bin", "/tmp/fixo.bin"] {
            let fd = files::open(caminho, O_RDWR | O_CREAT | O_TRUNC) as u64;
            assert_eq!(files::truncate(fd, G), 0);
            // Reserva do convidado (como num anel): o dobro do arquivo, mais uma página à parte.
            let base = mmap(0, 4 * G, PROT_READ | PROT_WRITE, 0x02 | MAP_ANONYMOUS, 0, 0);
            assert!(base > 0);
            let base = base as u64;
            poe(base, 1);
            poe(base + 3 * G, 3);
            let fixo = MAP_SHARED | MAP_FIXED;
            let rw = PROT_READ | PROT_WRITE;
            for a in [base + G, base + 2 * G] {
                assert_eq!(mmap(a, G, rw, fixo, fd, 0), a as i64, "{caminho}");
            }
            // As duas views e o arquivo são a mesma memória; os vizinhos continuam.
            poe(base + G + 5, 42);
            assert_eq!(byte(base + 2 * G + 5), 42);
            let mut lido = [0u8];
            assert_eq!(files::pread(fd, 5, &mut lido), Ok(1));
            assert_eq!(lido[0], 42);
            assert_eq!((byte(base), byte(base + 3 * G)), (1, 3));
            // mprotect atravessando reserva, views e reserva.
            assert_eq!(mprotect(base, 4 * G, PROT_READ), 0, "{caminho}");
            assert_eq!(mprotect(base, 4 * G, rw), 0);
            // Anônimo por cima de uma das views: volta a ser memória zerada da arena.
            let anon = MAP_FIXED | MAP_ANONYMOUS | 0x02;
            assert_eq!(mmap(base + G, G, rw, anon, 0, 0), (base + G) as i64);
            assert_eq!(byte(base + G + 5), 0);
            poe(base + G + 5, 9);
            assert_eq!(byte(base + 2 * G + 5), 42);
            // Anônimo atravessando a emenda entre reservas, e desmapear tudo.
            assert_eq!(mmap(base, 4 * G, rw, anon, 0, 0), base as i64, "{caminho}");
            assert_eq!(byte(base + 2 * G + 5), 0);
            assert_eq!(mmap(base + G, G, rw, fixo, fd, 0), (base + G) as i64);
            assert_eq!(byte(base + G + 5), 42);
            assert_eq!(munmap(base, 4 * G), 0);
            assert_eq!(mmap(base, 4 * G, rw, anon, 0, 0), base as i64);
            poe(base + 3 * G, 7);
            // Fora de 64 KB o Windows não põe view.
            assert_eq!(mmap(base + PAGE, PAGE, rw, fixo, fd, 0), -ENOMEM);
            // Cortar uma view fora de 64 KB é recusado sem estragá-la.
            assert_eq!(mmap(base + G, G, rw, fixo, fd, 0), (base + G) as i64);
            assert_eq!(mmap(base + G + PAGE, PAGE, rw, anon, 0, 0), -ENOMEM);
            poe(base + G + PAGE, 5);
            assert_eq!(byte(base + G + PAGE), 5);
            // mprotect atravessando arena e view vale também depois de o arquivo mudar.
            assert_eq!(mprotect(base, 2 * G, PROT_READ), 0);
            assert_eq!(files::truncate(fd, 2 * G), 0);
            crate::ram::acompanha_disco();
            assert!(!gravavel(base + G), "{caminho}");
            assert_eq!(mprotect(base, 2 * G, rw), 0);
            assert_eq!(files::truncate(fd, G), 0);
            // View menor que 64 KB: sai inteira por baixo de um anônimo.
            assert_eq!(munmap(base + G, G), 0);
            assert_eq!(mmap(base + G, PAGE, rw, fixo, fd, 0), (base + G) as i64);
            assert_eq!(mmap(base + G, G, rw, anon, 0, 0), (base + G) as i64);
            assert_eq!(byte(base + G + 5), 0);
            // Compartilhado fora de 64 KB só de leitura é cópia, e não aceita virar gravável.
            let ro = PROT_READ;
            assert_eq!(
                mmap(base + PAGE, PAGE, ro, fixo, fd, 0),
                (base + PAGE) as i64
            );
            assert_eq!(mprotect(base + PAGE, PAGE, rw), -EACCES);
            assert_eq!(munmap(base, 4 * G), 0);
            files::close(fd);
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
