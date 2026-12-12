//! Memória do convidado. A arena é um *placeholder* do NT, fatiado em páginas de 4 KB: memória
//! privada e views de arquivo ficam lado a lado, na mesma granulação do Linux. Os 64 KB do Windows
//! não aparecem para o programa.
//!
//! Duas camadas:
//! - **regiões** (`vmas`): o que o convidado pediu (proteção, nome, anônimo ou arquivo);
//! - **views**: o que o NT tem mapeado. Num mapeamento de arquivo, o que não tem view é
//!   *placeholder*: está além do fim do arquivo (no Linux, SIGBUS) ou ainda não foi montado.
//!
//! Arquivo que cresce é resolvido na falha de acesso (`missing`), inclusive quando quem o cresceu foi
//! outro processo do Windows. Arquivo que encolhe é resolvido depois da syscall (`follow`).
//! Mapeamento privado é cópia-na-escrita; as páginas já copiadas são preservadas quando a view
//! precisa ser refeita.
//!
//! Código executável é cópia em memória privada, reescrita (int3 nas syscalls e nos fs:) antes de
//! ficar RX (W^X). Região RWX alterna por página entre RW e RX (`missing_rwx`).
//!
//! Ordem de travas: tabela de arquivos -> STATE -> nó do temp FS.

use crate::files::{MapSrc, Source};
use crate::ram::RamNode;
use crate::section::{self, Section};
use crate::sys::errno::{EACCES, EEXIST, EFAULT, EINVAL, ENOMEM, EOPNOTSUPP, EPERM};
use crate::{files, rewrite, trace, veh};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::ops::{Deref, DerefMut};
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use windows_sys::Win32::Foundation::{ERROR_USER_MAPPED_FILE, HANDLE};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_DECOMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY, VirtualAlloc, VirtualFree,
    VirtualQuery,
};

pub const PAGE: u64 = 4096;
/// Alinhamento de reserva do Windows (só para pedir endereço novo ao sistema).
const GRAN: u64 = 0x10000;
/// Espaço de endereços reservado para a arena inteira (sem custo de memória até o commit).
const ARENA_SIZE: u64 = 8 << 30;
const HEAP_RESERVE: u64 = 256 << 20;

pub const PROT_READ: u64 = 1;
pub const PROT_WRITE: u64 = 2;
pub const PROT_EXEC: u64 = 4;
const MAP_SHARED: u64 = 0x01;
const MAP_FIXED: u64 = 0x10;
const MAP_ANONYMOUS: u64 = 0x20;
const MAP_FIXED_NOREPLACE: u64 = 0x10_0000;
const MREMAP_MAYMOVE: u64 = 1;
const MREMAP_FIXED: u64 = 2;

/// Arquivo por trás de um mapeamento.
enum Origin {
    Disk {
        f: Arc<File>,
        /// A seção de um arquivo do disco tem o tamanho que ele tinha ao ser criada.
        sec: Mutex<Option<(u64, Arc<Section>)>>,
        prot: u32,
    },
    Ram(Arc<RamNode>),
}

/// Trecho que dá para mapear a partir de um deslocamento do arquivo.
struct Span {
    sec: Arc<Section>,
    sec_off: u64,
    /// Bytes de endereço (páginas inteiras).
    len: u64,
    /// Bytes da seção que a view mostra (menos que `len` na última página de um arquivo do disco).
    visible: u64,
}

fn size(f: &File) -> u64 {
    f.metadata().map_or(0, |m| m.len())
}

impl Origin {
    /// O que o arquivo tem em `off` (múltiplo de página), até `max` bytes. `None`: além do fim.
    fn span(&self, off: u64, max: u64) -> Result<Option<Span>, i64> {
        match self {
            Origin::Disk { f, sec, prot } => {
                let size = size(f);
                if off >= size {
                    return Ok(None);
                }
                let mut keep = sec.lock().expect("mutex de secao envenenado");
                let current = match &*keep {
                    Some((t, s)) if *t == size => Arc::clone(s),
                    _ => {
                        let h = f.as_raw_handle() as HANDLE;
                        let s = Arc::new(section::create_for_file(h, *prot)?);
                        *keep = Some((size, Arc::clone(&s)));
                        s
                    }
                };
                let visible = (size - off).min(max);
                Ok(Some(Span {
                    sec: current,
                    sec_off: off,
                    len: visible.next_multiple_of(PAGE),
                    visible,
                }))
            }
            Origin::Ram(node) => Ok(node.span(off)?.map(|(sec, sec_off, n)| Span {
                sec,
                sec_off,
                len: n.min(max),
                visible: n.min(max),
            })),
        }
    }
}

/// View de seção mapeada na arena.
#[derive(Clone)]
struct View {
    len: u64,
    visible: u64,
    origin: Arc<Origin>,
    /// Deslocamento no arquivo.
    off: u64,
    sec: Arc<Section>,
    sec_off: u64,
    private: bool,
}

impl View {
    /// A view ainda mostra o arquivo como ele está.
    fn holds(&self) -> bool {
        match &*self.origin {
            Origin::Disk { f, .. } => {
                let size = size(f);
                self.off + self.visible <= size
                    && (self.visible == self.len || self.off + self.visible == size)
            }
            Origin::Ram(node) => node.show(self.off, self.len, &self.sec),
        }
    }
}

/// Cópia privada de um arquivo em memória anônima (código executável e arquivos gerados).
#[derive(Clone)]
struct Copy {
    source: Arc<Source>,
    off: u64,
    /// Pedida com `MAP_SHARED`: escrever nela não chegaria ao arquivo.
    shared: bool,
}

#[derive(Clone)]
struct Map {
    origin: Arc<Origin>,
    off: u64,
    shared: bool,
    /// O descritor permitia escrever (`mprotect` com escrita num mapa compartilhado).
    write: bool,
}

#[derive(Clone)]
enum Obj {
    Anon(Option<Copy>),
    File(Map),
}

impl Obj {
    /// O mesmo objeto, `n` bytes adiante.
    fn ahead(&self, n: u64) -> Obj {
        let mut o = self.clone();
        match &mut o {
            Obj::Anon(Some(c)) => c.off += n,
            Obj::File(m) => m.off += n,
            Obj::Anon(None) => {}
        }
        o
    }

    /// `b` é a continuação deste objeto, `n` bytes adiante?
    fn follow(&self, b: &Obj, n: u64) -> bool {
        match (self, b) {
            (Obj::Anon(None), Obj::Anon(None)) => true,
            (Obj::Anon(Some(x)), Obj::Anon(Some(y))) => {
                Arc::ptr_eq(&x.source, &y.source) && y.off == x.off + n
            }
            (Obj::File(x), Obj::File(y)) => {
                Arc::ptr_eq(&x.origin, &y.origin) && x.shared == y.shared && y.off == x.off + n
            }
            _ => false,
        }
    }
}

/// Região visível ao convidado (uma linha de /proc/self/maps).
#[derive(Clone)]
struct Vma {
    end: u64,
    prot: u64,
    name: String,
    obj: Obj,
}

struct State {
    heap_base: u64,
    brk: u64,
    heap_committed: u64,
    vmas: BTreeMap<u64, Vma>,
    views: BTreeMap<u64, View>,
    /// Endereços livres (placeholders), juntados quando vizinhos.
    free: BTreeMap<u64, u64>,
    /// Faixas que são nossas: a arena e o que um `MAP_FIXED` pediu fora dela.
    managed: Vec<(u64, u64)>,
    /// Páginas de views privadas que já são cópia.
    dirty: BTreeSet<u64>,
    /// Pontos reescritos em código gerado pelo programa: endereço e bytes originais.
    jit: BTreeMap<u64, Vec<u8>>,
}

/// Páginas privadas guardadas antes de desfazer uma view.
type Saved = Vec<(u64, Vec<u8>)>;

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// Quantas vezes as views do disco foram tiradas: quem falhou durante isso repete o acesso.
static UNMOUNTS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Último acesso repetido sem nada a montar: endereço e `UNMOUNTS` de então.
    static REPEATED: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
    static WITH_LOCK: Cell<bool> = const { Cell::new(false) };
    /// Página liberada por uma instrução em `missing_rwx`.
    static STEP: Cell<u64> = const { Cell::new(0) };
}

/// `STATE` preso por esta thread. Marca quem o tem, para `missing` e `touch` distinguirem a própria
/// thread (não há como esperar) de outra (é só esperar).
struct Lock(MutexGuard<'static, Option<State>>);

impl Deref for Lock {
    type Target = Option<State>;
    fn deref(&self) -> &Option<State> {
        &self.0
    }
}

impl DerefMut for Lock {
    fn deref_mut(&mut self) -> &mut Option<State> {
        &mut self.0
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        WITH_LOCK.set(false);
    }
}

fn lock() -> Lock {
    let g = STATE.lock().expect("mutex de memoria envenenado");
    WITH_LOCK.set(true);
    Lock(g)
}

/// `None` quando é esta própria thread que está com a trava.
fn outside_lock() -> Option<Lock> {
    (!WITH_LOCK.get()).then(lock)
}

fn state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    f(lock().as_mut().expect("mm::init nao foi chamado"))
}

fn align_up(v: u64, a: u64) -> u64 {
    (v + a - 1) & !(a - 1)
}

/// Chaves de `map` cujo intervalo [chave, fim(valor)) cruza [a, b).
fn cross<V>(map: &BTreeMap<u64, V>, a: u64, b: u64, end: impl Fn(u64, &V) -> u64) -> Vec<u64> {
    let before = map
        .range(..a)
        .next_back()
        .filter(|(s, v)| end(**s, v) > a)
        .map(|(s, _)| *s);
    before
        .into_iter()
        .chain(map.range(a..b).map(|(s, _)| *s))
        .collect()
}

fn vmas_em(st: &State, a: u64, b: u64) -> Vec<u64> {
    cross(&st.vmas, a, b, |_, v| v.end)
}

