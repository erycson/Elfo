//! Memória do convidado. A arena é um *placeholder* do NT, fatiado em páginas de 4 KB: memória
//! privada e views de arquivo ficam lado a lado, na mesma granulação do Linux. Os 64 KB do Windows
//! não aparecem para o programa.
//!
//! Duas camadas:
//! - **regiões** (`vmas`): o que o convidado pediu (proteção, nome, anônimo ou arquivo);
//! - **views**: o que o NT tem mapeado. Num mapeamento de arquivo, o que não tem view é
//!   *placeholder*: está além do fim do arquivo (no Linux, SIGBUS) ou ainda não foi montado.
//!
//! Arquivo que cresce é resolvido na falha de acesso (`falta`), inclusive quando quem o cresceu foi
//! outro processo do Windows. Arquivo que encolhe é resolvido depois da syscall (`acompanha`).
//! Mapeamento privado é cópia-na-escrita; as páginas já copiadas são preservadas quando a view
//! precisa ser refeita.
//!
//! Código executável é cópia em memória privada, reescrita (int3 nas syscalls e nos fs:) antes de
//! ficar RX (W^X). Região RWX alterna por página entre RW e RX (`falta_rwx`).
//!
//! Ordem de travas: tabela de arquivos -> STATE -> nó do temp FS.

use crate::files::{Fonte, MapSrc};
use crate::ram::RamNode;
use crate::section::{self, Section};
use crate::sys::errno::{EACCES, EEXIST, EFAULT, EINVAL, ENOMEM, EOPNOTSUPP, EPERM};
use crate::{files, rewrite, trace, veh};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::ops::{Deref, DerefMut};
use std::os::windows::io::AsRawHandle;
use std::sync::{Arc, Mutex, MutexGuard};
use windows_sys::Win32::Foundation::{ERROR_USER_MAPPED_FILE, HANDLE};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_DECOMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_NOACCESS,
    PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY, VirtualAlloc, VirtualFree,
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
enum Origem {
    Disco {
        f: Arc<File>,
        /// A seção de um arquivo do disco tem o tamanho que ele tinha ao ser criada.
        sec: Mutex<Option<(u64, Arc<Section>)>>,
        prot: u32,
    },
    Ram(Arc<RamNode>),
}

/// Trecho que dá para mapear a partir de um deslocamento do arquivo.
struct Trecho {
    sec: Arc<Section>,
    sec_off: u64,
    /// Bytes de endereço (páginas inteiras).
    len: u64,
    /// Bytes da seção que a view mostra (menos que `len` na última página de um arquivo do disco).
    visivel: u64,
}

fn tamanho(f: &File) -> u64 {
    f.metadata().map_or(0, |m| m.len())
}

impl Origem {
    /// O que o arquivo tem em `off` (múltiplo de página), até `max` bytes. `None`: além do fim.
    fn trecho(&self, off: u64, max: u64) -> Result<Option<Trecho>, i64> {
        match self {
            Origem::Disco { f, sec, prot } => {
                let tam = tamanho(f);
                if off >= tam {
                    return Ok(None);
                }
                let mut guarda = sec.lock().expect("mutex de secao envenenado");
                let atual = match &*guarda {
                    Some((t, s)) if *t == tam => Arc::clone(s),
                    _ => {
                        let h = f.as_raw_handle() as HANDLE;
                        let s = Arc::new(section::create_for_file(h, *prot)?);
                        *guarda = Some((tam, Arc::clone(&s)));
                        s
                    }
                };
                let visivel = (tam - off).min(max);
                Ok(Some(Trecho {
                    sec: atual,
                    sec_off: off,
                    len: visivel.next_multiple_of(PAGE),
                    visivel,
                }))
            }
            Origem::Ram(node) => Ok(node.trecho(off)?.map(|(sec, sec_off, n)| Trecho {
                sec,
                sec_off,
                len: n.min(max),
                visivel: n.min(max),
            })),
        }
    }
}

/// View de seção mapeada na arena.
#[derive(Clone)]
struct View {
    len: u64,
    visivel: u64,
    origem: Arc<Origem>,
    /// Deslocamento no arquivo.
    off: u64,
    sec: Arc<Section>,
    sec_off: u64,
    privado: bool,
}

impl View {
    /// A view ainda mostra o arquivo como ele está.
    fn vale(&self) -> bool {
        match &*self.origem {
            Origem::Disco { f, .. } => {
                let tam = tamanho(f);
                self.off + self.visivel <= tam
                    && (self.visivel == self.len || self.off + self.visivel == tam)
            }
            Origem::Ram(node) => node.mostra(self.off, self.len, &self.sec),
        }
    }
}

/// Cópia privada de um arquivo em memória anônima (código executável e arquivos gerados).
#[derive(Clone)]
struct Copia {
    fonte: Arc<Fonte>,
    off: u64,
    /// Pedida com `MAP_SHARED`: escrever nela não chegaria ao arquivo.
    compartilhada: bool,
}

#[derive(Clone)]
struct Mapa {
    origem: Arc<Origem>,
    off: u64,
    shared: bool,
    /// O descritor permitia escrever (`mprotect` com escrita num mapa compartilhado).
    grava: bool,
}

#[derive(Clone)]
enum Obj {
    Anon(Option<Copia>),
    Arquivo(Mapa),
}

impl Obj {
    /// O mesmo objeto, `n` bytes adiante.
    fn adiante(&self, n: u64) -> Obj {
        let mut o = self.clone();
        match &mut o {
            Obj::Anon(Some(c)) => c.off += n,
            Obj::Arquivo(m) => m.off += n,
            Obj::Anon(None) => {}
        }
        o
    }

