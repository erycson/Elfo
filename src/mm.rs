//! Memória do convidado. Uma arena de endereços é reservada uma vez (sem commit) e todo
//! mapeamento anônimo, de arquivo, ou de imagem (ET_DYN) sai dela. MAP_FIXED dentro da arena
//! faz decommit+commit no mesmo lugar, o que zera o conteúdo como no Linux.
//! Páginas executáveis: a região é escrita em RW, reescrita (int3 nas syscalls e nos fs:)
//! e só depois fica RX (W^X). Região RWX é recusada.

use crate::files::MapSrc;
use crate::ram::RamNode;
use crate::section::{self, View};
use crate::sys::errno::{EINVAL, ENOMEM};
use crate::{files, rewrite, trace, veh};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::{Arc, Mutex, MutexGuard};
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
    /// Views de seção (arquivos e temp FS) que o convidado enxerga.
    views: Vec<SecView>,
}

/// View de seção registrada: o intervalo [start, end) do convidado mostra `src` a partir de `off`.
/// `base` é a base do NT (para NtUnmapViewOfSection); `perms` são os bits PROT_* do convidado.
#[derive(Clone)]
struct SecView {
    start: u64,
    end: u64,
    base: u64,
    off: u64,
    src: MapSrc,
    shared: bool,
    writable: bool,
    perms: u64,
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

/// Mapeia `len` bytes em `addr` ou em endereço escolhido pelo sistema, de anônimo ou de arquivo.
/// Arquivo compartilhado com escrita, sem endereço fixo, é uma view da seção do próprio arquivo:
/// sem cópia e sem writeback. O resto vai para a arena como cópia (ver comentários abaixo).
pub fn mmap(addr: u64, len: u64, prot: u64, flags: u64, fd: u64, off: u64) -> i64 {
    if len == 0 {
        return -EINVAL;
    }
    let len = align_up(len, PAGE);
    let fixed = flags & MAP_FIXED != 0;
    let anon = flags & MAP_ANONYMOUS != 0;
    let shared = flags & MAP_SHARED != 0;
    if !anon && shared && !fixed && prot & PROT_EXEC == 0 {
        return map_file_view(fd, off, len, prot, flags);
    }
    if !anon && shared && fixed && prot & PROT_WRITE != 0 {
        // View de seção em endereço fixo dentro da arena exige placeholders do NT (pendente).
        eprintln!("[loader] MAP_FIXED compartilhado com escrita ainda nao suportado (0x{addr:x})");
        return -ENOMEM;
    }
    // Restante vai para a arena como cópia: anônimo, arquivo privado (cópia-na-escrita: nunca grava
    // no arquivo), arquivo executável (reescrito para W^X) e compartilhado só de leitura.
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
    let name = if anon { "[anon]" } else { "[file]" };
    record(target, len, prot, name);
    target as i64
}

/// Mapeamento de arquivo por view de seção. O endereço é escolhido pelo sistema (64 KB).
fn map_file_view(fd: u64, off: u64, len: u64, prot: u64, flags: u64) -> i64 {
    let shared = flags & MAP_SHARED != 0;
    let writable = prot & PROT_WRITE != 0;
    let src = match files::map_source(fd, shared, writable) {
        Ok(s) => s,
        Err(e) => return e,
    };
    // O NT só mapeia até o tamanho exato do arquivo (a seção tem esse tamanho). A sobra da última
    // página lê zero, como no Linux; páginas inteiras além do EOF não ganham view (no Linux dão
    // SIGBUS). É a diferença documentada no DEGRAUS.md.
    let size = match files::fstat_info(fd) {
        Ok((_, size, _)) => size,
        Err(e) => return e,
    };
    if off >= size {
        return -EINVAL;
    }
    let mlen = len.min(size - off);
    let view = match map_src(&src, off, mlen, shared, writable, None) {
        Ok(v) => v,
        Err(e) => return e,
    };
    lock()
        .as_mut()
        .expect("mm::init nao foi chamado")
        .views
        .push(SecView {
            start: view.user,
            end: view.user + mlen,
            base: view.base,
            off,
            src,
            shared,
            writable,
            perms: prot,
        });
    record(view.user, len, prot, "[file]");
    view.user as i64
}

/// Cria a view de `src` em [off, off+len). `at` é o endereço do convidado quando é fixo.
fn map_src(
    src: &MapSrc,
    off: u64,
    len: u64,
    shared: bool,
    writable: bool,
    at: Option<u64>,
) -> Result<View, i64> {
    let prot = section::file_prot(shared, writable);
    match src {
        MapSrc::File(sec) => section::map(sec, off, len, prot, at),
        MapSrc::Ram(node) => node.map(off, len, prot, at),
    }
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

/// Desfaz as views que cruzam [lo, hi). As pontas que sobram são remapeadas no mesmo endereço.
/// Devolve true se alguma view foi tocada.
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
        let v = st.views.remove(i);
        section::unmap(v.base);
        let mut pieces = Vec::with_capacity(2);
        if v.start < lo {
            pieces.push((v.start, lo));
        }
        if v.end > hi {
            pieces.push((hi, v.end));
        }
        for (start, end) in pieces {
            let off = v.off + (start - v.start);
            let view = map_src(&v.src, off, end - start, v.shared, v.writable, Some(start))?;
            st.views.push(SecView {
                start,
                end,
                base: view.base,
                off,
                src: v.src.clone(),
                shared: v.shared,
                writable: v.writable,
                perms: v.perms,
            });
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
    if in_arena(st, addr, len) {
        // SAFETY: intervalo dentro da arena.
        unsafe { VirtualFree(addr as *mut c_void, len as usize, MEM_DECOMMIT) };
        forget(st, addr, end);
        return 0;
    }
    match unmap_views(st, addr, end) {
        Ok(true) => {
            forget(st, addr, end);
            0
        }
        Ok(false) => 0,
        Err(e) => e,
    }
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
            section::unmap(st.views[i].base);
            let novo = view.user;
            st.views[i] = SecView {
                start: novo,
                end: novo + new_len,
                base: view.base,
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
        .filter(|v| v.shared && v.writable && v.start < end && v.end > addr)
    {
        let a = v.start.max(addr);
        let b = v.end.min(end);
        if let Err(e) = section::flush(a, b - a) {
            return e;
        }
    }
    0
}

/// Escreve no arquivo todas as views compartilhadas com escrita (chamado na saída do processo).
pub fn flush_shared() {
    let g = lock();
    if let Some(st) = g.as_ref() {
        for v in st.views.iter().filter(|v| v.shared && v.writable) {
            if let Err(e) = section::flush(v.start, v.end - v.start) {
                eprintln!("[loader] flush das views na saida falhou (errno {e})");
            }
        }
    }
}

/// Chamado por `RamNode` depois de trocar a seção: remapeia no mesmo endereço as views do nó.
/// Entre o desmapear e o remapear o convidado não roda (uma thread só, até o degrau 9).
pub fn ram_moved(node: &Arc<RamNode>) {
    let mut g = lock();
    // Sem mm::init não há views a remapear.
    let Some(st) = g.as_mut() else { return };
    for v in st.views.iter_mut() {
        let MapSrc::Ram(n) = &v.src else { continue };
        if !Arc::ptr_eq(n, node) {
            continue;
        }
        section::unmap(v.base);
        match map_src(
            &v.src,
            v.off,
            v.end - v.start,
            v.shared,
            v.writable,
            Some(v.start),
        ) {
            Ok(view) => v.base = view.base,
            Err(e) => eprintln!("[loader] remapeamento de view em RAM falhou (errno {e})"),
        }
    }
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

        // Temp FS: a view é a seção de paginação; crescer o arquivo troca a seção e remapeia.
        let fd = files::open("/tmp/x.bin", O_RDWR | O_CREAT | O_TRUNC);
        assert!(fd >= 0, "open devolveu {fd}");
        assert_eq!(files::write(fd as u64, &zeros), PAGE as i64);
        let addr = mmap(0, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, fd as u64, 0);
        assert!(addr > 0, "mmap em RAM devolveu {addr}");
        // SAFETY: página mapeada em RW por uma view viva.
        unsafe { *(addr as *mut u8) = 0xCD };
        // Escreve além da capacidade: a seção é trocada e a view tem de ser remapeada.
        assert_eq!(
            files::pwrite(fd as u64, 5 * PAGE, &[7u8; PAGE as usize]),
            Ok(PAGE as usize)
        );
        // SAFETY: a view foi remapeada no mesmo endereço; a página continua mapeada.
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
}