fn views_em(st: &State, a: u64, b: u64) -> Vec<u64> {
    cross(&st.views, a, b, |s, v| s + v.len)
}

/// Partes de [a, b) fora de `remove` (intervalos ordenados).
fn less(a: u64, b: u64, remove: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut output = Vec::new();
    let mut pos = a;
    for &(x, y) in remove {
        if x > pos {
            output.push((pos, x.min(b)));
        }
        pos = pos.max(y);
    }
    if pos < b {
        output.push((pos, b));
    }
    output.retain(|(x, y)| x < y);
    output
}

fn win_anon(prot: u64) -> u32 {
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

fn win_view(prot: u64, private: bool) -> u32 {
    match win_anon(prot) {
        PAGE_READWRITE if private => PAGE_WRITECOPY,
        p => p,
    }
}

/// Anota as páginas de views privadas em [a, b) que o NT já copiou (aparecem como RW).
fn note_dirty(st: &mut State, a: u64, b: u64) {
    for s in views_em(st, a, b) {
        let v = &st.views[&s];
        if !v.private {
            continue;
        }
        let (x, y) = (a.max(s), b.min(s + v.len));
        let dirty = &mut st.dirty;
        // Falha aqui significaria view inexistente, e ela está registrada.
        let _ = section::regions(x, y - x, |r, n, info| {
            if info.State == MEM_COMMIT
                && matches!(info.Protect, PAGE_READWRITE | PAGE_EXECUTE_READWRITE)
            {
                dirty.extend((r..r + n).step_by(PAGE as usize));
            }
            Ok(())
        });
    }
}

/// Conteúdo das páginas privadas de [a, b).
fn save(st: &mut State, a: u64, b: u64) -> Result<Saved, i64> {
    note_dirty(st, a, b);
    let mut saved = Saved::new();
    for &p in st.dirty.range(a..b) {
        section::protect(p, PAGE, PAGE_READONLY)?;
        // SAFETY: página de view commitada, agora legível.
        saved.push((p, unsafe { crate::mem::slice(p, PAGE as usize) }.to_vec()));
    }
    Ok(saved)
}

/// Repõe uma página privada em `p`, se há view ali (a que o corte levou não volta).
fn restore(st: &mut State, p: u64, data: &[u8]) -> Result<(), i64> {
    let Some((&s, v)) = st.views.range(..=p).next_back() else {
        return Ok(());
    };
    if s + v.len <= p || !v.private {
        return Ok(());
    }
    section::protect(p, PAGE, PAGE_WRITECOPY)?;
    // SAFETY: página de view privada com cópia-na-escrita.
    unsafe { crate::mem::slice_mut(p, PAGE as usize) }.copy_from_slice(data);
    st.dirty.insert(p);
    protect_views(st, p, p + PAGE)
}

/// Desfaz a view que começa em `s`, deixando placeholder; devolve as páginas privadas copiadas.
fn undo_view(st: &mut State, s: u64) -> Result<(View, Saved), i64> {
    let len = st.views[&s].len;
    let saved = save(st, s, s + len)?;
    for (p, _) in &saved {
        st.dirty.remove(p);
    }
    section::empty(s);
    Ok((st.views.remove(&s).expect("view registrada"), saved))
}

/// Aplica nas views de [a, b) a proteção das regiões.
fn protect_views(st: &State, a: u64, b: u64) -> Result<(), i64> {
    for s in views_em(st, a, b) {
        let v = &st.views[&s];
        let (x, y) = (a.max(s), b.min(s + v.len));
        for k in vmas_em(st, x, y) {
            let r = &st.vmas[&k];
            let (i, f) = (x.max(k), y.min(r.end));
            section::protect(i, f - i, win_view(r.prot, v.private))?;
        }
    }
    Ok(())
}

/// Mapeia `v` em `addr`, que precisa estar vazio, e repõe as páginas privadas.
fn mount_view(st: &mut State, addr: u64, v: View, saved: &Saved) -> Result<(), i64> {
    section::isolate(addr, v.len)?;
    let initial = if v.private {
        PAGE_WRITECOPY
    } else {
        match &*v.origin {
            Origin::Disk { prot, .. } => *prot,
            Origin::Ram(_) => PAGE_READWRITE,
        }
    };
    section::fill(addr, &v.sec, v.sec_off, v.visible, initial)?;
    let len = v.len;
    st.views.insert(addr, v);
    protect_views(st, addr, addr + len)?;
    for (p, data) in saved {
        if (addr..addr + len).contains(p) {
            restore(st, *p, data)?;
        }
    }
    Ok(())
}

/// Se uma view cruza `at`, parte-a em duas (o NT desfaz a view inteira; as metades voltam).
fn divide_view(st: &mut State, at: u64) -> Result<(), i64> {
    let Some((&s, _)) = st
        .views
        .range(..at)
        .next_back()
        .filter(|(s, v)| *s + v.len > at)
    else {
        return Ok(());
    };
    let (v, saved) = undo_view(st, s)?;
    let n = at - s;
    let mut before = v.clone();
    before.len = n;
    before.visible = v.visible.min(n);
    let mut after = v.clone();
    after.len = v.len - n;
    after.visible = v.visible - n;
    after.off += n;
    after.sec_off += n;
    mount_view(st, s, before, &saved)?;
    mount_view(st, at, after, &saved)
}

fn divide_vma(st: &mut State, at: u64) {
    let Some((&s, _)) = st.vmas.range(..at).next_back().filter(|(_, v)| v.end > at) else {
        return;
    };
    let v = st.vmas.get_mut(&s).expect("regiao registrada");
    let mut after = v.clone();
    v.end = at;
    after.obj = after.obj.ahead(at - s);
    st.vmas.insert(at, after);
}

/// Junta regiões anônimas iguais e vizinhas, como o Linux faz.
fn join_vmas(st: &mut State, a: u64, b: u64) {
    let mut keys = vmas_em(st, a.saturating_sub(1), b.saturating_add(1)).into_iter();
    let Some(mut current) = keys.next() else {
        return;
    };
    for k in keys {
        let (x, y) = (&st.vmas[&current], &st.vmas[&k]);
        if x.end == k && x.prot == y.prot && x.name == y.name && x.obj.follow(&y.obj, k - current) {
            let end = y.end;
            st.vmas.remove(&k);
            st.vmas.get_mut(&current).expect("regiao registrada").end = end;
        } else {
            current = k;
        }
    }
}

/// Registra uma região (substitui o que o registro tinha ali, sem mexer na memória).
fn register(st: &mut State, addr: u64, len: u64, prot: u64, name: &str, obj: Obj) {
    let end = addr + len;
    divide_vma(st, addr);
    divide_vma(st, end);
    for s in vmas_em(st, addr, end) {
        st.vmas.remove(&s);
    }
    st.vmas.insert(
        addr,
        Vma {
            end,
            prot,
            name: name.to_string(),
            obj,
        },
    );
    join_vmas(st, addr, end);
}

fn occupy(st: &mut State, a: u64, b: u64) {
    for s in cross(&st.free, a, b, |_, f| *f) {
        let f = st.free.remove(&s).expect("livre registrado");
        if s < a {
            st.free.insert(s, a);
        }
        if f > b {
            st.free.insert(b, f);
        }
    }
}

fn release_range(st: &mut State, mut a: u64, mut b: u64) {
    if let Some((&s, &f)) = st.free.range(..=a).next_back()
        && f >= a
    {
        a = s;
        b = b.max(f);
    }
    while let Some((&s, &f)) = st.free.range(a..=b).next() {
        st.free.remove(&s);
        b = b.max(f);
    }
    st.free.insert(a, b);
}

/// Primeiro endereço livre, múltiplo de `grain`, com `len` bytes a partir de `from`.
fn find(st: &State, len: u64, from: u64, grain: u64) -> Option<u64> {
    st.free
        .iter()
        .map(|(&s, &f)| (align_up(s.max(from), grain), f))
        .find(|(s, f)| f.saturating_sub(*s) >= len)
        .map(|(s, _)| s)
}

fn is_free(st: &State, a: u64, len: u64) -> bool {
    st.free
        .range(..=a)
        .next_back()
        .is_some_and(|(_, &f)| a.checked_add(len).is_some_and(|b| b <= f))
}

/// Passa a gerir [a, b) por inteiro (`MAP_FIXED` fora da arena): reserva placeholders nos blocos
/// de 64 KB que faltam.
fn ensure_managed(st: &mut State, a: u64, b: u64) -> Result<(), i64> {
    st.managed.sort_unstable();
    for (x, y) in less(a, b, &st.managed.clone()) {
        let (ini, end) = (x & !(GRAN - 1), align_up(y, GRAN));
        for (i, f) in less(ini, end, &st.managed.clone()) {
            section::reserve_placeholder(Some(i), f - i).map_err(|_| -ENOMEM)?;
            st.managed.push((i, f));
            st.managed.sort_unstable();
            release_range(st, i, f);
        }
    }
    Ok(())
}

/// Ocupa [a, a+len), livre, com uma reserva privada sem commit.
fn allocate_anon(st: &mut State, a: u64, len: u64) -> Result<(), i64> {
    section::isolate(a, len)?;
    section::allocate_private(a, len)?;
    occupy(st, a, a + len);
    Ok(())
}

/// Tira tudo que houver em [a, b) e devolve o espaço (munmap e MAP_FIXED).
fn remove(st: &mut State, a: u64, b: u64) -> Result<(), i64> {
    forget_points(st, a, b);
    divide_view(st, a)?;
    divide_view(st, b)?;
    divide_vma(st, a);
    divide_vma(st, b);
    for s in views_em(st, a, b) {
        undo_view(st, s)?;
    }
    for (gi, gf) in st.managed.clone() {
        let (x, y) = (a.max(gi), b.min(gf));
        if x >= y {
            continue;
        }
        // O que não é livre nem mapeamento de arquivo é memória privada nossa.
        let mut outside: Vec<(u64, u64)> = cross(&st.free, x, y, |_, f| *f)
            .into_iter()
            .map(|s| (s, st.free[&s]))
            .collect();
        outside.extend(
            vmas_em(st, x, y)
                .into_iter()
                .filter(|s| matches!(st.vmas[s].obj, Obj::File(_)))
                .map(|s| (s, st.vmas[&s].end)),
        );
        outside.sort_unstable();
        for (i, f) in less(x, y, &outside) {
            section::return_private(i, f - i)?;
        }
        release_range(st, x, y);
    }
    for s in vmas_em(st, a, b) {
        st.vmas.remove(&s);
    }
    Ok(())
}

fn points_in(st: &State, a: u64, b: u64) -> Vec<u64> {
    st.jit.range(a..b).map(|(&p, _)| p).collect()
}

/// A memória vai sumir: os pontos dela também.
fn forget_points(st: &mut State, a: u64, b: u64) {
    for p in points_in(st, a, b) {
        st.jit.remove(&p);
        veh::remove_site(p);
    }
}

/// Repõe os bytes que o programa escreveu. A página tocada fica RW.
fn restore_points(st: &mut State, a: u64, b: u64) -> Result<(), i64> {
    for p in points_in(st, a, b) {
        let Some(orig) = st.jit.remove(&p) else {
            continue;
        };
        veh::remove_site(p);
        let page = p & !(PAGE - 1);
        let end = align_up(p + orig.len() as u64, PAGE);
        protect_regions(page, end - page, PAGE_READWRITE)?;
        // SAFETY: páginas commitadas e RW logo acima.
        unsafe { crate::mem::slice_mut(p, orig.len()) }.copy_from_slice(&orig);
    }
    Ok(())
}

/// Reescreve `[a, a+len)` (RW) de modo reversível; só instruções que começam antes de `until`.
fn arm_points(st: &mut State, a: u64, len: u64, until: u64) {
    let new = rewrite::points(a, len as usize, until);
    let mut list = Vec::with_capacity(new.len());
    for (i, orig) in new {
        veh::remove_site(i.ip());
        st.jit.insert(i.ip(), orig);
        list.push(i);
    }
    veh::add_sites(list);
}

fn rwx(prot: u64) -> bool {
    prot & PROT_WRITE != 0 && prot & PROT_EXEC != 0
}

/// A região de `addr` é gravável e executável para o programa?
fn em_rwx(st: &State, addr: u64) -> bool {
    st.vmas
        .range(..=addr)
        .next_back()
        .is_some_and(|(_, v)| v.end > addr && rwx(v.prot))
}

fn protection(addr: u64) -> u32 {
    // SAFETY: estrutura zerada preenchida por VirtualQuery.
    unsafe {
        let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        VirtualQuery(
            addr as *const _,
            &mut info,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        );
        info.Protect
    }
}

/// Falha em memória RWX. O loader mantém cada página ou gravável ou executável, para reescrever o
/// código antes de ele rodar. `kind` é o do Windows: 1 escrita, 8 execução. `Some(true)` pede um
/// passo único (a instrução escreve na própria página).
pub fn missing_rwx(addr: u64, kind: usize, rip: u64) -> Option<bool> {
    const WRITE: usize = 1;
    const EXECUTION: usize = 8;
    if kind != WRITE && kind != EXECUTION {
        return None;
    }
    let mut g = outside_lock()?;
    let st = g.as_mut()?;
    if !em_rwx(st, addr) {
        return None;
    }
    let page = addr & !(PAGE - 1);
    if kind == WRITE {
        if protection(page) != PAGE_EXECUTE_READ {
            return Some(false);
        }
        restore_points(st, page, page + PAGE).ok()?;
        let own = rip & !(PAGE - 1) == page;
        let p = if own {
            STEP.set(page);
            PAGE_EXECUTE_READWRITE
        } else {
            PAGE_READWRITE
        };
        protect_regions(page, PAGE, p).ok()?;
        return Some(own);
    }
    if protection(page) == PAGE_EXECUTE_READ {
        return Some(false);
    }
    // Instrução que atravessa para a página seguinte.
    let next = em_rwx(st, page + PAGE);
    let end = page + PAGE + if next { 15 } else { 0 };
    restore_points(st, page, end).ok()?;
    let before = next.then(|| protection(page + PAGE));
    protect_regions(page, end - page, PAGE_READWRITE).ok()?;
    // `rip` é começo certo de instrução; antes dele a decodificação parte do início da página.
    if rip > page && rip < page + PAGE {
        arm_points(st, rip, end - rip, page + PAGE);
        arm_points(st, page, rip - page, rip);
    } else {
        arm_points(st, page, end - page, page + PAGE);
    }
    if let Some(p) = before {
        protect_regions(page + PAGE, PAGE, p).ok()?;
    }
    protect_regions(page, PAGE, PAGE_EXECUTE_READ).ok()?;
    Some(false)
}

/// Um int3 sem ponto registrado em `rip`: em memória RWX, ele ainda é do programa? `true` manda
/// repetir. Com a trava presa, nenhuma reescrita está pela metade.
pub fn point_changed(rip: u64, registered: impl FnOnce() -> bool) -> bool {
    let Some(g) = outside_lock() else {
        return false;
    };
    let Some(st) = g.as_ref() else { return false };
    // SAFETY: o int3 acabou de ser executado ali; a região continua mapeada enquanto é RWX.
    em_rwx(st, rip) && (unsafe { crate::mem::slice(rip, 1) }[0] != 0xCC || registered())
}

/// Fim do passo único de `missing_rwx`.
pub fn step_rwx() -> bool {
    let page = STEP.replace(0);
    if page != 0 && protect_regions(page, PAGE, PAGE_READWRITE).is_err() {
        eprintln!("[loader] nao consegui proteger a pagina 0x{page:x}");
    }
    page != 0
}

/// Monta as views que faltam nos mapeamentos de arquivo que cruzam [a, b) e refaz as que não
/// mostram mais o arquivo.
fn update(st: &mut State, a: u64, b: u64) -> Result<(), i64> {
    let mut saved = Saved::new();
    for s in views_em(st, a, b) {
        if !st.views[&s].holds() {
            saved.append(&mut undo_view(st, s)?.1);
        }
    }
    for k in vmas_em(st, a, b) {
        let r = &st.vmas[&k];
        let Obj::File(m) = &r.obj else { continue };
        let (m, end) = (m.clone(), r.end);
        let covered: Vec<(u64, u64)> = views_em(st, k, end)
            .into_iter()
            .map(|s| (s, s + st.views[&s].len))
            .collect();
        for (i, f) in less(k, end, &covered) {
            let mut x = i;
            while x < f {
                let off = m.off + (x - k);
                let Some(t) = m.origin.span(off, f - x)? else {
                    break;
                };
                let n = t.len;
                let v = View {
                    len: n,
                    visible: t.visible,
                    origin: Arc::clone(&m.origin),
                    off,
                    sec: t.sec,
                    sec_off: t.sec_off,
                    private: !m.shared,
                };
                mount_view(st, x, v, &saved)?;
                x += n;
            }
        }
    }
    Ok(())
}

/// Reserva a arena e o heap. Deve ser chamado antes de qualquer outra função deste módulo; chamar
/// de novo não faz nada.
pub fn init() -> Result<(), String> {
    let mut g = lock();
    if g.is_some() {
        return Ok(());
    }
    let base = section::reserve_placeholder(None, ARENA_SIZE)
        .map_err(|e| format!("nao consegui reservar a arena (errno {e})"))?;
    let mut st = State {
        heap_base: base,
        brk: base,
        heap_committed: base,
        vmas: BTreeMap::new(),
        views: BTreeMap::new(),
        free: BTreeMap::from([(base, base + ARENA_SIZE)]),
        managed: vec![(base, base + ARENA_SIZE)],
        dirty: BTreeSet::new(),
        jit: BTreeMap::new(),
    };
    allocate_anon(&mut st, base, HEAP_RESERVE)
        .map_err(|e| format!("nao consegui reservar o heap (errno {e})"))?;
    *g = Some(st);
    trace!("arena em 0x{base:x}");
    Ok(())
}

/// execve: desfaz todos os mapeamentos do programa e deixa um heap novo.
pub fn reset() -> Result<(), String> {
    state(|st| {
        for (a, b) in st.managed.clone() {
            remove(st, a, b).map_err(|e| format!("nao consegui limpar a memoria (errno {e})"))?;
        }
        st.vmas.clear();
        st.dirty.clear();
        let base = st.heap_base;
        allocate_anon(st, base, HEAP_RESERVE)
            .map_err(|e| format!("nao consegui reservar o heap (errno {e})"))?;
        st.brk = base;
        st.heap_committed = base;
        Ok(())
    })
}

/// Reserva `len` bytes de endereço (ainda sem commit) na arena, a partir de `near` quando der.
pub fn reserve_near(len: u64, near: u64) -> Result<u64, String> {
    let len = align_up(len, PAGE);
    // Reescrita feita com a trava presa (mremap, madvise): sem bloco novo, fica o int3.
    if WITH_LOCK.get() {
        return Err("memoria travada".into());
    }
    state(|st| {
        let a = find(st, len, near, GRAN)
            .or_else(|| find(st, len, 0, GRAN))
            .ok_or("arena esgotada")?;
        allocate_anon(st, a, len).map_err(|e| format!("reserva falhou (errno {e})"))?;
        Ok(a)
    })
}

/// Reserva `len` bytes de endereço (ainda sem commit) na arena.
pub fn reserve(len: u64) -> Result<u64, String> {
    reserve_near(len, 0)
}

/// Commit RW de `addr..addr+len`, que deve estar dentro de reservas privadas.
pub fn commit_rw(addr: u64, len: u64) -> Result<(), String> {
    // A faixa pode juntar mais de uma reserva, e o VirtualAlloc não atravessa a emenda.
    section::regions(addr, len, |a, n, _| {
        // SAFETY: intervalo reservado; VirtualAlloc falha sem efeito se não for válido.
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

/// VirtualProtect pedaço a pedaço; erro se algum trecho não estiver mapeado.
fn protect_regions(addr: u64, len: u64, prot: u32) -> Result<(), i64> {
    section::regions(addr, len, |a, n, info| {
        if info.State != MEM_COMMIT {
            return Err(-ENOMEM);
        }
        section::protect(a, n, prot)
    })
}

/// Aplica a proteção final de memória privada já escrita. Código é reescrito antes.
fn finish(addr: u64, len: u64, prot: u64) -> Result<(), i64> {
    // RWX fica RW até a primeira execução (`missing_rwx`).
    if rwx(prot) {
        return protect_regions(addr, len, PAGE_READWRITE);
    }
    if prot & PROT_EXEC != 0 {
        veh::add_sites(rewrite::rewrite_range(addr, len as usize));
    }
    protect_regions(addr, len, win_anon(prot))
}

/// Mapeia `len` bytes em `addr` ou em endereço livre, de anônimo ou de arquivo. Arquivo vira view
/// da seção dele (compartilhada, ou cópia-na-escrita quando privada). Executável e arquivo gerado
/// pelo loader viram cópia em memória privada.
pub fn mmap(addr: u64, len: u64, prot: u64, flags: u64, fd: u64, off: u64) -> i64 {
    if len == 0 || !off.is_multiple_of(PAGE) {
        return -EINVAL;
    }
    let Some(len) = len.checked_add(PAGE - 1).map(|l| l & !(PAGE - 1)) else {
        return -ENOMEM;
    };
    let fixed = flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0;
    if fixed && !addr.is_multiple_of(PAGE) {
        return -EINVAL;
    }
    // Mapear /dev/zero é o mesmo que pedir memória anônima.
    let anon = flags & MAP_ANONYMOUS != 0 || files::is_zero(fd);
    let shared = flags & MAP_SHARED != 0;

    // A fonte vem antes de mexer no destino: um erro não pode destruir o que o MAP_FIXED cobriria.
    let (mut map, mut copy) = (None, None);
    if anon && shared && prot & PROT_EXEC == 0 {
        let node = RamNode::new();
        if let Err(e) = node.set_len(len) {
            return e;
        }
        map = Some(Map {
            origin: Arc::new(Origin::Ram(node)),
            off: 0,
            shared: true,
            write: true,
        });
    } else if !anon {
        let source = match files::source(fd) {
            Ok(f) => f,
            Err(e) => return e,
        };
        if prot & PROT_EXEC != 0 || matches!(source, Source::Generated(_)) {
            copy = Some(Copy {
                source: Arc::new(source),
                off,
                shared,
            });
        } else {
            match map_of(fd, off, shared, prot & PROT_WRITE != 0) {
                Ok(m) => map = Some(m),
                Err(e) => return e,
            }
        }
    }

    // Mapeamento servido por views de seção: nada de commit nem de cópia depois.
    let por_view = map.is_some();
    let target = state(|st| -> Result<u64, i64> {
        let target = if fixed {
            let end = addr.checked_add(len).ok_or(-ENOMEM)?;
            ensure_managed(st, addr, end)?;
            if flags & MAP_FIXED_NOREPLACE != 0 && !is_free(st, addr, len) {
                return Err(-EEXIST);
            }
            remove(st, addr, end)?;
            addr
        } else {
            let hint = addr & !(PAGE - 1);
            if hint != 0 && is_free(st, hint, len) {
                hint
            } else {
                find(st, len, 0, PAGE).ok_or(-ENOMEM)?
            }
        };
        match map {
            Some(m) => {
                occupy(st, target, target + len);
                register(st, target, len, prot, "[file]", Obj::File(m));
                update(st, target, target + len)?;
            }
            None => allocate_anon(st, target, len)?,
        }
        Ok(target)
    });
    let target = match target {
        Ok(a) => a,
        Err(e) => return e,
    };
    if por_view {
        return target as i64;
    }
    if commit_rw(target, len).is_err() {
        return -ENOMEM;
    }
    if let Some(c) = &copy {
        // SAFETY: região commitada em RW logo acima, sem alias.
        let dst = unsafe { crate::mem::slice_mut(target, len as usize) };
        if let Err(e) = c.source.read(c.off, dst) {
            return e;
        }
    }
    if let Err(e) = finish(target, len, prot) {
        return e;
    }
    let name = if anon { "[anon]" } else { "[file]" };
    state(|st| register(st, target, len, prot, name, Obj::Anon(copy)));
    target as i64
}

/// Descrição do mapeamento do arquivo aberto em `fd`.
fn map_of(fd: u64, off: u64, shared: bool, writable: bool) -> Result<Map, i64> {
    // No compartilhado importa se o descritor permite escrever, para um `mprotect` posterior.
    let (src, write) = match files::map_source(fd, shared, true) {
        Ok(s) => (s, true),
        Err(e) if e == -EACCES && !(shared && writable) => {
            (files::map_source(fd, shared, false)?, false)
        }
        Err(e) => return Err(e),
    };
    let mut write = write;
    let origin = match src {
        MapSrc::File(f) => {
            crate::neighbors::announce();
            Origin::Disk {
                f,
                sec: Mutex::new(None),
                prot: section::file_prot(shared, write),
            }
        }
        MapSrc::Ram(node) => {
            // Selo de escrita: não há mapeamento compartilhado que possa escrever.
            if shared && node.sealed_for_write() {
                if writable {
                    return Err(-EPERM);
                }
                write = false;
            }
            Origin::Ram(node)
        }
    };
    Ok(Map {
        origin: Arc::new(origin),
        off,
        shared,
        write,
    })
}

/// `shmdt`: desfaz o mapeamento de memória compartilhada que começa em `addr`.
pub fn unmap_shm(addr: u64) -> i64 {
    state(|st| {
        let end = match st.vmas.get(&addr) {
            Some(v) if v.name == "[shm]" => v.end,
            _ => return -EINVAL,
        };
        remove(st, addr, end).map_or_else(|e| e, |()| 0)
    })
}

/// Mapeia `len` bytes de um arquivo em RAM, compartilhado, onde a dica diz (se estiver livre) ou
/// onde houver lugar. É o `shmat`.
pub fn map_ram(node: &Arc<RamNode>, len: u64, prot: u64, hint: u64) -> Result<u64, i64> {
    let len = align_up(len.max(1), PAGE);
    let map = Map {
        origin: Arc::new(Origin::Ram(Arc::clone(node))),
        off: 0,
        shared: true,
        write: prot & PROT_WRITE != 0,
    };
    state(|st| {
        let a = if hint != 0 {
            if !hint.is_multiple_of(PAGE) || !is_free(st, hint, len) {
                return Err(-EINVAL);
            }
            hint
        } else {
            find(st, len, 0, PAGE).ok_or(-ENOMEM)?
        };
        occupy(st, a, a + len);
        register(st, a, len, prot, "[shm]", Obj::File(map));
        update(st, a, a + len)?;
        Ok(a)
    })
}

/// Mapeamento compartilhado de um arquivo em RAM, para os testes dele.
#[cfg(test)]
pub fn map_in(node: &Arc<RamNode>, off: u64, len: u64) -> u64 {
    init().expect("arena");
    let len = align_up(len, PAGE);
    let map = Map {
        origin: Arc::new(Origin::Ram(Arc::clone(node))),
        off,
        shared: true,
        write: true,
    };
    state(|st| {
        let a = find(st, len, 0, PAGE).expect("arena esgotada");
        occupy(st, a, a + len);
        let prot = PROT_READ | PROT_WRITE;
        register(st, a, len, prot, "[file]", Obj::File(map));
        update(st, a, a + len).expect("view");
        a
    })
}

/// munmap: devolve memória e endereço.
pub fn munmap(addr: u64, len: u64) -> i64 {
    if len == 0 || !addr.is_multiple_of(PAGE) {
        return -EINVAL;
    }
    let Some(end) = len
        .checked_add(PAGE - 1)
        .and_then(|l| addr.checked_add(l & !(PAGE - 1)))
    else {
        return -EINVAL;
    };
    state(|st| remove(st, addr, end)).map_or_else(|e| e, |()| 0)
}

/// mremap: encolhe, cresce no lugar quando há espaço e, com `MREMAP_MAYMOVE`, move
/// (`MREMAP_FIXED`: para `destination`).
pub fn mremap(old: u64, old_len: u64, new_len: u64, flags: u64, destination: u64) -> i64 {
    let mut old_len = align_up(old_len, PAGE);
    let new_len = align_up(new_len, PAGE);
    let fixed = flags & MREMAP_FIXED != 0;
    if !old.is_multiple_of(PAGE)
        || old_len == 0
        || new_len == 0
        || flags & !(MREMAP_MAYMOVE | MREMAP_FIXED) != 0
    {
        return -EINVAL;
    }
    if fixed
        && (flags & MREMAP_MAYMOVE == 0
            || !destination.is_multiple_of(PAGE)
            || (destination < old + old_len && old < destination + new_len))
    {
        return -EINVAL;
    }
    if new_len == old_len && !fixed {
        return old as i64;
    }
    if new_len < old_len {
        match munmap(old + new_len, old_len - new_len) {
            0 if !fixed => return old as i64,
            0 => old_len = new_len,
            e => return e,
        }
    }
    let r = state(|st| -> Result<u64, i64> {
        let end = old.checked_add(old_len).ok_or(-EINVAL)?;
        // As conferências vêm antes de mexer em qualquer coisa.
        st.vmas
            .range(..=old)
            .next_back()
            .filter(|(_, v)| v.end >= end)
            .ok_or(-EFAULT)?;
        let extra = new_len - old_len;
        let here = !fixed && is_free(st, end, extra);
        if !here && flags & MREMAP_MAYMOVE == 0 {
            return Err(-ENOMEM);
        }
        if fixed {
            ensure_managed(st, destination, destination + new_len)?;
            remove(st, destination, destination + new_len)?;
        }
        divide_view(st, old)?;
        divide_view(st, end)?;
        divide_vma(st, old);
        divide_vma(st, end);
        let v = st.vmas.get(&old).cloned().ok_or(-EFAULT)?;
        let new = if here {
            old
        } else if fixed {
            destination
        } else {
            find(st, new_len, 0, PAGE).ok_or(-ENOMEM)?
        };
        match &v.obj {
            Obj::File(m) => {
                let saved = if here {
                    Saved::new()
                } else {
                    let s = save(st, old, end)?;
                    remove(st, old, end)?;
                    s
                };
                occupy(st, new, new + new_len);
                register(st, new, new_len, v.prot, &v.name, Obj::File(m.clone()));
                update(st, new, new + new_len)?;
                for (p, data) in saved {
                    restore(st, new + (p - old), &data)?;
                }
                protect_views(st, new, new + new_len)?;
            }
            Obj::Anon(c) => {
                let (ini, n) = if here { (end, extra) } else { (new, new_len) };
                allocate_anon(st, ini, n)?;
                commit_rw(ini, n).map_err(|_| -ENOMEM)?;
                if !here {
                    protect_regions(old, old_len, PAGE_READONLY)?;
                    // SAFETY: [old, fim) é legível e o destino é recém-commitado.
                    unsafe {
                        let src = crate::mem::slice(old, old_len as usize);
                        crate::mem::slice_mut(new, old_len as usize).copy_from_slice(src);
                    }
                }
                // Mapeamento de arquivo que cresce mostra mais do arquivo, não zeros.
                if let Some(c) = c {
                    // SAFETY: parte recém-commitada, ainda sem uso.
                    let dst = unsafe { crate::mem::slice_mut(new + old_len, extra as usize) };
                    c.source.read(c.off + old_len, dst)?;
                }
                if !here {
                    remove(st, old, end)?;
                }
                finish(ini, n, v.prot)?;
                register(st, new, new_len, v.prot, &v.name, v.obj.clone());
            }
        }
        Ok(new)
    });
    r.map_or_else(|e| e, |a| a as i64)
}

/// msync: escreve no arquivo o intervalo das views compartilhadas do disco.
pub fn msync(addr: u64, len: u64) -> i64 {
    let end = addr.saturating_add(align_up(len, PAGE));
    state(|st| write(st, addr, end)).map_or_else(|e| e, |()| 0)
}

fn write(st: &State, a: u64, b: u64) -> Result<(), i64> {
    for s in views_em(st, a, b) {
        let v = &st.views[&s];
        if !v.private && matches!(*v.origin, Origin::Disk { .. }) {
            let (x, y) = (a.max(s), b.min(s + v.len));
            // Página sem acesso não dá para gravar daqui; o Windows a escreve por conta própria.
            section::regions(x, y - x, |r, n, info| {
                if info.State == MEM_COMMIT && info.Protect != PAGE_NOACCESS {
                    section::flush(r, n)
                } else {
                    Ok(())
                }
            })?;
        }
    }
    Ok(())
}

/// Escreve no arquivo todas as views compartilhadas (chamado na saída do processo).
pub fn flush_shared() {
    if let Some(st) = lock().as_ref()
        && let Err(e) = write(st, 0, u64::MAX >> 1)
    {
        eprintln!("[loader] flush das views na saida falhou (errno {e})");
    }
}

/// Troca um mapeamento de arquivo em [a, b) por memória privada com o mesmo conteúdo.
fn materialize(st: &mut State, a: u64, b: u64) -> Result<(), i64> {
    let Some(v) = st.vmas.get(&a) else {
        return Ok(());
    };
    let Obj::File(m) = v.obj.clone() else {
        return Ok(());
    };
    let (name, prot) = (v.name.clone(), v.prot);
    let mut data = vec![0u8; (b - a) as usize];
    for s in views_em(st, a, b) {
        let (x, y) = (a.max(s), b.min(s + st.views[&s].len));
        section::protect(x, y - x, PAGE_READONLY)?;
        // SAFETY: trecho de view, agora legível.
        let src = unsafe { crate::mem::slice(x, (y - x) as usize) };
        data[(x - a) as usize..(y - a) as usize].copy_from_slice(src);
    }
    let source = match &*m.origin {
        Origin::Disk { f, .. } => Source::Disk(f.try_clone().map_err(|_| -ENOMEM)?),
        Origin::Ram(node) => Source::Ram(Arc::clone(node)),
    };
    remove(st, a, b)?;
    allocate_anon(st, a, b - a)?;
    commit_rw(a, b - a).map_err(|_| -ENOMEM)?;
    // SAFETY: recém-commitada em RW.
    unsafe { crate::mem::slice_mut(a, (b - a) as usize) }.copy_from_slice(&data);
    let copy = Copy {
        source: Arc::new(source),
        off: m.off,
        shared: m.shared,
    };
    register(st, a, b - a, prot, &name, Obj::Anon(Some(copy)));
    Ok(())
}

/// mprotect. Para PROT_EXEC, o mapeamento de arquivo vira cópia privada e o código é reescrito.
pub fn mprotect(addr: u64, len: u64, prot: u64) -> i64 {
    if !addr.is_multiple_of(PAGE) {
        return -EINVAL;
    }
    let len = align_up(len, PAGE);
    let Some(end) = addr.checked_add(len) else {
        return -ENOMEM;
    };
    state(|st| -> Result<(), i64> {
        let mut covered = 0;
        for k in vmas_em(st, addr, end) {
            let v = &st.vmas[&k];
            covered += v.end.min(end) - addr.max(k);
            let so_read = match &v.obj {
                Obj::File(m) => m.shared && !m.write,
                Obj::Anon(c) => c.as_ref().is_some_and(|c| c.shared),
            };
            if so_read && prot & PROT_WRITE != 0 {
                return Err(-EACCES);
            }
        }
        if covered < len {
            // Memória do loader fora do registro (imagem ET_EXEC).
            return protect_regions(addr, len, win_anon(prot));
        }
        restore_points(st, addr, end)?;
        note_dirty(st, addr, end);
        divide_vma(st, addr);
        divide_vma(st, end);
        for k in vmas_em(st, addr, end) {
            let end = st.vmas[&k].end;
            if prot & PROT_EXEC != 0 && matches!(st.vmas[&k].obj, Obj::File(_)) {
                divide_view(st, k)?;
                divide_view(st, end)?;
                materialize(st, k, end)?;
            }
            let v = st.vmas.get_mut(&k).expect("regiao registrada");
            v.prot = prot;
            if matches!(v.obj, Obj::File(_)) {
                protect_views(st, k, end)?;
            } else if rwx(prot) {
                protect_regions(k, end - k, PAGE_READWRITE)?;
            } else if prot & PROT_EXEC != 0 {
                // Volta a RW para poder reescrever o código; pode voltar a ser escrito depois.
                protect_regions(k, end - k, PAGE_READWRITE)?;
                arm_points(st, k, end - k, end);
                protect_regions(k, end - k, win_anon(prot))?;
            } else {
                finish(k, end - k, prot)?;
            }
        }
        join_vmas(st, addr, end);
        Ok(())
    })
    .map_or_else(|e| e, |()| 0)
}

const MADV_DONTNEED: u64 = 4;
const MADV_FREE: u64 = 8;
const MADV_REMOVE: u64 = 9;

/// madvise. `DONTNEED` em memória anônima faz a próxima leitura ver zeros, e em mapa privado de
/// arquivo volta a mostrar o arquivo; `FREE` (só anônima) deixa o Windows descartar quando
/// precisar; `REMOVE` fura o arquivo. Os demais conselhos são só dicas.
pub fn madvise(addr: u64, len: u64, advice: u64) -> i64 {
    if !addr.is_multiple_of(PAGE) || !matches!(advice, 0..=4 | 8..=21) {
        return -EINVAL;
    }
    let len = align_up(len, PAGE);
    let Some(end) = addr.checked_add(len) else {
        return -EINVAL;
    };
    // Furos feitos fora da trava: eles podem precisar soltar e repor as views.
    let mut holes = Vec::new();
    let r = state(|st| -> Result<(), i64> {
        let spans: Vec<(u64, u64, Obj)> = vmas_em(st, addr, end)
            .into_iter()
            .map(|k| {
                let v = &st.vmas[&k];
                let a = addr.max(k);
                (a, v.end.min(end), v.obj.ahead(a - k))
            })
            .collect();
        if spans.iter().map(|t| t.1 - t.0).sum::<u64>() < len {
            return Err(-ENOMEM);
        }
        if advice == MADV_DONTNEED {
            restore_points(st, addr, end)?;
        }
        for (a, b, obj) in spans {
            match (advice, &obj) {
                (MADV_DONTNEED, Obj::Anon(Some(c))) => reload(a, b - a, c)?,
                (MADV_DONTNEED | MADV_FREE, Obj::Anon(None)) => {
                    give_back(a, b - a, advice == MADV_FREE)?
                }
                (MADV_FREE, _) => return Err(-EINVAL),
                (MADV_DONTNEED, Obj::File(m)) if !m.shared => {
                    divide_view(st, a)?;
                    divide_view(st, b)?;
                    for s in views_em(st, a, b) {
                        undo_view(st, s)?;
                    }
                    update(st, a, b)?;
                }
                (MADV_REMOVE, Obj::File(m)) if m.shared => {
                    holes.push((Arc::clone(&m.origin), m.off, b - a))
                }
                (MADV_REMOVE, Obj::File(_) | Obj::Anon(Some(_))) => return Err(-EACCES),
                (MADV_REMOVE, Obj::Anon(None)) => return Err(-EINVAL),
                _ => {}
            }
        }
        Ok(())
    });
    if let Err(e) = r {
        return e;
    }
    for (origin, off, n) in holes {
        let r = match &*origin {
            Origin::Ram(node) => node.punch(off, n),
            Origin::Disk { f, prot, .. } if *prot == PAGE_READWRITE => {
                files::punch_mapped(f, off, n)
            }
            Origin::Disk { .. } => Err(-EOPNOTSUPP),
        };
        if let Err(e) = r {
            return e;
        }
        follow();
    }
    0
}

/// Descarta o que foi escrito na cópia privada e lê o arquivo de novo, mantendo a proteção.
fn reload(addr: u64, len: u64, c: &Copy) -> Result<(), i64> {
    section::regions(addr, len, |a, n, info| {
        if info.State != MEM_COMMIT {
            return Ok(());
        }
        section::protect(a, n, PAGE_READWRITE)?;
        // SAFETY: região commitada em RW, sem alias.
        let dst = unsafe { std::slice::from_raw_parts_mut(a as *mut u8, n as usize) };
        dst.fill(0);
        c.source.read(c.off + (a - addr), dst)?;
        // Código volta com as instruções originais: reescreve antes de proteger.
        if info.Protect == PAGE_EXECUTE_READ {
            veh::add_sites(rewrite::rewrite_range(a, n as usize));
        }
        section::protect(a, n, info.Protect)
    })
}

/// Páginas commitadas de memória anônima: `lazy` só as marca como descartáveis; senão são
/// devolvidas já e voltam zeradas, com a mesma proteção.
fn give_back(addr: u64, len: u64, lazy: bool) -> Result<(), i64> {
    section::regions(addr, len, |a, n, info| {
        if info.State != MEM_COMMIT {
            return Ok(());
        }
        if lazy {
            section::discard(a, n);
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
    state(|st| {
        if addr == 0 || addr < st.heap_base || addr > st.heap_base + HEAP_RESERVE {
            return st.brk as i64;
        }
        let want = align_up(addr, PAGE);
        if want > st.heap_committed {
            let (from, n) = (st.heap_committed, want - st.heap_committed);
            if commit_rw(from, n).is_err() {
                return st.brk as i64;
            }
            st.heap_committed = want;
            register(
                st,
                from,
                n,
                PROT_READ | PROT_WRITE,
                "[heap]",
                Obj::Anon(None),
            );
        }
        st.brk = addr;
        addr as i64
    })
}

/// Registra um mapeamento para /proc/self/maps (imagem e pilha, montadas pelo loader).
pub fn record(addr: u64, len: u64, perms: u64, name: &str) {
    state(|st| register(st, addr, len, perms, name, Obj::Anon(None)));
}

/// Há view na página `p`?
fn has_view(st: &State, p: u64) -> bool {
    st.views
        .range(..=p)
        .next_back()
        .is_some_and(|(s, v)| s + v.len > p)
}

/// Falha de acesso em `addr`: se é um mapeamento de arquivo que passou a alcançar a página
/// (o arquivo cresceu), monta a view. `true` = repetir o acesso.
pub fn missing(addr: u64) -> bool {
    // A falha pode vir do próprio loader com a trava presa: aí não há o que fazer aqui.
    let Some(mut g) = outside_lock() else {
        return false;
    };
    let Some(st) = g.as_mut() else { return false };
    let page = addr & !(PAGE - 1);
    // Com view montada a falha é de proteção, e é do programa. A não ser que a view tenha saído e
    // voltado entre a falha e agora (outro corte): em arquivo, o acesso é repetido uma vez a cada
    // vez que as views saíram.
    if has_view(st, page) {
        let in_file = st
            .vmas
            .range(..=page)
            .next_back()
            .is_some_and(|(_, v)| v.end > page && matches!(v.obj, Obj::File(_)));
        let now = (addr, UNMOUNTS.load(SeqCst));
        return in_file && REPEATED.replace(now) != now;
    }
    // Endereço no fim do espaço: nada o cobre.
    let Some(end) = page.checked_add(PAGE) else {
        return false;
    };
    update(st, page, end).is_ok() && has_view(st, page)
}

/// `addr` está num mapeamento de arquivo, numa página depois do fim dele? (SIGBUS)
pub fn end_beyond(addr: u64) -> bool {
    let Some(g) = outside_lock() else {
        return false;
    };
    let Some(st) = g.as_ref() else { return false };
    let page = addr & !(PAGE - 1);
    let in_file = st
        .vmas
        .range(..=page)
        .next_back()
        .is_some_and(|(_, v)| v.end > page && matches!(v.obj, Obj::File(_)));
    in_file && !has_view(st, page)
}

/// Há algo do convidado mapeado em `addr`? (distingue as duas falhas de SIGSEGV)
pub fn mapped(addr: u64) -> bool {
    // SAFETY: estrutura zerada preenchida por VirtualQuery.
    unsafe {
        let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        VirtualQuery(
            addr as *const _,
            &mut info,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        ) != 0
            && info.State == MEM_COMMIT
    }
}

/// Antes de entregar um buffer do convidado ao Windows: o kernel não passa pela `missing`.
pub fn touch(addr: u64, len: usize) {
    let Some(mut g) = outside_lock() else { return };
    let Some(st) = g.as_mut() else { return };
    if len == 0 || st.vmas.is_empty() {
        return;
    }
    let (a, b) = (addr & !(PAGE - 1), addr.saturating_add(len as u64));
    // O kernel não passa por `missing_rwx`: a página volta a ser gravável antes.
    for p in (a..b).step_by(PAGE as usize) {
        if em_rwx(st, p) && protection(p) == PAGE_EXECUTE_READ {
            let ok = restore_points(st, p, p + PAGE)
                .and_then(|()| protect_regions(p, PAGE, PAGE_READWRITE));
            if ok.is_err() {
                eprintln!("[loader] nao consegui liberar a pagina 0x{p:x}");
            }
        }
    }
    let missing_view = vmas_em(st, a, b).into_iter().any(|k| {
        let v = &st.vmas[&k];
        let (x, y) = (a.max(k), b.min(v.end));
        matches!(v.obj, Obj::File(_))
            && (x & !(PAGE - 1)..y)
                .step_by(PAGE as usize)
                .any(|p| !has_view(st, p))
    });
    if missing_view && let Err(e) = update(st, a, align_up(b, PAGE)) {
        eprintln!("[loader] nao consegui montar o mapeamento em 0x{addr:x} (errno {e})");
    }
}

/// Depois de uma syscall que pode ter encolhido um arquivo: as views passam a mostrar o que há.
pub fn follow() {
    let mut g = lock();
    let Some(st) = g.as_mut() else { return };
    if let Err(e) = update(st, 0, u64::MAX >> 1) {
        eprintln!("[loader] nao consegui ajustar os mapeamentos aos arquivos (errno {e})");
    }
}

/// Tira todas as views de arquivos do disco; devolve as páginas privadas delas.
fn release_disk(st: &mut State) -> Result<Saved, i64> {
    let mut saved = Saved::new();
    for s in st.views.keys().copied().collect::<Vec<_>>() {
        if matches!(*st.views[&s].origin, Origin::Disk { .. }) {
            saved.append(&mut undo_view(st, s)?.1);
        }
    }
    // A seção guardada para o próximo trecho também prende o arquivo.
    for v in st.vmas.values() {
        if let Obj::File(m) = &v.obj
            && let Origin::Disk { sec, .. } = &*m.origin
        {
            sec.lock().expect("mutex de secao envenenado").take();
        }
    }
    UNMOUNTS.fetch_add(1, SeqCst);
    Ok(saved)
}

/// Monta de novo o que `release_disk` tirou, com o tamanho que cada arquivo tiver agora.
fn restore_disk(st: &mut State, saved: Saved) -> Result<(), i64> {
    update(st, 0, u64::MAX >> 1)?;
    for (p, data) in saved {
        restore(st, p, &data)?;
    }
    Ok(())
}

/// Roda `f` sem nenhuma view de arquivo do disco neste processo (outro processo vai cortar um).
/// Quem tocar um mapeamento enquanto isso espera na falta.
pub fn lend(f: impl FnOnce()) {
    let mut g = lock();
    let Some(st) = g.as_mut() else { return f() };
    let saved = release_disk(st);
    f();
    if let Err(e) = saved.and_then(|s| restore_disk(st, s)) {
        eprintln!("[loader] nao consegui repor os mapeamentos (errno {e})");
    }
}

fn mapped_elsewhere(e: &io::Error) -> bool {
    e.raw_os_error() == Some(ERROR_USER_MAPPED_FILE as i32)
}

/// O Windows recusa cortar ou furar um arquivo com view mapeada, e o Linux permite: tira as views
/// do disco (as deste processo e, se preciso, as dos outros), repete a operação e as repõe com o
/// tamanho que o arquivo passou a ter.
pub fn with_disk_loose<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    match op() {
        Err(e) if mapped_elsewhere(&e) => {}
        r => return r,
    }
    let time = crate::neighbors::time();
    let mut g = lock();
    let failed = |_| io::Error::from(io::ErrorKind::Other);
    let saved = match g.as_mut() {
        Some(st) => release_disk(st).map_err(failed)?,
        None => Saved::new(),
    };
    let mut r = op();
    if matches!(&r, Err(e) if mapped_elsewhere(e)) {
        let _loose = time.ask();
        r = op();
    }
    if let Some(st) = g.as_mut() {
        restore_disk(st, saved).map_err(failed)?;
    }
    r
}

/// Texto no formato de /proc/self/maps.
pub fn maps_text() -> String {
    let g = lock();
    let Some(st) = g.as_ref() else {
        return String::new();
    };
    let mut out = String::new();
    for (start, r) in &st.vmas {
        let perm = |bit: u64, c: char| if r.prot & bit != 0 { c } else { '-' };
        let (kind, off) = match &r.obj {
            Obj::File(m) => (if m.shared { 's' } else { 'p' }, m.off),
            Obj::Anon(c) => ('p', c.as_ref().map_or(0, |c| c.off)),
        };
        out.push_str(&format!(
            "{:08x}-{:08x} {}{}{}{kind} {off:08x} 00:00 0          {}\n",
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
pub(crate) mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::MEM_RELEASE;

    const O_RDWR: u64 = 2;
    const O_CREAT: u64 = 0o100;
    const O_TRUNC: u64 = 0o1000;
    const RW: u64 = PROT_READ | PROT_WRITE;
    const MAP_PRIVATE: u64 = 0x02;
    /// Os testes que usam o estado global de `mm` rodam um de cada vez.
    pub(crate) static LOCK: Mutex<()> = Mutex::new(());

    /// Prepara um diretório raiz próprio e a arena; apaga o diretório no fim.
    struct Root(
        std::path::PathBuf,
        #[allow(dead_code)] MutexGuard<'static, ()>,
    );

    impl Root {
        fn new(name: &str) -> Root {
            let t = LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = std::env::temp_dir().join(format!("elfo-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            files::init(dir.clone(), &["/tmp".to_string()]);
            init().unwrap();
            Root(dir, t)
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    fn create(path: &str, content: &[u8]) -> u64 {
        let fd = files::open(path, O_RDWR | O_CREAT | O_TRUNC);
        assert!(fd >= 0, "{path}: open devolveu {fd}");
        let n = files::write(fd as u64, content);
        assert_eq!(n, content.len() as i64, "{path}");
        fd as u64
    }

    fn map(addr: u64, len: u64, prot: u64, flags: u64, fd: u64, off: u64) -> u64 {
        let a = mmap(addr, len, prot, flags, fd, off);
        assert!(a > 0, "mmap devolveu {a}");
        a as u64
    }

    fn byte(x: u64) -> u8 {
        touch(x, 1);
        // SAFETY: página que o teste sabe estar mapeada e legível.
        unsafe { *(x as *const u8) }
    }

    fn put(x: u64, v: u8) {
        touch(x, 1);
        // SAFETY: página que o teste sabe estar mapeada em RW.
        unsafe { *(x as *mut u8) = v }
    }

    /// Proteção Win32 da página, ou 0 se não há memória nela (o acesso falha).
    fn protection(a: u64) -> u32 {
        let mut p = 0;
        section::regions(a, PAGE, |_, _, info| {
            if info.State == MEM_COMMIT {
                p = info.Protect;
            }
            Ok(())
        })
        .unwrap();
        p
    }

    fn accessible(a: u64) -> bool {
        touch(a, 1);
        !matches!(protection(a), 0 | PAGE_NOACCESS)
    }

    fn free_slot(a: u64, len: u64) -> bool {
        state(|st| is_free(st, a, len))
    }

    #[test]
    fn private_mapping_is_copy_on_write() {
        let root = Root::new("mmp");
        let mut content = vec![0u8; PAGE as usize];
        content[..4].copy_from_slice(b"ABCD");
        for path in ["/priv.bin", "/tmp/priv.bin"] {
            let fd = create(path, &content);
            let a = map(0, PAGE, RW, MAP_PRIVATE, fd, 0);
            let s = map(0, PAGE, RW, MAP_SHARED, fd, 0);
            // Enquanto não escreve, o privado vê o que os outros gravam.
            put(s + 1, b'x');
            assert_eq!((byte(a), byte(a + 1)), (b'A', b'x'), "{path}");
            put(a, b'Z');
            assert_eq!((byte(a), byte(s)), (b'Z', b'A'), "{path}");
            assert_eq!(msync(a, PAGE), 0);
            let mut read = [0u8];
            assert_eq!(files::pread(fd, 0, &mut read), Ok(1));
            assert_eq!(read[0], b'A');
            assert_eq!((munmap(a, PAGE), munmap(s, PAGE)), (0, 0));
            files::close(fd);
        }
        assert_eq!(&std::fs::read(root.0.join("priv.bin")).unwrap()[..2], b"Ax");
    }

    #[test]
    fn shared_mapping_of_disk_and_temp_fs_by_section() {
        let root = Root::new("mm");
        let zeros = vec![0u8; PAGE as usize];
        let fd = create("/dado.bin", &zeros);
        let addr = map(0, PAGE, RW, MAP_SHARED, fd, 0);
        put(addr, 0xAB);
        assert_eq!(msync(addr, PAGE), 0);
        assert_eq!(std::fs::read(root.0.join("dado.bin")).unwrap()[0], 0xAB);
        assert_eq!(munmap(addr, PAGE), 0);
        files::close(fd);

        let fd = create("/tmp/x.bin", &zeros);
        let addr = map(0, PAGE, RW, MAP_SHARED, fd, 0);
        put(addr, 0xCD);
        // Cresce o arquivo com o mapeamento ativo.
        let sevens = [7u8; PAGE as usize];
        assert_eq!(files::pwrite(fd, 5 * PAGE, &sevens), Ok(PAGE as usize));
        assert_eq!(byte(addr), 0xCD, "view perdeu o conteudo ao crescer");
        let mut buf = [0u8; 1];
        assert_eq!(files::pread(fd, 0, &mut buf), Ok(1));
        assert_eq!(buf[0], 0xCD);
        assert_eq!(munmap(addr, PAGE), 0);
        files::close(fd);
    }

    #[test]
    fn munmap_partial_and_exact_in_pages() {
        let root = Root::new("mmu");
        let content = vec![9u8; (256 << 10) + 100];
        let size = content.len() as u64;
        for path in ["/grande.bin", "/tmp/grande.bin"] {
            for flags in [MAP_SHARED, MAP_PRIVATE] {
                let fd = create(path, &content);
                let a = map(0, size, RW, flags, fd, 0);
                // Escrita privada antes do corte: sobrevive ao remapeamento das sobras.
                put(a + 8, 1);
                put(a + 5 * PAGE, 2);
                assert_eq!(munmap(a + PAGE, 3 * PAGE), 0);
                assert!(free_slot(a + PAGE, 3 * PAGE), "{path}");
                assert_eq!(protection(a + PAGE), 0);
                assert_eq!((byte(a + 8), byte(a + 4 * PAGE)), (1, 9), "{path}");
                assert_eq!(byte(a + 5 * PAGE), 2, "{path} flags={flags}");
                put(a + (200 << 10), 3);
                assert_eq!(byte(a + (200 << 10)), 3);
                assert_eq!(munmap(a, size), 0);
                assert!(free_slot(a, size.next_multiple_of(PAGE)));
                files::close(fd);
            }
        }
        assert_eq!(
            std::fs::read(root.0.join("grande.bin")).unwrap()[200 << 10],
            9,
            "a ultima abertura (privada) recriou o arquivo"
        );
    }

    #[test]
    fn dontneed_on_private_copy_rereads_the_file() {
        const MADV_NORMAL: u64 = 0;
        let _root = Root::new("mmd");
        let content: Vec<u8> = (0..4 * PAGE).map(|i| (i / PAGE) as u8 + 1).collect();
        for path in ["/priv.bin", "/tmp/priv.bin"] {
            let fd = create(path, &content);
            // Duas páginas do arquivo a partir da segunda.
            let a = map(0, 2 * PAGE, RW, MAP_PRIVATE, fd, PAGE);
            files::close(fd);
            put(a, 99);
            put(a + PAGE, 99);
            assert_eq!(madvise(a, PAGE, MADV_NORMAL), 0);
            assert_eq!(byte(a), 99);
            assert_eq!(madvise(a, PAGE, MADV_FREE), -EINVAL);
            // Só a segunda página, e ela era só de leitura.
            assert_eq!(mprotect(a + PAGE, PAGE, PROT_READ), 0);
            assert_eq!(madvise(a + PAGE, PAGE, MADV_DONTNEED), 0);
            assert_eq!((byte(a), byte(a + PAGE)), (99, 3), "{path}");
            assert_eq!(protection(a + PAGE), PAGE_READONLY);
            // mremap leva a origem junto e o crescimento mostra o resto do arquivo.
            assert_eq!(mprotect(a + PAGE, PAGE, RW), 0);
            let b = mremap(a, 2 * PAGE, 3 * PAGE, 1, 0);
            assert!(b > 0, "mremap devolveu {b}");
            let b = b as u64;
            assert_eq!((byte(b), byte(b + PAGE), byte(b + 2 * PAGE)), (99, 3, 4));
            put(b + 2 * PAGE, 99);
            assert_eq!(madvise(b, 3 * PAGE, MADV_DONTNEED), 0);
            assert_eq!((byte(b), byte(b + PAGE), byte(b + 2 * PAGE)), (2, 3, 4));
            assert_eq!(munmap(b, 3 * PAGE), 0);
        }
    }

    #[test]
    fn moving_mremap_carries_private_pages() {
        let _root = Root::new("mmr");
        let fd = create("/m.bin", &vec![5u8; 3 * PAGE as usize]);
        let a = map(0, 2 * PAGE, RW, MAP_PRIVATE, fd, 0);
        // Ocupa a página seguinte, para não haver como crescer no lugar.
        let anon = MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED;
        map(a + 2 * PAGE, PAGE, RW, anon, 0, 0);
        put(a + PAGE, 6);
        // Sem MAYMOVE não muda de lugar (é como o musl mede a pilha).
        assert_eq!(mremap(a, 2 * PAGE, 3 * PAGE, 0, 0), -ENOMEM);
        assert_eq!(mremap(a + 64 * PAGE, PAGE, 2 * PAGE, 1, 0), -EFAULT);
        let b = mremap(a, 2 * PAGE, 3 * PAGE, MREMAP_MAYMOVE, 0);
        assert!(b > 0 && b as u64 != a, "mremap devolveu {b}");
        let b = b as u64;
        assert_eq!((byte(b), byte(b + PAGE), byte(b + 2 * PAGE)), (5, 6, 5));
        assert!(free_slot(a, 2 * PAGE));
        // MREMAP_FIXED leva para o endereço pedido, por cima do que houver.
        let fixed = MREMAP_MAYMOVE | MREMAP_FIXED;
        assert_eq!(mremap(b, 3 * PAGE, 2 * PAGE, fixed, a), a as i64);
        assert_eq!((byte(a), byte(a + PAGE)), (5, 6));
        assert!(free_slot(b, 3 * PAGE));
        assert_eq!(munmap(a, 3 * PAGE), 0);
        files::close(fd);
    }

    #[test]
    fn disk_view_follows_file_size() {
        let root = Root::new("mmc");
        let host = root.0.join("cresce.bin");
        let fd = create("/cresce.bin", b"");
        // Arquivo vazio mapeado em 1 MB: nada é acessível ainda.
        let a = map(0, 1 << 20, RW, MAP_SHARED, fd, 0);
        let check = |size: u64| {
            let end = size.next_multiple_of(PAGE);
            if size > 0 {
                assert!(accessible(a + end - PAGE), "tam={size}");
            }
            assert!(!accessible(a + end), "tam={size}");
        };
        check(0);
        // Cresce por ftruncate e por escrita.
        assert_eq!(files::truncate(fd, 100), 0);
        check(100);
        put(a, 7);
        assert_eq!(files::pwrite(fd, 70_000, b"fim"), Ok(3));
        check(70_003);
        assert_eq!((byte(a), byte(a + 70_000)), (7, b'f'));
        // Cresce por fora do loader, dentro da mesma página e além dela.
        {
            use std::os::windows::fs::FileExt;
            let h = std::fs::OpenOptions::new().write(true).open(&host).unwrap();
            h.seek_write(b"g", 70_100).unwrap();
            h.seek_write(b"h", 90_000).unwrap();
        }
        assert_eq!((byte(a + 70_100), byte(a + 90_000)), (b'g', b'h'));
        // mprotect cruzando view e placeholder, mantido quando o arquivo cresce.
        assert_eq!(mprotect(a, 1 << 20, PROT_READ), 0);
        assert_eq!(files::truncate(fd, 200_000), 0);
        assert!(accessible(a + 150_000));
        assert_eq!(protection(a + 150_000), PAGE_READONLY);
        assert_eq!(mprotect(a, 1 << 20, RW), 0);
        put(a + 150_000, 8);
        // Corte com a view ativa (o Windows recusaria sem soltá-la).
        assert_eq!(files::truncate(fd, 5000), 0);
        follow();
        check(5000);
        assert_eq!(std::fs::metadata(&host).unwrap().len(), 5000);
        assert_eq!((byte(a), byte(a + 4999)), (7, 0));
        // PUNCH_HOLE e MADV_REMOVE no arquivo mapeado.
        put(a + 4097, 9);
        assert_eq!(files::fallocate(fd, 3, 4096, 904), 0);
        follow();
        assert_eq!((byte(a), byte(a + 4097)), (7, 0));
        assert_eq!(madvise(a, PAGE, MADV_REMOVE), 0);
        assert_eq!(byte(a), 0);
        // O_TRUNC por outra abertura.
        let other = files::open("/cresce.bin", O_RDWR | O_TRUNC);
        assert!(other >= 0, "open com O_TRUNC devolveu {other}");
        follow();
        check(0);
        assert_eq!(files::pwrite(fd, 0, b"volta"), Ok(5));
        check(5);
        put(a, b'V');
        assert_eq!(msync(a, 1 << 20), 0);
        assert_eq!(std::fs::read(&host).unwrap(), b"Volta");
        // Parte desmapeada não volta quando o arquivo cresce.
        assert_eq!(munmap(a + PAGE, PAGE), 0);
        assert_eq!(files::truncate(fd, 1 << 20), 0);
        assert!(!accessible(a + PAGE) && free_slot(a + PAGE, PAGE));
        assert!(accessible(a) && accessible(a + 2 * PAGE));
        assert_eq!(munmap(a, 1 << 20), 0);
        files::close(fd);
        files::close(other as u64);
    }

    #[test]
    fn cut_preserves_private_pages_still_in_the_file() {
        let _root = Root::new("mmt");
        for path in ["/c.bin", "/tmp/c.bin"] {
            let fd = create(path, &vec![4u8; 4 * PAGE as usize]);
            let a = map(0, 4 * PAGE, RW, MAP_PRIVATE, fd, 0);
            put(a, 1);
            put(a + 3 * PAGE, 3);
            assert_eq!(files::truncate(fd, 2 * PAGE), 0);
            follow();
            assert_eq!((byte(a), byte(a + PAGE)), (1, 4), "{path}");
            assert!(!accessible(a + 2 * PAGE));
            assert_eq!(files::truncate(fd, 4 * PAGE), 0);
            follow();
            // O que passou do fim foi descartado, como no Linux.
            assert_eq!((byte(a), byte(a + 3 * PAGE)), (1, 0), "{path}");
            assert_eq!(munmap(a, 4 * PAGE), 0);
            files::close(fd);
        }
    }

    #[test]
    fn map_fixed_at_any_page() {
        let _root = Root::new("mmf");
        let anon = MAP_FIXED | MAP_ANONYMOUS | MAP_PRIVATE;
        let fixed = MAP_SHARED | MAP_FIXED;
        for path in ["/fixo.bin", "/tmp/fixo.bin"] {
            let fd = create(path, &vec![0u8; 3 * PAGE as usize]);
            let base = map(0, 16 * PAGE, RW, MAP_PRIVATE | MAP_ANONYMOUS, 0, 0);
            put(base, 1);
            put(base + 6 * PAGE, 3);
            // Duas views do mesmo trecho em páginas vizinhas, com deslocamento de 4 KB.
            for a in [base + PAGE, base + 2 * PAGE] {
                assert_eq!(map(a, PAGE, RW, fixed, fd, PAGE), a, "{path}");
            }
            put(base + PAGE + 5, 42);
            assert_eq!(byte(base + 2 * PAGE + 5), 42);
            let mut read = [0u8];
            assert_eq!(files::pread(fd, PAGE + 5, &mut read), Ok(1));
            assert_eq!(read[0], 42);
            assert_eq!((byte(base), byte(base + 6 * PAGE)), (1, 3));
            // mprotect atravessando reserva, views e reserva.
            assert_eq!(mprotect(base, 16 * PAGE, PROT_READ), 0, "{path}");
            assert_eq!(mprotect(base, 16 * PAGE, RW), 0);
            // Anônimo por cima de uma das views: volta a ser memória zerada.
            map(base + PAGE, PAGE, RW, anon, 0, 0);
            assert_eq!(byte(base + PAGE + 5), 0);
            put(base + PAGE + 5, 9);
            assert_eq!(byte(base + 2 * PAGE + 5), 42);
            // Uma página anônima no meio de uma view de três.
            map(base + 8 * PAGE, 3 * PAGE, RW, fixed, fd, 0);
            map(base + 9 * PAGE, PAGE, RW, anon, 0, 0);
            put(base + 8 * PAGE, 11);
            put(base + 9 * PAGE, 12);
            put(base + 10 * PAGE, 13);
            let mut pages = [0u8; 3];
            for (i, p) in pages.iter_mut().enumerate() {
                let mut um = [0u8];
                assert_eq!(files::pread(fd, i as u64 * PAGE, &mut um), Ok(1));
                *p = um[0];
            }
            assert_eq!(pages, [11, 0, 13], "{path}");
            // Anônimo atravessando tudo, e desmapear.
            assert_eq!(map(base, 16 * PAGE, RW, anon, 0, 0), base);
            assert_eq!(byte(base + 2 * PAGE + 5), 0);
            assert_eq!(munmap(base, 16 * PAGE), 0);
            assert!(free_slot(base, 16 * PAGE));
            // Só leitura em descritor só de leitura não vira gravável; NOREPLACE não sobrepõe.
            let ro = PROT_READ;
            map(base + PAGE, PAGE, ro, fixed, fd, 0);
            let noreplace = MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE;
            assert_eq!(mmap(base, 2 * PAGE, RW, noreplace, 0, 0), -EEXIST);
            assert_eq!(munmap(base + PAGE, PAGE), 0);
            files::close(fd);
        }
    }

    #[test]
    fn map_fixed_outside_the_arena() {
        let _root = Root::new("mmx");
        let anon = MAP_FIXED | MAP_ANONYMOUS | MAP_PRIVATE;
        // Um endereço que o Windows acabou de mostrar estar livre.
        // As outras threads do processo de teste também alocam: se alguém ocupar o endereço entre
        // a liberação e o mmap, tenta outro.
        let p = (0..32)
            .find_map(|_| {
                let a = section::reserve_placeholder(None, 4 * GRAN).unwrap();
                // SAFETY: libera o placeholder reservado na linha acima.
                assert_ne!(unsafe { VirtualFree(a as *mut c_void, 0, MEM_RELEASE) }, 0);
                let p = a + GRAN + PAGE;
                if mmap(p, PAGE, RW, anon, 0, 0) != p as i64 {
                    return None;
                }
                put(p, 5);
                // O vizinho também tem de continuar livre.
                if mmap(p + PAGE, 2 * GRAN, RW, anon, 0, 0) != (p + PAGE) as i64 {
                    assert_eq!(munmap(p, PAGE), 0);
                    return None;
                }
                Some(p)
            })
            .expect("nenhum endereço livre fora da arena");
        assert_eq!(byte(p), 5);
        assert_eq!(munmap(p, 2 * GRAN + PAGE), 0);
        assert_eq!(map(p, PAGE, RW, anon, 0, 0), p);
        assert_eq!(byte(p), 0);
        assert_eq!(munmap(p, PAGE), 0);
    }

    #[test]
    fn unmapped_address_can_be_reused() {
        let _root = Root::new("mme");
        let anon = MAP_ANONYMOUS | MAP_PRIVATE;
        let a = map(0, 3 * PAGE, RW, anon, 0, 0);
        put(a + PAGE, 1);
        assert_eq!(munmap(a, 3 * PAGE), 0);
        assert_eq!(map(0, 3 * PAGE, RW, anon, 0, 0), a);
        assert_eq!(byte(a + PAGE), 0);
        assert_eq!(munmap(a, 3 * PAGE), 0);
    }
}