    /// `b` é a continuação deste objeto, `n` bytes adiante?
    fn segue(&self, b: &Obj, n: u64) -> bool {
        match (self, b) {
            (Obj::Anon(None), Obj::Anon(None)) => true,
            (Obj::Anon(Some(x)), Obj::Anon(Some(y))) => {
                Arc::ptr_eq(&x.fonte, &y.fonte) && y.off == x.off + n
            }
            (Obj::Arquivo(x), Obj::Arquivo(y)) => {
                Arc::ptr_eq(&x.origem, &y.origem) && x.shared == y.shared && y.off == x.off + n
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
    livres: BTreeMap<u64, u64>,
    /// Faixas que são nossas: a arena e o que um `MAP_FIXED` pediu fora dela.
    geridas: Vec<(u64, u64)>,
    /// Páginas de views privadas que já são cópia.
    sujas: BTreeSet<u64>,
    /// Pontos reescritos em código gerado pelo programa: endereço e bytes originais.
    jit: BTreeMap<u64, Vec<u8>>,
}

/// Páginas privadas guardadas antes de desfazer uma view.
type Salvas = Vec<(u64, Vec<u8>)>;

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// Quantas vezes as views do disco foram tiradas: quem falhou durante isso repete o acesso.
static DESMONTES: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Último acesso repetido sem nada a montar: endereço e `DESMONTES` de então.
    static REPETIDO: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
    static COM_A_TRAVA: Cell<bool> = const { Cell::new(false) };
    /// Página liberada por uma instrução em `falta_rwx`.
    static PASSO: Cell<u64> = const { Cell::new(0) };
}

/// `STATE` preso por esta thread. Marca quem o tem, para `falta` e `toca` distinguirem a própria
/// thread (não há como esperar) de outra (é só esperar).
struct Trava(MutexGuard<'static, Option<State>>);

impl Deref for Trava {
    type Target = Option<State>;
    fn deref(&self) -> &Option<State> {
        &self.0
    }
}

impl DerefMut for Trava {
    fn deref_mut(&mut self) -> &mut Option<State> {
        &mut self.0
    }
}

impl Drop for Trava {
    fn drop(&mut self) {
        COM_A_TRAVA.set(false);
    }
}

fn lock() -> Trava {
    let g = STATE.lock().expect("mutex de memoria envenenado");
    COM_A_TRAVA.set(true);
    Trava(g)
}

/// `None` quando é esta própria thread que está com a trava.
fn lock_de_fora() -> Option<Trava> {
    (!COM_A_TRAVA.get()).then(lock)
}

fn estado<T>(f: impl FnOnce(&mut State) -> T) -> T {
    f(lock().as_mut().expect("mm::init nao foi chamado"))
}

fn align_up(v: u64, a: u64) -> u64 {
    (v + a - 1) & !(a - 1)
}

/// Chaves de `mapa` cujo intervalo [chave, fim(valor)) cruza [a, b).
fn cruzam<V>(mapa: &BTreeMap<u64, V>, a: u64, b: u64, fim: impl Fn(u64, &V) -> u64) -> Vec<u64> {
    let antes = mapa
        .range(..a)
        .next_back()
        .filter(|(s, v)| fim(**s, v) > a)
        .map(|(s, _)| *s);
    antes
        .into_iter()
        .chain(mapa.range(a..b).map(|(s, _)| *s))
        .collect()
}

fn vmas_em(st: &State, a: u64, b: u64) -> Vec<u64> {
    cruzam(&st.vmas, a, b, |_, v| v.end)
}

fn views_em(st: &State, a: u64, b: u64) -> Vec<u64> {
    cruzam(&st.views, a, b, |s, v| s + v.len)
}

/// Partes de [a, b) fora de `tirar` (intervalos ordenados).
fn menos(a: u64, b: u64, tirar: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut saida = Vec::new();
    let mut pos = a;
    for &(x, y) in tirar {
        if x > pos {
            saida.push((pos, x.min(b)));
        }
        pos = pos.max(y);
    }
    if pos < b {
        saida.push((pos, b));
    }
    saida.retain(|(x, y)| x < y);
    saida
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

fn win_view(prot: u64, privado: bool) -> u32 {
    match win_anon(prot) {
        PAGE_READWRITE if privado => PAGE_WRITECOPY,
        p => p,
    }
}

/// Anota as páginas de views privadas em [a, b) que o NT já copiou (aparecem como RW).
fn anota_sujas(st: &mut State, a: u64, b: u64) {
    for s in views_em(st, a, b) {
        let v = &st.views[&s];
        if !v.privado {
            continue;
        }
        let (x, y) = (a.max(s), b.min(s + v.len));
        let sujas = &mut st.sujas;
        // Falha aqui significaria view inexistente, e ela está registrada.
        let _ = section::regioes(x, y - x, |r, n, info| {
            if info.State == MEM_COMMIT
                && matches!(info.Protect, PAGE_READWRITE | PAGE_EXECUTE_READWRITE)
            {
                sujas.extend((r..r + n).step_by(PAGE as usize));
            }
            Ok(())
        });
    }
}

/// Conteúdo das páginas privadas de [a, b).
fn salva(st: &mut State, a: u64, b: u64) -> Result<Salvas, i64> {
    anota_sujas(st, a, b);
    let mut salvas = Salvas::new();
    for &p in st.sujas.range(a..b) {
        section::protege(p, PAGE, PAGE_READONLY)?;
        // SAFETY: página de view commitada, agora legível.
        salvas.push((p, unsafe { crate::mem::slice(p, PAGE as usize) }.to_vec()));
    }
    Ok(salvas)
}

/// Repõe uma página privada em `p`, se há view ali (a que o corte levou não volta).
fn repoe(st: &mut State, p: u64, dados: &[u8]) -> Result<(), i64> {
    let Some((&s, v)) = st.views.range(..=p).next_back() else {
        return Ok(());
    };
    if s + v.len <= p || !v.privado {
        return Ok(());
    }
    section::protege(p, PAGE, PAGE_WRITECOPY)?;
    // SAFETY: página de view privada com cópia-na-escrita.
    unsafe { crate::mem::slice_mut(p, PAGE as usize) }.copy_from_slice(dados);
    st.sujas.insert(p);
    protege_views(st, p, p + PAGE)
}

/// Desfaz a view que começa em `s`, deixando placeholder; devolve as páginas privadas copiadas.
fn desfaz_view(st: &mut State, s: u64) -> Result<(View, Salvas), i64> {
    let len = st.views[&s].len;
    let salvas = salva(st, s, s + len)?;
    for (p, _) in &salvas {
        st.sujas.remove(p);
    }
    section::esvazia(s);
    Ok((st.views.remove(&s).expect("view registrada"), salvas))
}

/// Aplica nas views de [a, b) a proteção das regiões.
fn protege_views(st: &State, a: u64, b: u64) -> Result<(), i64> {
    for s in views_em(st, a, b) {
        let v = &st.views[&s];
        let (x, y) = (a.max(s), b.min(s + v.len));
        for k in vmas_em(st, x, y) {
            let r = &st.vmas[&k];
            let (i, f) = (x.max(k), y.min(r.end));
            section::protege(i, f - i, win_view(r.prot, v.privado))?;
        }
    }
    Ok(())
}

/// Mapeia `v` em `addr`, que precisa estar vazio, e repõe as páginas privadas.
fn monta_view(st: &mut State, addr: u64, v: View, salvas: &Salvas) -> Result<(), i64> {
    section::isola(addr, v.len)?;
    let inicial = if v.privado {
        PAGE_WRITECOPY
    } else {
        match &*v.origem {
            Origem::Disco { prot, .. } => *prot,
            Origem::Ram(_) => PAGE_READWRITE,
        }
    };
    section::preenche(addr, &v.sec, v.sec_off, v.visivel, inicial)?;
    let len = v.len;
    st.views.insert(addr, v);
    protege_views(st, addr, addr + len)?;
    for (p, dados) in salvas {
        if (addr..addr + len).contains(p) {
            repoe(st, *p, dados)?;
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
    let (v, salvas) = desfaz_view(st, s)?;
    let n = at - s;
    let mut antes = v.clone();
    antes.len = n;
    antes.visivel = v.visivel.min(n);
    let mut depois = v.clone();
    depois.len = v.len - n;
    depois.visivel = v.visivel - n;
    depois.off += n;
    depois.sec_off += n;
    monta_view(st, s, antes, &salvas)?;
    monta_view(st, at, depois, &salvas)
}

fn divide_vma(st: &mut State, at: u64) {
    let Some((&s, _)) = st
        .vmas
        .range(..at)
        .next_back()
        .filter(|(_, v)| v.end > at)
    else {
        return;
    };
    let v = st.vmas.get_mut(&s).expect("regiao registrada");
    let mut depois = v.clone();
    v.end = at;
    depois.obj = depois.obj.adiante(at - s);
    st.vmas.insert(at, depois);
}

/// Junta regiões anônimas iguais e vizinhas, como o Linux faz.
fn junta_vmas(st: &mut State, a: u64, b: u64) {
    let mut chaves = vmas_em(st, a.saturating_sub(1), b.saturating_add(1)).into_iter();
    let Some(mut atual) = chaves.next() else {
        return;
    };
    for k in chaves {
        let (x, y) = (&st.vmas[&atual], &st.vmas[&k]);
        if x.end == k && x.prot == y.prot && x.name == y.name && x.obj.segue(&y.obj, k - atual) {
            let fim = y.end;
            st.vmas.remove(&k);
            st.vmas.get_mut(&atual).expect("regiao registrada").end = fim;
        } else {
            atual = k;
        }
    }
}

/// Registra uma região (substitui o que o registro tinha ali, sem mexer na memória).
fn registra(st: &mut State, addr: u64, len: u64, prot: u64, name: &str, obj: Obj) {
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
    junta_vmas(st, addr, end);
}

fn ocupa(st: &mut State, a: u64, b: u64) {
    for s in cruzam(&st.livres, a, b, |_, f| *f) {
        let f = st.livres.remove(&s).expect("livre registrado");
        if s < a {
            st.livres.insert(s, a);
        }
        if f > b {
            st.livres.insert(b, f);
        }
    }
}

fn libera_faixa(st: &mut State, mut a: u64, mut b: u64) {
    if let Some((&s, &f)) = st.livres.range(..=a).next_back()
        && f >= a
    {
        a = s;
        b = b.max(f);
    }
    while let Some((&s, &f)) = st.livres.range(a..=b).next() {
        st.livres.remove(&s);
        b = b.max(f);
    }
    st.livres.insert(a, b);
}

/// Primeiro endereço livre, múltiplo de `grao`, com `len` bytes a partir de `de`.
fn acha(st: &State, len: u64, de: u64, grao: u64) -> Option<u64> {
    st.livres
        .iter()
        .map(|(&s, &f)| (align_up(s.max(de), grao), f))
        .find(|(s, f)| f.saturating_sub(*s) >= len)
        .map(|(s, _)| s)
}

fn esta_livre(st: &State, a: u64, len: u64) -> bool {
    st.livres
        .range(..=a)
        .next_back()
        .is_some_and(|(_, &f)| a.checked_add(len).is_some_and(|b| b <= f))
}

/// Passa a gerir [a, b) por inteiro (`MAP_FIXED` fora da arena): reserva placeholders nos blocos
/// de 64 KB que faltam.
fn garante_gerida(st: &mut State, a: u64, b: u64) -> Result<(), i64> {
    st.geridas.sort_unstable();
    for (x, y) in menos(a, b, &st.geridas.clone()) {
        let (ini, fim) = (x & !(GRAN - 1), align_up(y, GRAN));
        for (i, f) in menos(ini, fim, &st.geridas.clone()) {
            section::reserva_placeholder(Some(i), f - i).map_err(|_| -ENOMEM)?;
            st.geridas.push((i, f));
            st.geridas.sort_unstable();
            libera_faixa(st, i, f);
        }
    }
    Ok(())
}

/// Ocupa [a, a+len), livre, com uma reserva privada sem commit.
fn aloca_anon(st: &mut State, a: u64, len: u64) -> Result<(), i64> {
    section::isola(a, len)?;
    section::aloca_privada(a, len)?;
    ocupa(st, a, a + len);
    Ok(())
}

/// Tira tudo que houver em [a, b) e devolve o espaço (munmap e MAP_FIXED).
fn remove(st: &mut State, a: u64, b: u64) -> Result<(), i64> {
    esquece_pontos(st, a, b);
    divide_view(st, a)?;
    divide_view(st, b)?;
    divide_vma(st, a);
    divide_vma(st, b);
    for s in views_em(st, a, b) {
        desfaz_view(st, s)?;
    }
    for (gi, gf) in st.geridas.clone() {
        let (x, y) = (a.max(gi), b.min(gf));
        if x >= y {
            continue;
        }
        // O que não é livre nem mapeamento de arquivo é memória privada nossa.
        let mut fora: Vec<(u64, u64)> = cruzam(&st.livres, x, y, |_, f| *f)
            .into_iter()
            .map(|s| (s, st.livres[&s]))
            .collect();
        fora.extend(
            vmas_em(st, x, y)
                .into_iter()
                .filter(|s| matches!(st.vmas[s].obj, Obj::Arquivo(_)))
                .map(|s| (s, st.vmas[&s].end)),
        );
        fora.sort_unstable();
        for (i, f) in menos(x, y, &fora) {
            section::devolve_privada(i, f - i)?;
        }
        libera_faixa(st, x, y);
    }
    for s in vmas_em(st, a, b) {
        st.vmas.remove(&s);
    }
    Ok(())
}

fn pontos_em(st: &State, a: u64, b: u64) -> Vec<u64> {
    st.jit.range(a..b).map(|(&p, _)| p).collect()
}

/// A memória vai sumir: os pontos dela também.
fn esquece_pontos(st: &mut State, a: u64, b: u64) {
    for p in pontos_em(st, a, b) {
        st.jit.remove(&p);
        veh::remove_site(p);
    }
}

/// Repõe os bytes que o programa escreveu. A página tocada fica RW.
fn restaura_pontos(st: &mut State, a: u64, b: u64) -> Result<(), i64> {
    for p in pontos_em(st, a, b) {
        let Some(orig) = st.jit.remove(&p) else {
            continue;
        };
        veh::remove_site(p);
        let pagina = p & !(PAGE - 1);
        let fim = align_up(p + orig.len() as u64, PAGE);
        protege_regioes(pagina, fim - pagina, PAGE_READWRITE)?;
        // SAFETY: páginas commitadas e RW logo acima.
        unsafe { crate::mem::slice_mut(p, orig.len()) }.copy_from_slice(&orig);
    }
    Ok(())
}

/// Reescreve `[a, a+len)` (RW) de modo reversível; só instruções que começam antes de `ate`.
fn arma_pontos(st: &mut State, a: u64, len: u64, ate: u64) {
    let novos = rewrite::pontos(a, len as usize, ate);
    let mut lista = Vec::with_capacity(novos.len());
    for (i, orig) in novos {
        veh::remove_site(i.ip());
        st.jit.insert(i.ip(), orig);
        lista.push(i);
    }
    veh::add_sites(lista);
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

fn protecao(addr: u64) -> u32 {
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
/// código antes de ele rodar. `tipo` é o do Windows: 1 escrita, 8 execução. `Some(true)` pede um
/// passo único (a instrução escreve na própria página).
pub fn falta_rwx(addr: u64, tipo: usize, rip: u64) -> Option<bool> {
    const ESCRITA: usize = 1;
    const EXECUCAO: usize = 8;
    if tipo != ESCRITA && tipo != EXECUCAO {
        return None;
    }
    let mut g = lock_de_fora()?;
    let st = g.as_mut()?;
    if !em_rwx(st, addr) {
        return None;
    }
    let pagina = addr & !(PAGE - 1);
    if tipo == ESCRITA {
        if protecao(pagina) != PAGE_EXECUTE_READ {
            return Some(false);
        }
        restaura_pontos(st, pagina, pagina + PAGE).ok()?;
        let propria = rip & !(PAGE - 1) == pagina;
        let p = if propria {
            PASSO.set(pagina);
            PAGE_EXECUTE_READWRITE
        } else {
            PAGE_READWRITE
        };
        protege_regioes(pagina, PAGE, p).ok()?;
        return Some(propria);
    }
    if protecao(pagina) == PAGE_EXECUTE_READ {
        return Some(false);
    }
    // Instrução que atravessa para a página seguinte.
    let seguinte = em_rwx(st, pagina + PAGE);
    let fim = pagina + PAGE + if seguinte { 15 } else { 0 };
    restaura_pontos(st, pagina, fim).ok()?;
    let antes = seguinte.then(|| protecao(pagina + PAGE));
    protege_regioes(pagina, fim - pagina, PAGE_READWRITE).ok()?;
    // `rip` é começo certo de instrução; antes dele a decodificação parte do início da página.
    if rip > pagina && rip < pagina + PAGE {
        arma_pontos(st, rip, fim - rip, pagina + PAGE);
        arma_pontos(st, pagina, rip - pagina, rip);
    } else {
        arma_pontos(st, pagina, fim - pagina, pagina + PAGE);
    }
    if let Some(p) = antes {
        protege_regioes(pagina + PAGE, PAGE, p).ok()?;
    }
    protege_regioes(pagina, PAGE, PAGE_EXECUTE_READ).ok()?;
    Some(false)
}

/// Um int3 sem ponto registrado em `rip`: em memória RWX, ele ainda é do programa? `true` manda
/// repetir. Com a trava presa, nenhuma reescrita está pela metade.
pub fn ponto_mudou(rip: u64, registrado: impl FnOnce() -> bool) -> bool {
    let Some(g) = lock_de_fora() else {
        return false;
    };
    let Some(st) = g.as_ref() else { return false };
    // SAFETY: o int3 acabou de ser executado ali; a região continua mapeada enquanto é RWX.
    em_rwx(st, rip) && (unsafe { crate::mem::slice(rip, 1) }[0] != 0xCC || registrado())
}

/// Fim do passo único de `falta_rwx`.
pub fn passo_rwx() -> bool {
    let pagina = PASSO.replace(0);
    if pagina != 0 && protege_regioes(pagina, PAGE, PAGE_READWRITE).is_err() {
        eprintln!("[loader] nao consegui proteger a pagina 0x{pagina:x}");
    }
    pagina != 0
}

/// Monta as views que faltam nos mapeamentos de arquivo que cruzam [a, b) e refaz as que não
/// mostram mais o arquivo.
fn atualiza(st: &mut State, a: u64, b: u64) -> Result<(), i64> {
    let mut salvas = Salvas::new();
    for s in views_em(st, a, b) {
        if !st.views[&s].vale() {
            salvas.append(&mut desfaz_view(st, s)?.1);
        }
    }
    for k in vmas_em(st, a, b) {
        let r = &st.vmas[&k];
        let Obj::Arquivo(m) = &r.obj else { continue };
        let (m, fim) = (m.clone(), r.end);
        let cobertas: Vec<(u64, u64)> = views_em(st, k, fim)
            .into_iter()
            .map(|s| (s, s + st.views[&s].len))
            .collect();
        for (i, f) in menos(k, fim, &cobertas) {
            let mut x = i;
            while x < f {
                let off = m.off + (x - k);
                let Some(t) = m.origem.trecho(off, f - x)? else {
                    break;
                };
                let n = t.len;
                let v = View {
                    len: n,
                    visivel: t.visivel,
                    origem: Arc::clone(&m.origem),
                    off,
                    sec: t.sec,
                    sec_off: t.sec_off,
                    privado: !m.shared,
                };
                monta_view(st, x, v, &salvas)?;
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
    let base = section::reserva_placeholder(None, ARENA_SIZE)
        .map_err(|e| format!("nao consegui reservar a arena (errno {e})"))?;
    let mut st = State {
        heap_base: base,
        brk: base,
        heap_committed: base,
        vmas: BTreeMap::new(),
        views: BTreeMap::new(),
        livres: BTreeMap::from([(base, base + ARENA_SIZE)]),
        geridas: vec![(base, base + ARENA_SIZE)],
        sujas: BTreeSet::new(),
        jit: BTreeMap::new(),
    };
    aloca_anon(&mut st, base, HEAP_RESERVE)
        .map_err(|e| format!("nao consegui reservar o heap (errno {e})"))?;
    *g = Some(st);
    trace!("arena em 0x{base:x}");
    Ok(())
}

/// execve: desfaz todos os mapeamentos do programa e deixa um heap novo.
pub fn reset() -> Result<(), String> {
    estado(|st| {
        for (a, b) in st.geridas.clone() {
            remove(st, a, b).map_err(|e| format!("nao consegui limpar a memoria (errno {e})"))?;
        }
        st.vmas.clear();
        st.sujas.clear();
        let base = st.heap_base;
        aloca_anon(st, base, HEAP_RESERVE)
            .map_err(|e| format!("nao consegui reservar o heap (errno {e})"))?;
        st.brk = base;
        st.heap_committed = base;
        Ok(())
    })
}

/// Reserva `len` bytes de endereço (ainda sem commit) na arena, a partir de `perto` quando der.
pub fn reserve_perto(len: u64, perto: u64) -> Result<u64, String> {
    let len = align_up(len, PAGE);
    // Reescrita feita com a trava presa (mremap, madvise): sem bloco novo, fica o int3.
    if COM_A_TRAVA.get() {
        return Err("memoria travada".into());
    }
    estado(|st| {
        let a = acha(st, len, perto, GRAN)
            .or_else(|| acha(st, len, 0, GRAN))
            .ok_or("arena esgotada")?;
        aloca_anon(st, a, len).map_err(|e| format!("reserva falhou (errno {e})"))?;
        Ok(a)
    })
}

/// Reserva `len` bytes de endereço (ainda sem commit) na arena.
pub fn reserve(len: u64) -> Result<u64, String> {
    reserve_perto(len, 0)
}

/// Commit RW de `addr..addr+len`, que deve estar dentro de reservas privadas.
pub fn commit_rw(addr: u64, len: u64) -> Result<(), String> {
    // A faixa pode juntar mais de uma reserva, e o VirtualAlloc não atravessa a emenda.
    section::regioes(addr, len, |a, n, _| {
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
fn protege_regioes(addr: u64, len: u64, prot: u32) -> Result<(), i64> {
    section::regioes(addr, len, |a, n, info| {
        if info.State != MEM_COMMIT {
            return Err(-ENOMEM);
        }
        section::protege(a, n, prot)
    })
}

/// Aplica a proteção final de memória privada já escrita. Código é reescrito antes.
fn finish(addr: u64, len: u64, prot: u64) -> Result<(), i64> {
    // RWX fica RW até a primeira execução (`falta_rwx`).
    if rwx(prot) {
        return protege_regioes(addr, len, PAGE_READWRITE);
    }
    if prot & PROT_EXEC != 0 {
        veh::add_sites(rewrite::rewrite_range(addr, len as usize));
    }
    protege_regioes(addr, len, win_anon(prot))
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
    let (mut mapa, mut copia) = (None, None);
    if anon && shared && prot & PROT_EXEC == 0 {
        let node = RamNode::new();
        if let Err(e) = node.set_len(len) {
            return e;
        }
        mapa = Some(Mapa {
            origem: Arc::new(Origem::Ram(node)),
            off: 0,
            shared: true,
            grava: true,
        });
    } else if !anon {
        let fonte = match files::fonte(fd) {
            Ok(f) => f,
            Err(e) => return e,
        };
        if prot & PROT_EXEC != 0 || matches!(fonte, Fonte::Gerado(_)) {
            copia = Some(Copia {
                fonte: Arc::new(fonte),
                off,
                compartilhada: shared,
            });
        } else {
            match mapa_de(fd, off, shared, prot & PROT_WRITE != 0) {
                Ok(m) => mapa = Some(m),
                Err(e) => return e,
            }
        }
    }

    // Mapeamento servido por views de seção: nada de commit nem de cópia depois.
    let por_view = mapa.is_some();
    let alvo = estado(|st| -> Result<u64, i64> {
        let alvo = if fixed {
            let fim = addr.checked_add(len).ok_or(-ENOMEM)?;
            garante_gerida(st, addr, fim)?;
            if flags & MAP_FIXED_NOREPLACE != 0 && !esta_livre(st, addr, len) {
                return Err(-EEXIST);
            }
            remove(st, addr, fim)?;
            addr
        } else {
            let dica = addr & !(PAGE - 1);
            if dica != 0 && esta_livre(st, dica, len) {
                dica
            } else {
                acha(st, len, 0, PAGE).ok_or(-ENOMEM)?
            }
        };
        match mapa {
            Some(m) => {
                ocupa(st, alvo, alvo + len);
                registra(st, alvo, len, prot, "[file]", Obj::Arquivo(m));
                atualiza(st, alvo, alvo + len)?;
            }
            None => aloca_anon(st, alvo, len)?,
        }
        Ok(alvo)
    });
    let alvo = match alvo {
        Ok(a) => a,
        Err(e) => return e,
    };
    if por_view {
        return alvo as i64;
    }
    if commit_rw(alvo, len).is_err() {
        return -ENOMEM;
    }
    if let Some(c) = &copia {
        // SAFETY: região commitada em RW logo acima, sem alias.
        let dst = unsafe { crate::mem::slice_mut(alvo, len as usize) };
        if let Err(e) = c.fonte.le(c.off, dst) {
            return e;
        }
    }
    if let Err(e) = finish(alvo, len, prot) {
        return e;
    }
    let name = if anon { "[anon]" } else { "[file]" };
    estado(|st| registra(st, alvo, len, prot, name, Obj::Anon(copia)));
    alvo as i64
}

/// Descrição do mapeamento do arquivo aberto em `fd`.
fn mapa_de(fd: u64, off: u64, shared: bool, writable: bool) -> Result<Mapa, i64> {
    // No compartilhado importa se o descritor permite escrever, para um `mprotect` posterior.
    let (src, grava) = match files::map_source(fd, shared, true) {
        Ok(s) => (s, true),
        Err(e) if e == -EACCES && !(shared && writable) => {
            (files::map_source(fd, shared, false)?, false)
        }
        Err(e) => return Err(e),
    };
    let mut grava = grava;
    let origem = match src {
        MapSrc::File(f) => {
            crate::vizinhos::anuncia();
            Origem::Disco {
                f,
                sec: Mutex::new(None),
                prot: section::file_prot(shared, grava),
            }
        }
        MapSrc::Ram(node) => {
            // Selo de escrita: não há mapeamento compartilhado que possa escrever.
            if shared && node.selado_para_escrita() {
                if writable {
                    return Err(-EPERM);
                }
                grava = false;
            }
            Origem::Ram(node)
        }
    };
    Ok(Mapa {
        origem: Arc::new(origem),
        off,
        shared,
        grava,
    })
}

/// `shmdt`: desfaz o mapeamento de memória compartilhada que começa em `addr`.
pub fn desmapeia_shm(addr: u64) -> i64 {
    estado(|st| {
        let fim = match st.vmas.get(&addr) {
            Some(v) if v.name == "[shm]" => v.end,
            _ => return -EINVAL,
        };
        remove(st, addr, fim).map_or_else(|e| e, |()| 0)
    })
}

/// Mapeia `len` bytes de um arquivo em RAM, compartilhado, onde a dica diz (se estiver livre) ou
/// onde houver lugar. É o `shmat`.
pub fn mapeia_ram(node: &Arc<RamNode>, len: u64, prot: u64, dica: u64) -> Result<u64, i64> {
    let len = align_up(len.max(1), PAGE);
    let mapa = Mapa {
        origem: Arc::new(Origem::Ram(Arc::clone(node))),
        off: 0,
        shared: true,
        grava: prot & PROT_WRITE != 0,
    };
    estado(|st| {
        let a = if dica != 0 {
            if !dica.is_multiple_of(PAGE) || !esta_livre(st, dica, len) {
                return Err(-EINVAL);
            }
            dica
        } else {
            acha(st, len, 0, PAGE).ok_or(-ENOMEM)?
        };
        ocupa(st, a, a + len);
        registra(st, a, len, prot, "[shm]", Obj::Arquivo(mapa));
        atualiza(st, a, a + len)?;
        Ok(a)
    })
}

/// Mapeamento compartilhado de um arquivo em RAM, para os testes dele.
#[cfg(test)]
pub fn mapeia_no(node: &Arc<RamNode>, off: u64, len: u64) -> u64 {
    init().expect("arena");
    let len = align_up(len, PAGE);
    let mapa = Mapa {
        origem: Arc::new(Origem::Ram(Arc::clone(node))),
        off,
        shared: true,
        grava: true,
    };
    estado(|st| {
        let a = acha(st, len, 0, PAGE).expect("arena esgotada");
        ocupa(st, a, a + len);
        let prot = PROT_READ | PROT_WRITE;
        registra(st, a, len, prot, "[file]", Obj::Arquivo(mapa));
        atualiza(st, a, a + len).expect("view");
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
    estado(|st| remove(st, addr, end)).map_or_else(|e| e, |()| 0)
}

/// mremap: encolhe, cresce no lugar quando há espaço e, com `MREMAP_MAYMOVE`, move
/// (`MREMAP_FIXED`: para `destino`).
pub fn mremap(old: u64, old_len: u64, new_len: u64, flags: u64, destino: u64) -> i64 {
    let mut old_len = align_up(old_len, PAGE);
    let new_len = align_up(new_len, PAGE);
    let fixo = flags & MREMAP_FIXED != 0;
    if !old.is_multiple_of(PAGE)
        || old_len == 0
        || new_len == 0
        || flags & !(MREMAP_MAYMOVE | MREMAP_FIXED) != 0
    {
        return -EINVAL;
    }
    if fixo
        && (flags & MREMAP_MAYMOVE == 0
            || !destino.is_multiple_of(PAGE)
            || (destino < old + old_len && old < destino + new_len))
    {
        return -EINVAL;
    }
    if new_len == old_len && !fixo {
        return old as i64;
    }
    if new_len < old_len {
        match munmap(old + new_len, old_len - new_len) {
            0 if !fixo => return old as i64,
            0 => old_len = new_len,
            e => return e,
        }
    }
    let r = estado(|st| -> Result<u64, i64> {
        let fim = old.checked_add(old_len).ok_or(-EINVAL)?;
        // As conferências vêm antes de mexer em qualquer coisa.
        st.vmas
            .range(..=old)
            .next_back()
            .filter(|(_, v)| v.end >= fim)
            .ok_or(-EFAULT)?;
        let extra = new_len - old_len;
        let aqui = !fixo && esta_livre(st, fim, extra);
        if !aqui && flags & MREMAP_MAYMOVE == 0 {
            return Err(-ENOMEM);
        }
        if fixo {
            garante_gerida(st, destino, destino + new_len)?;
            remove(st, destino, destino + new_len)?;
        }
        divide_view(st, old)?;
        divide_view(st, fim)?;
        divide_vma(st, old);
        divide_vma(st, fim);
        let v = st.vmas.get(&old).cloned().ok_or(-EFAULT)?;
        let novo = if aqui {
            old
        } else if fixo {
            destino
        } else {
            acha(st, new_len, 0, PAGE).ok_or(-ENOMEM)?
        };
        match &v.obj {
            Obj::Arquivo(m) => {
                let salvas = if aqui {
                    Salvas::new()
                } else {
                    let s = salva(st, old, fim)?;
                    remove(st, old, fim)?;
                    s
                };
                ocupa(st, novo, novo + new_len);
                registra(st, novo, new_len, v.prot, &v.name, Obj::Arquivo(m.clone()));
                atualiza(st, novo, novo + new_len)?;
                for (p, dados) in salvas {
                    repoe(st, novo + (p - old), &dados)?;
                }
                protege_views(st, novo, novo + new_len)?;
            }
            Obj::Anon(c) => {
                let (ini, n) = if aqui { (fim, extra) } else { (novo, new_len) };
                aloca_anon(st, ini, n)?;
                commit_rw(ini, n).map_err(|_| -ENOMEM)?;
                if !aqui {
                    protege_regioes(old, old_len, PAGE_READONLY)?;
                    // SAFETY: [old, fim) é legível e o destino é recém-commitado.
                    unsafe {
                        let src = crate::mem::slice(old, old_len as usize);
                        crate::mem::slice_mut(novo, old_len as usize).copy_from_slice(src);
                    }
                }
                // Mapeamento de arquivo que cresce mostra mais do arquivo, não zeros.
                if let Some(c) = c {
                    // SAFETY: parte recém-commitada, ainda sem uso.
                    let dst = unsafe { crate::mem::slice_mut(novo + old_len, extra as usize) };
                    c.fonte.le(c.off + old_len, dst)?;
                }
                if !aqui {
                    remove(st, old, fim)?;
                }
                finish(ini, n, v.prot)?;
                registra(st, novo, new_len, v.prot, &v.name, v.obj.clone());
            }
        }
        Ok(novo)
    });
    r.map_or_else(|e| e, |a| a as i64)
}

/// msync: escreve no arquivo o intervalo das views compartilhadas do disco.
pub fn msync(addr: u64, len: u64) -> i64 {
    let end = addr.saturating_add(align_up(len, PAGE));
    estado(|st| grava(st, addr, end)).map_or_else(|e| e, |()| 0)
}

fn grava(st: &State, a: u64, b: u64) -> Result<(), i64> {
    for s in views_em(st, a, b) {
        let v = &st.views[&s];
        if !v.privado && matches!(*v.origem, Origem::Disco { .. }) {
            let (x, y) = (a.max(s), b.min(s + v.len));
            // Página sem acesso não dá para gravar daqui; o Windows a escreve por conta própria.
            section::regioes(x, y - x, |r, n, info| {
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
        && let Err(e) = grava(st, 0, u64::MAX >> 1)
    {
        eprintln!("[loader] flush das views na saida falhou (errno {e})");
    }
}

/// Troca um mapeamento de arquivo em [a, b) por memória privada com o mesmo conteúdo.
fn materializa(st: &mut State, a: u64, b: u64) -> Result<(), i64> {
    let Some(v) = st.vmas.get(&a) else {
        return Ok(());
    };
    let Obj::Arquivo(m) = v.obj.clone() else {
        return Ok(());
    };
    let (name, prot) = (v.name.clone(), v.prot);
    let mut dados = vec![0u8; (b - a) as usize];
    for s in views_em(st, a, b) {
        let (x, y) = (a.max(s), b.min(s + st.views[&s].len));
        section::protege(x, y - x, PAGE_READONLY)?;
        // SAFETY: trecho de view, agora legível.
        let src = unsafe { crate::mem::slice(x, (y - x) as usize) };
        dados[(x - a) as usize..(y - a) as usize].copy_from_slice(src);
    }
    let fonte = match &*m.origem {
        Origem::Disco { f, .. } => Fonte::Disco(f.try_clone().map_err(|_| -ENOMEM)?),
        Origem::Ram(node) => Fonte::Ram(Arc::clone(node)),
    };
    remove(st, a, b)?;
    aloca_anon(st, a, b - a)?;
    commit_rw(a, b - a).map_err(|_| -ENOMEM)?;
    // SAFETY: recém-commitada em RW.
    unsafe { crate::mem::slice_mut(a, (b - a) as usize) }.copy_from_slice(&dados);
    let copia = Copia {
        fonte: Arc::new(fonte),
        off: m.off,
        compartilhada: m.shared,
    };
    registra(st, a, b - a, prot, &name, Obj::Anon(Some(copia)));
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
    estado(|st| -> Result<(), i64> {
        let mut coberto = 0;
        for k in vmas_em(st, addr, end) {
            let v = &st.vmas[&k];
            coberto += v.end.min(end) - addr.max(k);
            let so_leitura = match &v.obj {
                Obj::Arquivo(m) => m.shared && !m.grava,
                Obj::Anon(c) => c.as_ref().is_some_and(|c| c.compartilhada),
            };
            if so_leitura && prot & PROT_WRITE != 0 {
                return Err(-EACCES);
            }
        }
        if coberto < len {
            // Memória do loader fora do registro (imagem ET_EXEC).
            return protege_regioes(addr, len, win_anon(prot));
        }
        restaura_pontos(st, addr, end)?;
        anota_sujas(st, addr, end);
        divide_vma(st, addr);
        divide_vma(st, end);
        for k in vmas_em(st, addr, end) {
            let fim = st.vmas[&k].end;
            if prot & PROT_EXEC != 0 && matches!(st.vmas[&k].obj, Obj::Arquivo(_)) {
                divide_view(st, k)?;
                divide_view(st, fim)?;
                materializa(st, k, fim)?;
            }
            let v = st.vmas.get_mut(&k).expect("regiao registrada");
            v.prot = prot;
            if matches!(v.obj, Obj::Arquivo(_)) {
                protege_views(st, k, fim)?;
            } else if rwx(prot) {
                protege_regioes(k, fim - k, PAGE_READWRITE)?;
            } else if prot & PROT_EXEC != 0 {
                // Volta a RW para poder reescrever o código; pode voltar a ser escrito depois.
                protege_regioes(k, fim - k, PAGE_READWRITE)?;
                arma_pontos(st, k, fim - k, fim);
                protege_regioes(k, fim - k, win_anon(prot))?;
            } else {
                finish(k, fim - k, prot)?;
            }
        }
        junta_vmas(st, addr, end);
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
    let mut furos = Vec::new();
    let r = estado(|st| -> Result<(), i64> {
        let trechos: Vec<(u64, u64, Obj)> = vmas_em(st, addr, end)
            .into_iter()
            .map(|k| {
                let v = &st.vmas[&k];
                let a = addr.max(k);
                (a, v.end.min(end), v.obj.adiante(a - k))
            })
            .collect();
        if trechos.iter().map(|t| t.1 - t.0).sum::<u64>() < len {
            return Err(-ENOMEM);
        }
        if advice == MADV_DONTNEED {
            restaura_pontos(st, addr, end)?;
        }
        for (a, b, obj) in trechos {
            match (advice, &obj) {
                (MADV_DONTNEED, Obj::Anon(Some(c))) => recarrega(a, b - a, c)?,
                (MADV_DONTNEED | MADV_FREE, Obj::Anon(None)) => {
                    devolve(a, b - a, advice == MADV_FREE)?
                }
                (MADV_FREE, _) => return Err(-EINVAL),
                (MADV_DONTNEED, Obj::Arquivo(m)) if !m.shared => {
                    divide_view(st, a)?;
                    divide_view(st, b)?;
                    for s in views_em(st, a, b) {
                        desfaz_view(st, s)?;
                    }
                    atualiza(st, a, b)?;
                }
                (MADV_REMOVE, Obj::Arquivo(m)) if m.shared => {
                    furos.push((Arc::clone(&m.origem), m.off, b - a))
                }
                (MADV_REMOVE, Obj::Arquivo(_) | Obj::Anon(Some(_))) => return Err(-EACCES),
                (MADV_REMOVE, Obj::Anon(None)) => return Err(-EINVAL),
                _ => {}
            }
        }
        Ok(())
    });
    if let Err(e) = r {
        return e;
    }
    for (origem, off, n) in furos {
        let r = match &*origem {
            Origem::Ram(node) => node.fura(off, n),
            Origem::Disco { f, prot, .. } if *prot == PAGE_READWRITE => {
                files::fura_mapeado(f, off, n)
            }
            Origem::Disco { .. } => Err(-EOPNOTSUPP),
        };
        if let Err(e) = r {
            return e;
        }
        acompanha();
    }
    0
}

/// Descarta o que foi escrito na cópia privada e lê o arquivo de novo, mantendo a proteção.
fn recarrega(addr: u64, len: u64, c: &Copia) -> Result<(), i64> {
    section::regioes(addr, len, |a, n, info| {
        if info.State != MEM_COMMIT {
            return Ok(());
        }
        section::protege(a, n, PAGE_READWRITE)?;
        // SAFETY: região commitada em RW, sem alias.
        let dst = unsafe { std::slice::from_raw_parts_mut(a as *mut u8, n as usize) };
        dst.fill(0);
        c.fonte.le(c.off + (a - addr), dst)?;
        // Código volta com as instruções originais: reescreve antes de proteger.
        if info.Protect == PAGE_EXECUTE_READ {
            veh::add_sites(rewrite::rewrite_range(a, n as usize));
        }
        section::protege(a, n, info.Protect)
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
    estado(|st| {
        if addr == 0 || addr < st.heap_base || addr > st.heap_base + HEAP_RESERVE {
            return st.brk as i64;
        }
        let want = align_up(addr, PAGE);
        if want > st.heap_committed {
            let (de, n) = (st.heap_committed, want - st.heap_committed);
            if commit_rw(de, n).is_err() {
                return st.brk as i64;
            }
            st.heap_committed = want;
            registra(st, de, n, PROT_READ | PROT_WRITE, "[heap]", Obj::Anon(None));
        }
        st.brk = addr;
        addr as i64
    })
}

/// Registra um mapeamento para /proc/self/maps (imagem e pilha, montadas pelo loader).
pub fn record(addr: u64, len: u64, perms: u64, name: &str) {
    estado(|st| registra(st, addr, len, perms, name, Obj::Anon(None)));
}

/// Há view na página `p`?
fn tem_view(st: &State, p: u64) -> bool {
    st.views
        .range(..=p)
        .next_back()
        .is_some_and(|(s, v)| s + v.len > p)
}

/// Falha de acesso em `addr`: se é um mapeamento de arquivo que passou a alcançar a página
/// (o arquivo cresceu), monta a view. `true` = repetir o acesso.
pub fn falta(addr: u64) -> bool {
    // A falha pode vir do próprio loader com a trava presa: aí não há o que fazer aqui.
    let Some(mut g) = lock_de_fora() else {
        return false;
    };
    let Some(st) = g.as_mut() else { return false };
    let pagina = addr & !(PAGE - 1);
    // Com view montada a falha é de proteção, e é do programa. A não ser que a view tenha saído e
    // voltado entre a falha e agora (outro corte): em arquivo, o acesso é repetido uma vez a cada
    // vez que as views saíram.
    if tem_view(st, pagina) {
        let em_arquivo = st
            .vmas
            .range(..=pagina)
            .next_back()
            .is_some_and(|(_, v)| v.end > pagina && matches!(v.obj, Obj::Arquivo(_)));
        let agora = (addr, DESMONTES.load(SeqCst));
        return em_arquivo && REPETIDO.replace(agora) != agora;
    }
    // Endereço no fim do espaço: nada o cobre.
    let Some(fim) = pagina.checked_add(PAGE) else {
        return false;
    };
    atualiza(st, pagina, fim).is_ok() && tem_view(st, pagina)
}

/// `addr` está num mapeamento de arquivo, numa página depois do fim dele? (SIGBUS)
pub fn alem_do_fim(addr: u64) -> bool {
    let Some(g) = lock_de_fora() else {
        return false;
    };
    let Some(st) = g.as_ref() else { return false };
    let pagina = addr & !(PAGE - 1);
    let em_arquivo = st
        .vmas
        .range(..=pagina)
        .next_back()
        .is_some_and(|(_, v)| v.end > pagina && matches!(v.obj, Obj::Arquivo(_)));
    em_arquivo && !tem_view(st, pagina)
}

/// Há algo do convidado mapeado em `addr`? (distingue as duas falhas de SIGSEGV)
pub fn mapeado(addr: u64) -> bool {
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

/// Antes de entregar um buffer do convidado ao Windows: o kernel não passa pela `falta`.
pub fn toca(addr: u64, len: usize) {
    let Some(mut g) = lock_de_fora() else { return };
    let Some(st) = g.as_mut() else { return };
    if len == 0 || st.vmas.is_empty() {
        return;
    }
    let (a, b) = (addr & !(PAGE - 1), addr.saturating_add(len as u64));
    // O kernel não passa por `falta_rwx`: a página volta a ser gravável antes.
    for p in (a..b).step_by(PAGE as usize) {
        if em_rwx(st, p) && protecao(p) == PAGE_EXECUTE_READ {
            let ok = restaura_pontos(st, p, p + PAGE)
                .and_then(|()| protege_regioes(p, PAGE, PAGE_READWRITE));
            if ok.is_err() {
                eprintln!("[loader] nao consegui liberar a pagina 0x{p:x}");
            }
        }
    }
    let falta_view = vmas_em(st, a, b).into_iter().any(|k| {
        let v = &st.vmas[&k];
        let (x, y) = (a.max(k), b.min(v.end));
        matches!(v.obj, Obj::Arquivo(_))
            && (x & !(PAGE - 1)..y)
                .step_by(PAGE as usize)
                .any(|p| !tem_view(st, p))
    });
    if falta_view && let Err(e) = atualiza(st, a, align_up(b, PAGE)) {
        eprintln!("[loader] nao consegui montar o mapeamento em 0x{addr:x} (errno {e})");
    }
}

/// Depois de uma syscall que pode ter encolhido um arquivo: as views passam a mostrar o que há.
pub fn acompanha() {
    let mut g = lock();
    let Some(st) = g.as_mut() else { return };
    if let Err(e) = atualiza(st, 0, u64::MAX >> 1) {
        eprintln!("[loader] nao consegui ajustar os mapeamentos aos arquivos (errno {e})");
    }
}

/// Tira todas as views de arquivos do disco; devolve as páginas privadas delas.
fn solta_disco(st: &mut State) -> Result<Salvas, i64> {
    let mut salvas = Salvas::new();
    for s in st.views.keys().copied().collect::<Vec<_>>() {
        if matches!(*st.views[&s].origem, Origem::Disco { .. }) {
            salvas.append(&mut desfaz_view(st, s)?.1);
        }
    }
    // A seção guardada para o próximo trecho também prende o arquivo.
    for v in st.vmas.values() {
        if let Obj::Arquivo(m) = &v.obj
            && let Origem::Disco { sec, .. } = &*m.origem
        {
            sec.lock().expect("mutex de secao envenenado").take();
        }
    }
    DESMONTES.fetch_add(1, SeqCst);
    Ok(salvas)
}

/// Monta de novo o que `solta_disco` tirou, com o tamanho que cada arquivo tiver agora.
fn repoe_disco(st: &mut State, salvas: Salvas) -> Result<(), i64> {
    atualiza(st, 0, u64::MAX >> 1)?;
    for (p, dados) in salvas {
        repoe(st, p, &dados)?;
    }
    Ok(())
}

/// Roda `f` sem nenhuma view de arquivo do disco neste processo (outro processo vai cortar um).
/// Quem tocar um mapeamento enquanto isso espera na falta.
pub fn empresta(f: impl FnOnce()) {
    let mut g = lock();
    let Some(st) = g.as_mut() else { return f() };
    let salvas = solta_disco(st);
    f();
    if let Err(e) = salvas.and_then(|s| repoe_disco(st, s)) {
        eprintln!("[loader] nao consegui repor os mapeamentos (errno {e})");
    }
}

fn mapeado_alhures(e: &io::Error) -> bool {
    e.raw_os_error() == Some(ERROR_USER_MAPPED_FILE as i32)
}

/// O Windows recusa cortar ou furar um arquivo com view mapeada, e o Linux permite: tira as views
/// do disco (as deste processo e, se preciso, as dos outros), repete a operação e as repõe com o
/// tamanho que o arquivo passou a ter.
pub fn com_disco_solto<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    match op() {
        Err(e) if mapeado_alhures(&e) => {}
        r => return r,
    }
    let vez = crate::vizinhos::vez();
    let mut g = lock();
    let falhou = |_| io::Error::from(io::ErrorKind::Other);
    let salvas = match g.as_mut() {
        Some(st) => solta_disco(st).map_err(falhou)?,
        None => Salvas::new(),
    };
    let mut r = op();
    if matches!(&r, Err(e) if mapeado_alhures(e)) {
        let _soltos = vez.pede();
        r = op();
    }
    if let Some(st) = g.as_mut() {
        repoe_disco(st, salvas).map_err(falhou)?;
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
        let (tipo, off) = match &r.obj {
            Obj::Arquivo(m) => (if m.shared { 's' } else { 'p' }, m.off),
            Obj::Anon(c) => ('p', c.as_ref().map_or(0, |c| c.off)),
        };
        out.push_str(&format!(
            "{:08x}-{:08x} {}{}{}{tipo} {off:08x} 00:00 0          {}\n",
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
    pub(crate) static TRAVA: Mutex<()> = Mutex::new(());

    /// Prepara um diretório raiz próprio e a arena; apaga o diretório no fim.
    struct Raiz(std::path::PathBuf, #[allow(dead_code)] MutexGuard<'static, ()>);

    impl Raiz {
        fn new(nome: &str) -> Raiz {
            let t = TRAVA.lock().unwrap_or_else(|e| e.into_inner());
            let dir = std::env::temp_dir().join(format!("elfo-{nome}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            files::init(dir.clone(), &["/tmp".to_string()]);
            init().unwrap();
            Raiz(dir, t)
        }
    }

    impl Drop for Raiz {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    fn cria(caminho: &str, conteudo: &[u8]) -> u64 {
        let fd = files::open(caminho, O_RDWR | O_CREAT | O_TRUNC);
        assert!(fd >= 0, "{caminho}: open devolveu {fd}");
        let n = files::write(fd as u64, conteudo);
        assert_eq!(n, conteudo.len() as i64, "{caminho}");
        fd as u64
    }

    fn mapeia(addr: u64, len: u64, prot: u64, flags: u64, fd: u64, off: u64) -> u64 {
        let a = mmap(addr, len, prot, flags, fd, off);
        assert!(a > 0, "mmap devolveu {a}");
        a as u64
    }

    fn byte(x: u64) -> u8 {
        toca(x, 1);
        // SAFETY: página que o teste sabe estar mapeada e legível.
        unsafe { *(x as *const u8) }
    }

    fn poe(x: u64, v: u8) {
        toca(x, 1);
        // SAFETY: página que o teste sabe estar mapeada em RW.
        unsafe { *(x as *mut u8) = v }
    }

    /// Proteção Win32 da página, ou 0 se não há memória nela (o acesso falha).
    fn protecao(a: u64) -> u32 {
        let mut p = 0;
        section::regioes(a, PAGE, |_, _, info| {
            if info.State == MEM_COMMIT {
                p = info.Protect;
            }
            Ok(())
        })
        .unwrap();
        p
    }

    fn acessivel(a: u64) -> bool {
        toca(a, 1);
        !matches!(protecao(a), 0 | PAGE_NOACCESS)
    }

    fn livre(a: u64, len: u64) -> bool {
        estado(|st| esta_livre(st, a, len))
    }

    #[test]
    fn mapeamento_privado_e_copia_na_escrita() {
        let raiz = Raiz::new("mmp");
        let mut conteudo = vec![0u8; PAGE as usize];
        conteudo[..4].copy_from_slice(b"ABCD");
        for caminho in ["/priv.bin", "/tmp/priv.bin"] {
            let fd = cria(caminho, &conteudo);
            let a = mapeia(0, PAGE, RW, MAP_PRIVATE, fd, 0);
            let s = mapeia(0, PAGE, RW, MAP_SHARED, fd, 0);
            // Enquanto não escreve, o privado vê o que os outros gravam.
            poe(s + 1, b'x');
            assert_eq!((byte(a), byte(a + 1)), (b'A', b'x'), "{caminho}");
            poe(a, b'Z');
            assert_eq!((byte(a), byte(s)), (b'Z', b'A'), "{caminho}");
            assert_eq!(msync(a, PAGE), 0);
            let mut lido = [0u8];
            assert_eq!(files::pread(fd, 0, &mut lido), Ok(1));
            assert_eq!(lido[0], b'A');
            assert_eq!((munmap(a, PAGE), munmap(s, PAGE)), (0, 0));
            files::close(fd);
        }
        assert_eq!(&std::fs::read(raiz.0.join("priv.bin")).unwrap()[..2], b"Ax");
    }

    #[test]
    fn mapeamento_compartilhado_do_disco_e_do_temp_fs_por_secao() {
        let raiz = Raiz::new("mm");
        let zeros = vec![0u8; PAGE as usize];
        let fd = cria("/dado.bin", &zeros);
        let addr = mapeia(0, PAGE, RW, MAP_SHARED, fd, 0);
        poe(addr, 0xAB);
        assert_eq!(msync(addr, PAGE), 0);
        assert_eq!(std::fs::read(raiz.0.join("dado.bin")).unwrap()[0], 0xAB);
        assert_eq!(munmap(addr, PAGE), 0);
        files::close(fd);

        let fd = cria("/tmp/x.bin", &zeros);
        let addr = mapeia(0, PAGE, RW, MAP_SHARED, fd, 0);
        poe(addr, 0xCD);
        // Cresce o arquivo com o mapeamento ativo.
        let setes = [7u8; PAGE as usize];
        assert_eq!(files::pwrite(fd, 5 * PAGE, &setes), Ok(PAGE as usize));
        assert_eq!(byte(addr), 0xCD, "view perdeu o conteudo ao crescer");
        let mut buf = [0u8; 1];
        assert_eq!(files::pread(fd, 0, &mut buf), Ok(1));
        assert_eq!(buf[0], 0xCD);
        assert_eq!(munmap(addr, PAGE), 0);
        files::close(fd);
    }

    #[test]
    fn munmap_parcial_e_exato_em_paginas() {
        let raiz = Raiz::new("mmu");
        let conteudo = vec![9u8; (256 << 10) + 100];
        let tam = conteudo.len() as u64;
        for caminho in ["/grande.bin", "/tmp/grande.bin"] {
            for flags in [MAP_SHARED, MAP_PRIVATE] {
                let fd = cria(caminho, &conteudo);
                let a = mapeia(0, tam, RW, flags, fd, 0);
                // Escrita privada antes do corte: sobrevive ao remapeamento das sobras.
                poe(a + 8, 1);
                poe(a + 5 * PAGE, 2);
                assert_eq!(munmap(a + PAGE, 3 * PAGE), 0);
                assert!(livre(a + PAGE, 3 * PAGE), "{caminho}");
                assert_eq!(protecao(a + PAGE), 0);
                assert_eq!((byte(a + 8), byte(a + 4 * PAGE)), (1, 9), "{caminho}");
                assert_eq!(byte(a + 5 * PAGE), 2, "{caminho} flags={flags}");
                poe(a + (200 << 10), 3);
                assert_eq!(byte(a + (200 << 10)), 3);
                assert_eq!(munmap(a, tam), 0);
                assert!(livre(a, tam.next_multiple_of(PAGE)));
                files::close(fd);
            }
        }
        assert_eq!(
            std::fs::read(raiz.0.join("grande.bin")).unwrap()[200 << 10],
            9,
            "a ultima abertura (privada) recriou o arquivo"
        );
    }

    #[test]
    fn dontneed_em_copia_privada_rele_o_arquivo() {
        const MADV_NORMAL: u64 = 0;
        let _raiz = Raiz::new("mmd");
        let conteudo: Vec<u8> = (0..4 * PAGE).map(|i| (i / PAGE) as u8 + 1).collect();
        for caminho in ["/priv.bin", "/tmp/priv.bin"] {
            let fd = cria(caminho, &conteudo);
            // Duas páginas do arquivo a partir da segunda.
            let a = mapeia(0, 2 * PAGE, RW, MAP_PRIVATE, fd, PAGE);
            files::close(fd);
            poe(a, 99);
            poe(a + PAGE, 99);
            assert_eq!(madvise(a, PAGE, MADV_NORMAL), 0);
            assert_eq!(byte(a), 99);
            assert_eq!(madvise(a, PAGE, MADV_FREE), -EINVAL);
            // Só a segunda página, e ela era só de leitura.
            assert_eq!(mprotect(a + PAGE, PAGE, PROT_READ), 0);
            assert_eq!(madvise(a + PAGE, PAGE, MADV_DONTNEED), 0);
            assert_eq!((byte(a), byte(a + PAGE)), (99, 3), "{caminho}");
            assert_eq!(protecao(a + PAGE), PAGE_READONLY);
            // mremap leva a origem junto e o crescimento mostra o resto do arquivo.
            assert_eq!(mprotect(a + PAGE, PAGE, RW), 0);
            let b = mremap(a, 2 * PAGE, 3 * PAGE, 1, 0);
            assert!(b > 0, "mremap devolveu {b}");
            let b = b as u64;
            assert_eq!((byte(b), byte(b + PAGE), byte(b + 2 * PAGE)), (99, 3, 4));
            poe(b + 2 * PAGE, 99);
            assert_eq!(madvise(b, 3 * PAGE, MADV_DONTNEED), 0);
            assert_eq!((byte(b), byte(b + PAGE), byte(b + 2 * PAGE)), (2, 3, 4));
            assert_eq!(munmap(b, 3 * PAGE), 0);
        }
    }

    #[test]
    fn mremap_que_muda_de_lugar_leva_as_paginas_privadas() {
        let _raiz = Raiz::new("mmr");
        let fd = cria("/m.bin", &vec![5u8; 3 * PAGE as usize]);
        let a = mapeia(0, 2 * PAGE, RW, MAP_PRIVATE, fd, 0);
        // Ocupa a página seguinte, para não haver como crescer no lugar.
        let anon = MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED;
        mapeia(a + 2 * PAGE, PAGE, RW, anon, 0, 0);
        poe(a + PAGE, 6);
        // Sem MAYMOVE não muda de lugar (é como o musl mede a pilha).
        assert_eq!(mremap(a, 2 * PAGE, 3 * PAGE, 0, 0), -ENOMEM);
        assert_eq!(mremap(a + 64 * PAGE, PAGE, 2 * PAGE, 1, 0), -EFAULT);
        let b = mremap(a, 2 * PAGE, 3 * PAGE, MREMAP_MAYMOVE, 0);
        assert!(b > 0 && b as u64 != a, "mremap devolveu {b}");
        let b = b as u64;
        assert_eq!((byte(b), byte(b + PAGE), byte(b + 2 * PAGE)), (5, 6, 5));
        assert!(livre(a, 2 * PAGE));
        // MREMAP_FIXED leva para o endereço pedido, por cima do que houver.
        let fixo = MREMAP_MAYMOVE | MREMAP_FIXED;
        assert_eq!(mremap(b, 3 * PAGE, 2 * PAGE, fixo, a), a as i64);
        assert_eq!((byte(a), byte(a + PAGE)), (5, 6));
        assert!(livre(b, 3 * PAGE));
        assert_eq!(munmap(a, 3 * PAGE), 0);
        files::close(fd);
    }

    #[test]
    fn view_do_disco_acompanha_o_tamanho_do_arquivo() {
        let raiz = Raiz::new("mmc");
        let host = raiz.0.join("cresce.bin");
        let fd = cria("/cresce.bin", b"");
        // Arquivo vazio mapeado em 1 MB: nada é acessível ainda.
        let a = mapeia(0, 1 << 20, RW, MAP_SHARED, fd, 0);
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
        confere(100);
        poe(a, 7);
        assert_eq!(files::pwrite(fd, 70_000, b"fim"), Ok(3));
        confere(70_003);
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
        assert!(acessivel(a + 150_000));
        assert_eq!(protecao(a + 150_000), PAGE_READONLY);
        assert_eq!(mprotect(a, 1 << 20, RW), 0);
        poe(a + 150_000, 8);
        // Corte com a view ativa (o Windows recusaria sem soltá-la).
        assert_eq!(files::truncate(fd, 5000), 0);
        acompanha();
        confere(5000);
        assert_eq!(std::fs::metadata(&host).unwrap().len(), 5000);
        assert_eq!((byte(a), byte(a + 4999)), (7, 0));
        // PUNCH_HOLE e MADV_REMOVE no arquivo mapeado.
        poe(a + 4097, 9);
        assert_eq!(files::fallocate(fd, 3, 4096, 904), 0);
        acompanha();
        assert_eq!((byte(a), byte(a + 4097)), (7, 0));
        assert_eq!(madvise(a, PAGE, MADV_REMOVE), 0);
        assert_eq!(byte(a), 0);
        // O_TRUNC por outra abertura.
        let outro = files::open("/cresce.bin", O_RDWR | O_TRUNC);
        assert!(outro >= 0, "open com O_TRUNC devolveu {outro}");
        acompanha();
        confere(0);
        assert_eq!(files::pwrite(fd, 0, b"volta"), Ok(5));
        confere(5);
        poe(a, b'V');
        assert_eq!(msync(a, 1 << 20), 0);
        assert_eq!(std::fs::read(&host).unwrap(), b"Volta");
        // Parte desmapeada não volta quando o arquivo cresce.
        assert_eq!(munmap(a + PAGE, PAGE), 0);
        assert_eq!(files::truncate(fd, 1 << 20), 0);
        assert!(!acessivel(a + PAGE) && livre(a + PAGE, PAGE));
        assert!(acessivel(a) && acessivel(a + 2 * PAGE));
        assert_eq!(munmap(a, 1 << 20), 0);
        files::close(fd);
        files::close(outro as u64);
    }

    #[test]
    fn corte_preserva_paginas_privadas_que_continuam_no_arquivo() {
        let _raiz = Raiz::new("mmt");
        for caminho in ["/c.bin", "/tmp/c.bin"] {
            let fd = cria(caminho, &vec![4u8; 4 * PAGE as usize]);
            let a = mapeia(0, 4 * PAGE, RW, MAP_PRIVATE, fd, 0);
            poe(a, 1);
            poe(a + 3 * PAGE, 3);
            assert_eq!(files::truncate(fd, 2 * PAGE), 0);
            acompanha();
            assert_eq!((byte(a), byte(a + PAGE)), (1, 4), "{caminho}");
            assert!(!acessivel(a + 2 * PAGE));
            assert_eq!(files::truncate(fd, 4 * PAGE), 0);
            acompanha();
            // O que passou do fim foi descartado, como no Linux.
            assert_eq!((byte(a), byte(a + 3 * PAGE)), (1, 0), "{caminho}");
            assert_eq!(munmap(a, 4 * PAGE), 0);
            files::close(fd);
        }
    }

    #[test]
    fn map_fixed_em_qualquer_pagina() {
        let _raiz = Raiz::new("mmf");
        let anon = MAP_FIXED | MAP_ANONYMOUS | MAP_PRIVATE;
        let fixo = MAP_SHARED | MAP_FIXED;
        for caminho in ["/fixo.bin", "/tmp/fixo.bin"] {
            let fd = cria(caminho, &vec![0u8; 3 * PAGE as usize]);
            let base = mapeia(0, 16 * PAGE, RW, MAP_PRIVATE | MAP_ANONYMOUS, 0, 0);
            poe(base, 1);
            poe(base + 6 * PAGE, 3);
            // Duas views do mesmo trecho em páginas vizinhas, com deslocamento de 4 KB.
            for a in [base + PAGE, base + 2 * PAGE] {
                assert_eq!(mapeia(a, PAGE, RW, fixo, fd, PAGE), a, "{caminho}");
            }
            poe(base + PAGE + 5, 42);
            assert_eq!(byte(base + 2 * PAGE + 5), 42);
            let mut lido = [0u8];
            assert_eq!(files::pread(fd, PAGE + 5, &mut lido), Ok(1));
            assert_eq!(lido[0], 42);
            assert_eq!((byte(base), byte(base + 6 * PAGE)), (1, 3));
            // mprotect atravessando reserva, views e reserva.
            assert_eq!(mprotect(base, 16 * PAGE, PROT_READ), 0, "{caminho}");
            assert_eq!(mprotect(base, 16 * PAGE, RW), 0);
            // Anônimo por cima de uma das views: volta a ser memória zerada.
            mapeia(base + PAGE, PAGE, RW, anon, 0, 0);
            assert_eq!(byte(base + PAGE + 5), 0);
            poe(base + PAGE + 5, 9);
            assert_eq!(byte(base + 2 * PAGE + 5), 42);
            // Uma página anônima no meio de uma view de três.
            mapeia(base + 8 * PAGE, 3 * PAGE, RW, fixo, fd, 0);
            mapeia(base + 9 * PAGE, PAGE, RW, anon, 0, 0);
            poe(base + 8 * PAGE, 11);
            poe(base + 9 * PAGE, 12);
            poe(base + 10 * PAGE, 13);
            let mut paginas = [0u8; 3];
            for (i, p) in paginas.iter_mut().enumerate() {
                let mut um = [0u8];
                assert_eq!(files::pread(fd, i as u64 * PAGE, &mut um), Ok(1));
                *p = um[0];
            }
            assert_eq!(paginas, [11, 0, 13], "{caminho}");
            // Anônimo atravessando tudo, e desmapear.
            assert_eq!(mapeia(base, 16 * PAGE, RW, anon, 0, 0), base);
            assert_eq!(byte(base + 2 * PAGE + 5), 0);
            assert_eq!(munmap(base, 16 * PAGE), 0);
            assert!(livre(base, 16 * PAGE));
            // Só leitura em descritor só de leitura não vira gravável; NOREPLACE não sobrepõe.
            let ro = PROT_READ;
            mapeia(base + PAGE, PAGE, ro, fixo, fd, 0);
            let noreplace = MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED_NOREPLACE;
            assert_eq!(mmap(base, 2 * PAGE, RW, noreplace, 0, 0), -EEXIST);
            assert_eq!(munmap(base + PAGE, PAGE), 0);
            files::close(fd);
        }
    }

    #[test]
    fn map_fixed_fora_da_arena() {
        let _raiz = Raiz::new("mmx");
        let anon = MAP_FIXED | MAP_ANONYMOUS | MAP_PRIVATE;
        // Um endereço que o Windows acabou de mostrar estar livre.
        // As outras threads do processo de teste também alocam: se alguém ocupar o endereço entre
        // a liberação e o mmap, tenta outro.
        let p = (0..32)
            .find_map(|_| {
                let a = section::reserva_placeholder(None, 4 * GRAN).unwrap();
                // SAFETY: libera o placeholder reservado na linha acima.
                assert_ne!(
                    unsafe { VirtualFree(a as *mut c_void, 0, MEM_RELEASE) },
                    0
                );
                let p = a + GRAN + PAGE;
                if mmap(p, PAGE, RW, anon, 0, 0) != p as i64 {
                    return None;
                }
                poe(p, 5);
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
        assert_eq!(mapeia(p, PAGE, RW, anon, 0, 0), p);
        assert_eq!(byte(p), 0);
        assert_eq!(munmap(p, PAGE), 0);
    }

    #[test]
    fn endereco_desmapeado_volta_a_ser_usado() {
        let _raiz = Raiz::new("mme");
        let anon = MAP_ANONYMOUS | MAP_PRIVATE;
        let a = mapeia(0, 3 * PAGE, RW, anon, 0, 0);
        poe(a + PAGE, 1);
        assert_eq!(munmap(a, 3 * PAGE), 0);
        assert_eq!(mapeia(0, 3 * PAGE, RW, anon, 0, 0), a);
        assert_eq!(byte(a + PAGE), 0);
        assert_eq!(munmap(a, 3 * PAGE), 0);
    }
}
