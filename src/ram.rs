//! Arquivo em RAM (temp FS). O conteúdo é um índice de segmentos; cada segmento é uma seção de
//! paginação do tamanho do passo de crescimento, só reservada (`SEC_RESERVE`): endereço sem memória.
//! A memória é cobrada (commit) conforme o arquivo cresce. Crescer nunca copia nem troca seção:
//! faz commit no segmento atual ou acrescenta um segmento ao índice.
//!
//! `mmap` compartilhado monta uma faixa contínua com os segmentos (`section::map_contiguo`). Como
//! os segmentos nunca mudam, o ponteiro do convidado continua valendo enquanto o arquivo cresce, e
//! `read`/`write` enxergam a mesma memória. Mapear além do fim do arquivo é permitido, como no
//! Linux: os segmentos ficam reservados e passam a existir quando o arquivo chega neles; antes
//! disso o acesso falha (no Linux, SIGBUS).
//!
//! Passo: `ELFO_CRESCE` = `kb:N`, `mb:N` ou `gb:N` (arredondado para múltiplo de 64 KB; padrão
//! `mb:8`).
//!
//! Invariantes:
//! - todo byte commitado além do tamanho do arquivo é zero;
//! - um segmento mapeado pelo convidado (`Arc` da seção com mais de um dono) está commitado
//!   exatamente até a página do fim do arquivo: a primeira página inteira além dele falha ao
//!   acesso, como no Linux.
//!
//! O nome, o tamanho e o índice vivem na memória comum à árvore de processos (`common`): pai e
//! filho do fork veem o mesmo arquivo. Cada seção tem o handle entregue a todos os processos.
//!
//! Ordem de travas: TABELA de arquivos -> STATE do mm -> árvore (`common`) -> este nó. Este nó nunca
//! chama o mm.

pub mod common;
mod cursor;
mod space;

pub use cursor::Cursor;
pub use space::{RamEntry, Space};

use crate::files::{Attr, Meta, S_IFREG};
use crate::mm::PAGE;
use crate::section::{self, GRAN, Section, View};
use crate::sys::errno::{ENOMEM, EPERM};
use crate::tree;
use common::Vector;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use windows_sys::Win32::System::Memory::PAGE_READWRITE;

/// Passo padrão de crescimento.
const STEP_DEFAULT: u64 = 2 << 20;
/// Limite de posições do índice, para um deslocamento absurdo virar erro e não esgotar a memória.
const MAX_SEGMENTS: u64 = 1 << 22;

/// Passo configurado em `ELFO_CRESCE`, lido uma vez.
fn step_configured() -> u64 {
    static STEP: OnceLock<u64> = OnceLock::new();
    *STEP.get_or_init(|| match std::env::var("ELFO_CRESCE") {
        Err(_) => STEP_DEFAULT,
        Ok(v) => read_step(&v).unwrap_or_else(|| {
            eprintln!("[loader] ELFO_CRESCE invalido ({v}); usando mb:2");
            STEP_DEFAULT
        }),
    })
}

/// `kb:N`, `mb:N` ou `gb:N`, arredondado para cima ao múltiplo de 64 KB.
fn read_step(v: &str) -> Option<u64> {
    let (unit, n) = v.split_once(':')?;
    let places = match unit {
        "kb" => 10,
        "mb" => 20,
        "gb" => 30,
        _ => return None,
    };
    let bytes = n.parse::<u64>().ok()?.checked_mul(1 << places)?;
    if bytes == 0 || bytes > 1 << 40 {
        return None;
    }
    Some(bytes.next_multiple_of(GRAN))
}

/// Um segmento, na memória comum.
#[repr(C)]
#[derive(Clone, Copy)]
struct Seg {
    /// 0 = buraco (zeros).
    id: u64,
    /// Bytes commitados a partir do início do segmento.
    with: u64,
    /// `(pid, handle)`: o handle da seção entregue a cada processo da árvore. É ele que mantém a
    /// seção viva enquanto o arquivo existir; só quem solta o segmento o fecha.
    copies: Vector,
}

/// O arquivo, na memória comum.
#[repr(C)]
struct Node {
    ino: u64,
    attr: Attr,
    step: u64,
    /// Tamanho do arquivo, como o convidado vê (`fstat`, `lseek`).
    len: u64,
    /// Nomes que apontam para ele.
    names: u64,
    /// Processos que o têm aberto ou mapeado (pids).
    owners: Vector,
    /// Índice = deslocamento / passo.
    segs: Vector,
    /// Alvo, se é link simbólico.
    target: Vector,
    /// Selos de `fcntl` (`F_SEAL_*`).
    seals: u32,
}

const SEAL_SEAL: u32 = 1;
const SEAL_SHRINK: u32 = 2;
const SEAL_GROW: u32 = 4;
const SEAL_WRITE: u32 = 8;
const SEAL_WRITE_FUTURE: u32 = 0x10;

/// Todos os arquivos que existem (o fork e a varredura precisam deles). Com a trava tomada.
fn all() -> &'static mut Vector {
    let p = common::nodes_root();
    // SAFETY: campo do cabeçalho; zero é "ainda não criado".
    unsafe {
        if *p == 0 {
            *p = common::allocate(size_of::<Vector>()).expect("memoria comum");
        }
        &mut *(*p as *mut Vector)
    }
}

/// O segmento deste processo: a seção e a view do loader sobre ela.
struct Local {
    id: u64,
    /// Cada mapeamento do convidado guarda um clone; enquanto houver um, há páginas à vista.
    sec: Arc<Section>,
    view: u64,
}

impl Drop for Local {
    fn drop(&mut self) {
        section::unmap(self.view);
    }
}

/// Um arquivo em RAM, visto por este processo. Há um só por arquivo.
pub struct RamNode {
    no: u64,
    pub meta: Meta,
    local: Mutex<Vec<Option<Local>>>,
}

static NOS: Mutex<BTreeMap<u64, Weak<RamNode>>> = Mutex::new(BTreeMap::new());

fn nodes() -> MutexGuard<'static, BTreeMap<u64, Weak<RamNode>>> {
    NOS.lock().expect("mutex dos arquivos em RAM envenenado")
}

fn self_pid() -> u32 {
    std::process::id()
}

fn enter(owners: &mut Vector, pid: u32) {
    // SAFETY: o vetor de donos é de u32.
    if !unsafe { owners.slice::<u32>() }.contains(&pid) {
        owners.push(pid).expect("memoria comum");
    }
}

fn leave(owners: &mut Vector, holds: impl Fn(u32) -> bool) {
    let mut i = owners.len();
    while i > 0 {
        i -= 1;
        // SAFETY: idem; `i` dentro do vetor.
        if !holds(unsafe { owners.slice::<u32>() }[i]) {
            owners.remove::<u32>(i);
        }
    }
}

/// Entrega a seção a todos os processos da árvore.
fn distribute(sec: &Section, copies: &mut Vector) {
    let mut pids = tree::pids();
    if !pids.contains(&self_pid()) {
        pids.push(self_pid());
    }
    for pid in pids {
        if let Some(h) = sec.delivery(pid) {
            copies.push((pid, h)).expect("memoria comum");
        }
    }
}

/// Solta o segmento: fecha a seção em cada processo. Com a trava tomada.
fn release_seg(s: &mut Seg) {
    if s.id == 0 {
        return;
    }
    let alive = tree::pids();
    // SAFETY: o vetor de cópias é de (pid, handle).
    for &(pid, h) in unsafe { s.copies.slice::<(u32, u32)>() }.iter() {
        if pid == self_pid() || alive.contains(&pid) {
            section::close_in(pid, h);
        }
    }
    s.copies.release::<(u32, u32)>();
    *s = Seg {
        id: 0,
        with: 0,
        copies: Vector::EMPTY,
    };
}

/// Outro processo também tem o arquivo: um segmento dele não pode ser trocado nem solto, ou o
/// mapeamento de lá ficaria olhando a seção velha. Zera-se no lugar.
fn shared(n: &Node) -> bool {
    n.owners.len() > 1
}

/// Zera [a, b) do segmento `i` (dentro do que está commitado) e devolve as páginas físicas.
fn zero(n: &mut Node, l: &mut Vec<Option<Local>>, i: usize, a: u64, b: u64) -> Result<(), i64> {
    // SAFETY: vetor de Seg; `i` existe.
    let with = (unsafe { n.segs.slice::<Seg>() })[i].with;
    let (a, b) = (a.min(with), b.min(with));
    if a < b {
        let v = local(n, l, i)?.view;
        // SAFETY: [a, b) está commitado na view do segmento.
        unsafe { std::ptr::write_bytes((v + a) as *mut u8, 0, (b - a) as usize) };
        section::discard(v + a, b - a);
    }
    Ok(())
}

/// Apaga o arquivo se ninguém mais o nomeia nem o tem aberto. Com a trava tomada.
fn maybe_delete(no: u64) {
    // SAFETY: nó vivo (está em `all`).
    let n = unsafe { &mut *(no as *mut Node) };
    if n.names != 0 || n.owners.len() != 0 {
        return;
    }
    // SAFETY: o vetor de segmentos é de Seg.
    for s in unsafe { n.segs.slice::<Seg>() } {
        release_seg(s);
    }
    n.segs.release::<Seg>();
    n.owners.release::<u32>();
    n.target.release::<u8>();
    let t = all();
    // SAFETY: o vetor de nós é de u64.
    if let Some(i) = unsafe { t.slice::<u64>() }.iter().position(|&x| x == no) {
        t.remove::<u64>(i);
    }
    common::release(no, size_of::<Node>());
}

/// Tira os donos que morreram sem avisar (SIGKILL) e apaga o que sobrou sem ninguém.
pub fn scan() {
    let _t = common::lock();
    let mut alive = tree::pids();
    alive.push(self_pid());
    // SAFETY: o vetor de nós é de u64; a cópia permite apagar durante o laço.
    let list = unsafe { all().slice::<u64>() }.to_vec();
    for no in list {
        // SAFETY: nó da lista.
        leave(&mut unsafe { &mut *(no as *mut Node) }.owners, |p| {
            // 0: um descritor a caminho por `SCM_RIGHTS`.
            p == 0 || alive.contains(&p)
        });
        maybe_delete(no);
    }
}

/// No pai, logo depois do fork e ainda na trava: o filho passa a segurar o que herdou (arquivos
/// abertos, seções e posições). Os handles herdados têm no filho o mesmo valor que têm aqui.
pub fn to_child(child: u32) {
    let _t = common::lock();
    let open: Vec<u64> = nodes()
        .iter()
        .filter(|(_, w)| w.strong_count() > 0)
        .map(|(&no, _)| no)
        .collect();
    // SAFETY: o vetor de nós é de u64.
    for &no in unsafe { all().slice::<u64>() }.iter() {
        // SAFETY: nó da lista.
        let n = unsafe { &mut *(no as *mut Node) };
        // Um processo morto pode ter tido o mesmo pid.
        leave(&mut n.owners, |p| p != child);
        if open.contains(&no) {
            enter(&mut n.owners, child);
        }
        // SAFETY: vetor de Seg.
        for s in unsafe { n.segs.slice::<Seg>() } {
            let mut i = s.copies.len();
            while i > 0 {
                i -= 1;
                // SAFETY: vetor de (pid, handle).
                if unsafe { s.copies.slice::<(u32, u32)>() }[i].0 == child {
                    s.copies.remove::<(u32, u32)>(i);
                }
            }
            // SAFETY: idem.
            let my = unsafe { s.copies.slice::<(u32, u32)>() }
                .iter()
                .find(|c| c.0 == self_pid())
                .map(|c| c.1);
            if let Some(h) = my {
                s.copies.push((child, h)).expect("memoria comum");
            }
        }
    }
    cursor::to_child(child);
}

static NEXT: AtomicU64 = AtomicU64::new(1);

/// Número único na árvore (inodes e segmentos).
fn new_id() -> u64 {
    (u64::from(self_pid()) << 32) | NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Divide [off, off+n) pelos segmentos: (índice, deslocamento dentro do segmento, bytes).
fn pieces(step: u64, off: u64, n: u64) -> impl Iterator<Item = (usize, u64, u64)> {
    let mut pos = off;
    let end = off + n;
    std::iter::from_fn(move || {
        if pos >= end {
            return None;
        }
        let i = pos / step;
        let inside = pos % step;
        let take = (step - inside).min(end - pos);
        pos += take;
        Some((i as usize, inside, take))
    })
}

/// Segmento `i` (que existe) como este processo o vê, abrindo-o na primeira vez.
fn local<'a>(n: &mut Node, l: &'a mut Vec<Option<Local>>, i: usize) -> Result<&'a Local, i64> {
    // SAFETY: vetor de Seg; `i` existe.
    let s = unsafe { n.segs.slice::<Seg>() }[i];
    if l.len() <= i {
        l.resize_with(i + 1, || None);
    }
    if l[i].as_ref().is_none_or(|x| x.id != s.id) {
        // SAFETY: vetor de (pid, handle).
        let h = unsafe { s.copies.slice::<(u32, u32)>() }
            .iter()
            .find(|c| c.0 == self_pid())
            .ok_or(-ENOMEM)?
            .1;
        let sec = section::duplicate_local(h)?;
        let View { base, .. } = section::map(&sec, 0, n.step, PAGE_READWRITE, None)?;
        l[i] = Some(Local {
            id: s.id,
            sec: Arc::new(sec),
            view: base,
        });
    }
    Ok(l[i].as_ref().expect("segmento aberto acima"))
}

/// Cria o segmento `i`, se for buraco.
fn create_seg(n: &mut Node, i: usize) -> Result<(), i64> {
    // SAFETY: vetor de Seg; `i` existe.
    let s = &mut unsafe { n.segs.slice::<Seg>() }[i];
    if s.id != 0 {
        return Ok(());
    }
    let sec = section::create_reserve(n.step)?;
    distribute(&sec, &mut s.copies);
    s.id = new_id();
    s.with = 0;
    Ok(())
}

/// Commit até `until` bytes do segmento (nunca reduz).
fn commit(n: &mut Node, l: &mut Vec<Option<Local>>, i: usize, until: u64) -> Result<(), i64> {
    let view = local(n, l, i)?.view;
    // SAFETY: vetor de Seg; `i` existe.
    let s = &mut unsafe { n.segs.slice::<Seg>() }[i];
    if until > s.with {
        section::commit(view + s.with, until - s.with)?;
        s.with = until;
    }
    Ok(())
}

/// Troca o segmento `i` por um com só os `stay` primeiros bytes.
fn redo_segment(n: &mut Node, l: &mut Vec<Option<Local>>, i: usize, stay: u64) -> Result<(), i64> {
    local(n, l, i)?;
    let stale = l[i].take().expect("segmento aberto");
    // SAFETY: vetor de Seg; `i` existe.
    let mut old = unsafe { n.segs.slice::<Seg>() }[i];
    // SAFETY: idem.
    (unsafe { n.segs.slice::<Seg>() })[i] = Seg {
        id: 0,
        with: 0,
        copies: Vector::EMPTY,
    };
    create_seg(n, i)?;
    commit(n, l, i, stay.next_multiple_of(PAGE))?;
    let new = local(n, l, i)?.view;
    // SAFETY: [0, fica) está commitado nos dois segmentos, que são distintos.
    unsafe {
        std::ptr::copy_nonoverlapping(stale.view as *const u8, new as *mut u8, stay as usize);
    }
    release_seg(&mut old);
    Ok(())
}

/// Mantém só os `stay` primeiros bytes do segmento `i`. O commit de uma seção só volta quando ela
/// é fechada: se há o que devolver, o começo é copiado para um segmento novo.
fn cut_segment(n: &mut Node, l: &mut Vec<Option<Local>>, i: usize, stay: u64) -> Result<(), i64> {
    let pages = stay.next_multiple_of(PAGE);
    // SAFETY: vetor de Seg; `i` existe.
    let with = unsafe { n.segs.slice::<Seg>() }[i].with;
    // Só compensa copiar se a sobra passa de um grão. As views de quem mapeou o arquivo não
    // passam do fim dele: `mm` as refaz depois da syscall.
    if with >= pages + GRAN && !shared(n) {
        redo_segment(n, l, i, stay)?;
    } else if with > stay {
        zero(n, l, i, stay, with)?;
    }
    Ok(())
}

impl RamNode {
    pub fn new() -> Arc<RamNode> {
        RamNode::create(S_IFREG | 0o644, step_configured())
    }

    /// Arquivo, diretório ou link, conforme o tipo em `mode`. Sem nome ainda.
    pub fn with_mode(mode: u32) -> Arc<RamNode> {
        RamNode::create(mode, step_configured())
    }

    #[cfg(test)]
    fn with_step(step: u64) -> Arc<RamNode> {
        RamNode::create(S_IFREG | 0o644, step)
    }

    fn create(mode: u32, step: u64) -> Arc<RamNode> {
        let _t = common::lock();
        let no = common::allocate(size_of::<Node>()).expect("memoria comum do temp FS esgotada");
        let ino = new_id();
        // SAFETY: bloco novo, zerado (vetores vazios).
        unsafe {
            let n = &mut *(no as *mut Node);
            n.ino = ino;
            n.attr = Attr::new(mode);
            n.step = step;
            // Só um memfd que pede aceita selos.
            n.seals = SEAL_SEAL;
        }
        all().push(no).expect("memoria comum");
        RamNode::local(no, ino)
    }

    fn local(no: u64, ino: u64) -> Arc<RamNode> {
        // SAFETY: nó vivo; quem chama tem a trava.
        enter(&mut unsafe { &mut *(no as *mut Node) }.owners, self_pid());
        let r = Arc::new(RamNode {
            no,
            meta: Meta::from(ino, no + std::mem::offset_of!(Node, attr) as u64),
            local: Mutex::default(),
        });
        nodes().insert(no, Arc::downgrade(&r));
        r
    }

    /// O arquivo do endereço `no`, que o espaço de nomes guarda. Com a trava tomada.
    fn open(no: u64) -> Arc<RamNode> {
        let open = nodes().get(&no).and_then(Weak::upgrade);
        // SAFETY: o nó está no espaço de nomes.
        open.unwrap_or_else(|| RamNode::local(no, unsafe { (*(no as *const Node)).ino }))
    }

    /// Um descritor a caminho de outro processo (`SCM_RIGHTS`) mantém o arquivo.
    pub fn in_flight(&self) -> u64 {
        self.with(|n, _| n.owners.push(0u32).expect("memoria comum"));
        self.no
    }

    /// Quantos processos têm o arquivo aberto ou mapeado (o `in_flight` não conta).
    pub fn owners_external(no: u64) -> usize {
        let _t = common::lock();
        // SAFETY: o nó vive enquanto alguém o mantém em voo.
        let owners = &unsafe { &*(no as *const Node) }.owners;
        // SAFETY: vetor de u32.
        unsafe { owners.slice::<u32>() }
            .iter()
            .filter(|&&p| p != 0)
            .count()
    }

    /// Abre o arquivo do endereço `no` sem tirar o que o mantém (o `in_flight`).
    pub fn safe(no: u64) -> Arc<RamNode> {
        let _t = common::lock();
        // SAFETY: o nó vive enquanto alguém o mantém em voo.
        enter(&mut unsafe { &mut *(no as *mut Node) }.owners, self_pid());
        RamNode::open(no)
    }

    /// Larga o que `in_flight` mantinha; o arquivo some quando ninguém mais o tem.
    pub fn release_in_flight(no: u64) {
        let _t = common::lock();
        // SAFETY: o nó vive enquanto alguém o mantém em voo.
        let owners = &mut unsafe { &mut *(no as *mut Node) }.owners;
        // SAFETY: vetor de u32.
        if let Some(i) = unsafe { owners.slice::<u32>() }
            .iter()
            .position(|&p| p == 0)
        {
            owners.remove::<u32>(i);
        }
        maybe_delete(no);
    }

    /// O arquivo de um descritor que chegou.
    pub fn receive(no: u64) -> Arc<RamNode> {
        let _t = common::lock();
        // SAFETY: o nó vive enquanto o descritor a caminho constar nos donos.
        let owners = &mut unsafe { &mut *(no as *mut Node) }.owners;
        enter(owners, self_pid());
        let r = RamNode::open(no);
        // SAFETY: vetor de u32.
        if let Some(i) = unsafe { owners.slice::<u32>() }
            .iter()
            .position(|&p| p == 0)
        {
            owners.remove::<u32>(i);
        }
        r
    }

    /// Roda `f` com o nó e os segmentos deste processo, na trava da árvore.
    fn with<R>(&self, f: impl FnOnce(&mut Node, &mut Vec<Option<Local>>) -> R) -> R {
        let _t = common::lock();
        let mut local = self
            .local
            .lock()
            .expect("mutex de arquivo em RAM envenenado");
        // SAFETY: o nó vive enquanto este processo constar nos donos.
        f(unsafe { &mut *(self.no as *mut Node) }, &mut local)
    }

    /// Um nome a mais ou a menos (o espaço de nomes). Com a trava tomada.
    fn name(&self, more: bool) {
        self.with(|n, _| {
            n.names = if more { n.names + 1 } else { n.names - 1 };
        });
    }

    /// Alvo do link simbólico.
    pub fn target(&self) -> String {
        // SAFETY: o vetor do alvo é de bytes.
        self.with(|n, _| String::from_utf8_lossy(unsafe { n.target.slice::<u8>() }).into_owned())
    }

    pub fn define_target(&self, target: &str) {
        self.with(|n, _| {
            for &b in target.as_bytes() {
                n.target.push(b).expect("memoria comum");
            }
        });
    }

    pub fn seals(&self) -> u32 {
        self.with(|n, _| n.seals)
    }

    pub fn define_seals(&self, seals: u32) {
        self.with(|n, _| n.seals = seals);
    }

    /// Os selos proíbem mapear o arquivo compartilhado e gravável?
    pub fn sealed_for_write(&self) -> bool {
        self.seals() & (SEAL_WRITE | SEAL_WRITE_FUTURE) != 0
    }

    /// Tamanho do arquivo em bytes.
    pub fn size(&self) -> u64 {
        self.with(|n, _| n.len)
    }

    /// Copia até `buf.len()` bytes a partir de `off`, limitado ao tamanho do arquivo.
    pub fn read_at(&self, off: u64, buf: &mut [u8]) -> usize {
        self.with(|no, l| {
            if off >= no.len {
                return 0;
            }
            let n = buf.len().min((no.len - off) as usize);
            let mut done = 0usize;
            for (i, inside, take) in pieces(no.step, off, n as u64) {
                let out = &mut buf[done..done + take as usize];
                done += take as usize;
                let mut copy = 0usize;
                // SAFETY: vetor de Seg.
                let s = unsafe { no.segs.slice::<Seg>() }.get(i).copied();
                if let Some(s) = s.filter(|s| s.id != 0)
                    && let Ok(v) = local(no, l, i).map(|x| x.view)
                {
                    // Só o trecho commitado é lido; o resto é zero.
                    copy = s.with.saturating_sub(inside).min(take) as usize;
                    // SAFETY: [dentro, dentro+copia) está commitado na view do segmento.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            (v + inside) as *const u8,
                            out.as_mut_ptr(),
                            copy,
                        );
                    }
                }
                out[copy..].fill(0);
            }
            n
        })
    }

    /// Garante que o índice alcança a posição `i`.
    fn reach(n: &mut Node, i: u64) -> Result<(), i64> {
        if i >= MAX_SEGMENTS {
            return Err(-ENOMEM);
        }
        while n.segs.len() <= i as usize {
            let empty = Seg {
                id: 0,
                with: 0,
                copies: Vector::EMPTY,
            };
            n.segs.push(empty).ok_or(-ENOMEM)?;
        }
        Ok(())
    }

    /// Grava `data` em `off`, estendendo o arquivo se preciso (o buraco fica com zeros).
    pub fn write_at(&self, off: u64, data: &[u8]) -> Result<usize, i64> {
        let end = off.checked_add(data.len() as u64).ok_or(-ENOMEM)?;
        self.meta.touched();
        self.with(|n, l| {
            if n.seals & (SEAL_WRITE | SEAL_WRITE_FUTURE) != 0
                || end > n.len && n.seals & SEAL_GROW != 0
            {
                return Err(-EPERM);
            }
            if !data.is_empty() {
                Self::reach(n, (end - 1) / n.step)?;
                // Toda a memória é obtida antes de gravar: a falha não deixa escrita pela metade.
                for (i, inside, take) in pieces(n.step, off, data.len() as u64) {
                    create_seg(n, i)?;
                    // Commit em múltiplos de 64 KB (menos chamadas); na página exata quando
                    // mapeado ou no começo do segmento, para arquivo pequeno não cobrar 64 KB.
                    let mapped = Arc::strong_count(&local(n, l, i)?.sec) > 1;
                    let small = inside + take <= GRAN;
                    let grain = if small || mapped { PAGE } else { GRAN };
                    commit(n, l, i, (inside + take).next_multiple_of(grain).min(n.step))?;
                }
            }
            let mut done = 0usize;
            for (i, inside, take) in pieces(n.step, off, data.len() as u64) {
                let src = &data[done..done + take as usize];
                done += take as usize;
                let v = local(n, l, i)?.view;
                // SAFETY: [dentro, dentro+take) foi commitado acima na view do segmento. `src`
                // pode ser um mapeamento do próprio arquivo, por isso `copy`.
                unsafe {
                    std::ptr::copy(src.as_ptr(), (v + inside) as *mut u8, src.len());
                }
            }
            n.len = n.len.max(end);
            Ok(data.len())
        })
    }

    /// Define o tamanho: encolhe (devolvendo a memória cortada) ou estende com zeros. Como no
    /// Linux, o que fica além do fim deixa de existir mesmo para quem tem o arquivo mapeado.
    pub fn set_len(&self, new_len: u64) -> Result<(), i64> {
        self.meta.touched();
        self.with(|n, l| {
            if new_len < n.len && n.seals & SEAL_SHRINK != 0
                || new_len > n.len && n.seals & SEAL_GROW != 0
            {
                return Err(-EPERM);
            }
            if new_len < n.len {
                for i in (new_len / n.step) as usize..n.segs.len() {
                    // SAFETY: vetor de Seg.
                    if unsafe { n.segs.slice::<Seg>() }[i].id == 0 {
                        continue;
                    }
                    let ini = i as u64 * n.step;
                    if ini >= new_len && !shared(n) {
                        // SAFETY: idem.
                        release_seg(&mut unsafe { n.segs.slice::<Seg>() }[i]);
                        if let Some(x) = l.get_mut(i) {
                            *x = None;
                        }
                    } else {
                        cut_segment(n, l, i, new_len.saturating_sub(ini))?;
                    }
                }
                // SAFETY: idem.
                while unsafe { n.segs.slice::<Seg>() }
                    .last()
                    .is_some_and(|s| s.id == 0)
                {
                    n.segs.remove::<Seg>(n.segs.len() - 1);
                }
            }
            n.len = new_len;
            Ok(())
        })
    }

    /// `fallocate(PUNCH_HOLE)`: zera [off, off+n) sem mudar o tamanho e devolve a memória.
    pub fn punch(&self, off: u64, n: u64) -> Result<(), i64> {
        self.meta.touched();
        self.with(|no, l| {
            let len = no.len;
            let end = off.saturating_add(n).min(len);
            if off >= end {
                return Ok(());
            }
            for i in (off / no.step) as usize..no.segs.len() {
                let ini = i as u64 * no.step;
                if ini >= end {
                    break;
                }
                // SAFETY: vetor de Seg.
                let s = unsafe { no.segs.slice::<Seg>() }[i];
                if s.id == 0 {
                    continue;
                }
                if off <= ini && end >= (ini + no.step).min(len) && !shared(no) {
                    // SAFETY: idem.
                    release_seg(&mut unsafe { no.segs.slice::<Seg>() }[i]);
                    if let Some(x) = l.get_mut(i) {
                        *x = None;
                    }
                    continue;
                }
                zero(no, l, i, off.saturating_sub(ini), end - ini)?;
            }
            Ok(())
        })
    }

    /// Seção e deslocamento que mostram o arquivo a partir de `off` (múltiplo de página), e quantos
    /// bytes de endereço seguem nela. `None`: além do fim do arquivo.
    pub fn span(&self, off: u64) -> Result<Option<(Arc<Section>, u64, u64)>, i64> {
        self.with(|n, l| {
            if off >= n.len {
                return Ok(None);
            }
            let (i, inside) = (off / n.step, off % n.step);
            Self::reach(n, i)?;
            let used = (n.len - i * n.step).min(n.step).next_multiple_of(PAGE);
            let i = i as usize;
            create_seg(n, i)?;
            commit(n, l, i, used)?;
            Ok(Some((
                Arc::clone(&local(n, l, i)?.sec),
                inside,
                used - inside,
            )))
        })
    }

    /// Uma view de `len` bytes em `off` sobre `sec` ainda mostra este arquivo?
    pub fn show(&self, off: u64, len: u64, sec: &Arc<Section>) -> bool {
        self.with(|n, l| {
            let i = (off / n.step) as usize;
            // SAFETY: vetor de Seg.
            let current = unsafe { n.segs.slice::<Seg>() }.get(i).map_or(0, |s| s.id);
            off + len <= n.len.next_multiple_of(PAGE)
                && matches!(l.get(i), Some(Some(x)) if x.id == current && Arc::ptr_eq(&x.sec, sec))
        })
    }
}

impl Drop for RamNode {
    fn drop(&mut self) {
        let _t = common::lock();
        let mut map = nodes();
        // Outro `RamNode` do mesmo arquivo pode ter nascido enquanto este morria.
        if map.get(&self.no).is_some_and(|w| w.strong_count() > 0) {
            return;
        }
        map.remove(&self.no);
        drop(map);
        // SAFETY: nó vivo: este processo ainda consta nos donos.
        leave(&mut unsafe { &mut *(self.no as *mut Node) }.owners, |p| {
            p != self_pid()
        });
        maybe_delete(self.no);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mm::{self, PROT_READ};
    use crate::section;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, PAGE_NOACCESS, PAGE_READONLY};

    /// Passos usados nos testes: o menor possível (muitas emendas), um médio e o padrão.
    const STEPS: [u64; 3] = [GRAN, 3 * GRAN, STEP_DEFAULT];

    fn default(n: usize, seed: u8) -> Vec<u8> {
        (0..n)
            .map(|i| (i % 251) as u8 ^ seed.wrapping_add((i >> 12) as u8))
            .collect()
    }

    fn read(n: &RamNode, off: u64, len: usize) -> Vec<u8> {
        let mut v = vec![0xEE; len];
        let read = n.read_at(off, &mut v);
        v.truncate(read);
        v
    }

    /// # Safety
    /// [addr, addr+len) precisa estar mapeado e legível enquanto a fatia for usada.
    unsafe fn mem<'a>(addr: u64, len: usize) -> &'a mut [u8] {
        mm::touch(addr, len);
        // SAFETY: garantido por quem chama.
        unsafe { std::slice::from_raw_parts_mut(addr as *mut u8, len) }
    }

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        mm::tests::LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A página em `addr` existe (acesso permitido) ou falharia.
    fn accessible(addr: u64) -> bool {
        mm::follow();
        let mut ok = false;
        section::regions(addr, PAGE, |_, _, info| {
            ok = info.State == MEM_COMMIT && info.Protect != PAGE_NOACCESS;
            Ok(())
        })
        .expect("VirtualQuery");
        ok
    }

    #[test]
    fn whole_page_beyond_the_end_is_not_accessible() {
        let _t = lock();
        for step in STEPS {
            let n = RamNode::with_step(step);
            // Escrita grande: o loader commita em grãos de 64 KB, além do fim.
            let data = default(68 << 10, 5);
            n.write_at(0, &data).unwrap();
            let m = mm::map_in(&n, 0, 1 << 20);
            let check = |size: u64| {
                let end = size.next_multiple_of(PAGE);
                assert!(accessible(m + end - PAGE), "passo={step} tam={size}");
                assert!(!accessible(m + end), "passo={step} tam={size}");
            };
            check(68 << 10);
            // Corte pequeno dentro do mesmo segmento.
            n.set_len((60 << 10) + 1).unwrap();
            mm::follow();
            check((60 << 10) + 1);
            assert_eq!(read(&n, 0, (60 << 10) + 1), &data[..(60 << 10) + 1]);
            // mprotect não cria páginas além do fim, e vale para as que aparecem depois.
            assert_eq!(mm::mprotect(m, 1 << 20, PROT_READ), 0);
            check((60 << 10) + 1);
            n.set_len(80 << 10).unwrap();
            mm::follow();
            check(80 << 10);
            let mut protection = 0;
            section::regions(m + (72 << 10), PAGE, |_, _, info| {
                protection = info.Protect;
                Ok(())
            })
            .unwrap();
            assert_eq!(protection, PAGE_READONLY, "passo={step}");
        }
    }

    #[test]
    fn step_accepts_units_and_rounds() {
        assert_eq!(read_step("mb:8"), Some(8 << 20));
        assert_eq!(read_step("gb:1"), Some(1 << 30));
        assert_eq!(read_step("kb:1"), Some(GRAN));
        for bad in ["", "8", "mb:0", "mb:x", "tb:1", "gb:999999999"] {
            assert_eq!(read_step(bad), None, "{bad}");
        }
    }

    #[test]
    fn write_crosses_segments_and_hole_reads_zeros() {
        for step in STEPS {
            let n = RamNode::with_step(step);
            let data = default(500 << 10, 7);
            assert_eq!(n.write_at(300 << 10, &data), Ok(data.len()));
            assert_eq!(n.size(), (300 << 10) + data.len() as u64);
            assert_eq!(read(&n, 300 << 10, data.len()), data, "passo={step}");
            assert!(read(&n, 0, 300 << 10).iter().all(|&b| b == 0));
            assert!(read(&n, n.size(), 10).is_empty());
        }
    }

    #[test]
    fn set_len_shrinks_zeroing_and_extends_with_zeros() {
        for step in STEPS {
            let n = RamNode::with_step(step);
            n.write_at(0, &default(500 << 10, 3)).unwrap();
            n.set_len(70_000).unwrap();
            mm::follow();
            n.set_len(500 << 10).unwrap();
            mm::follow();
            assert_eq!(read(&n, 0, 70_000), default(70_000, 3));
            let rest = read(&n, 70_000, (500 << 10) - 70_000);
            assert!(rest.iter().all(|&b| b == 0), "passo={step}");
        }
    }

    #[test]
    fn growing_does_not_move_or_recreate_what_exists() {
        let n = RamNode::with_step(GRAN);
        n.write_at(0, &[1u8; 4]).unwrap();
        let before = n.with(|no, l| local(no, l, 0).map(|x| x.view));
        for i in 1..200u64 {
            n.write_at(i * GRAN, &[2u8; 4]).unwrap();
        }
        assert_eq!(n.with(|no, l| local(no, l, 0).map(|x| x.view)), before);
        assert_eq!(n.with(|no, _| no.segs.len()), 200);
    }

    #[test]
    fn continuous_map_follows_file_growth() {
        let _t = lock();
        for step in STEPS {
            let n = RamNode::with_step(step);
            n.write_at(0, &default(1000, 1)).unwrap();
            // Faixa de 1 MB sobre um arquivo de 1000 bytes.
            let m = mm::map_in(&n, 0, 1 << 20);
            // SAFETY: a página 0 está dentro do arquivo, logo commitada.
            assert_eq!(unsafe { mem(m, 1000) }, default(1000, 1));
            // Cresce por write: o mesmo ponteiro enxerga os dados novos.
            let new = default(700 << 10, 9);
            n.write_at(1000, &new).unwrap();
            // SAFETY: [0, tamanho do arquivo) está commitado nos segmentos mapeados.
            let range = unsafe { mem(m, 1000 + new.len()) };
            assert_eq!(&range[1000..], &new[..], "passo={step}");
            // Escrita pelo ponteiro aparece no read.
            range[600 << 10] = 0x5A;
            assert_eq!(read(&n, 600 << 10, 1), [0x5A]);
            // Cresce por ftruncate: a área nova é acessível, zerada e gravável.
            n.set_len(1 << 20).unwrap();
            mm::follow();
            // SAFETY: o arquivo tem agora o tamanho da faixa mapeada.
            let everything = unsafe { mem(m, 1 << 20) };
            assert!(everything[1000 + new.len()..].iter().all(|&b| b == 0));
            everything[(1 << 20) - 1] = 7;
            assert_eq!(read(&n, (1 << 20) - 1, 1), [7]);
            // Encolhe e volta: o mesmo ponteiro vê zeros.
            n.set_len(10).unwrap();
            mm::follow();
            n.set_len(1 << 20).unwrap();
            mm::follow();
            // SAFETY: mesma faixa de antes, ainda mapeada.
            assert!(unsafe { mem(m, 1 << 20) }[10..].iter().all(|&b| b == 0));
            n.write_at(900 << 10, b"depois").unwrap();
            // SAFETY: idem.
            assert_eq!(&unsafe { mem(m, 1 << 20) }[900 << 10..][..6], b"depois");
            assert_eq!(mm::munmap(m, 1 << 20), 0);
        }
    }

    #[test]
    fn map_with_offset_outside_64k() {
        let _t = lock();
        let n = RamNode::with_step(GRAN);
        let data = default(400 << 10, 4);
        n.write_at(0, &data).unwrap();
        let off = GRAN * 2 + PAGE;
        let m = mm::map_in(&n, off, 200 << 10);
        // SAFETY: faixa mapeada e dentro do arquivo.
        let seen = unsafe { mem(m, 200 << 10) };
        assert_eq!(seen, &data[off as usize..][..200 << 10]);
        assert_eq!(m % PAGE, 0);
    }

    #[test]
    fn truncate_releases_mapped_segments_and_growing_restores_them() {
        let _t = lock();
        for step in STEPS {
            let n = RamNode::with_step(step);
            n.write_at(0, &default(300 << 10, 2)).unwrap();
            let m = mm::map_in(&n, 0, 1 << 20);
            n.set_len(0).unwrap();
            mm::follow();
            assert_eq!(n.with(|no, _| no.segs.len()), 0, "nada sobra no índice");
            assert!(!accessible(m), "nem no mapa");
            n.write_at(0, &default(300 << 10, 8)).unwrap();
            // SAFETY: faixa mapeada; o arquivo voltou a 300 KB.
            assert_eq!(unsafe { mem(m, 300 << 10) }, default(300 << 10, 8));
            // Corte no meio de um segmento: o começo continua no mesmo ponteiro.
            n.set_len(5000).unwrap();
            mm::follow();
            // SAFETY: [0, 5000) está dentro do arquivo.
            assert_eq!(unsafe { mem(m, 5000) }, default(5000, 8));
            n.set_len(1 << 20).unwrap();
            mm::follow();
            // SAFETY: o arquivo tem o tamanho da faixa mapeada.
            assert!(unsafe { mem(m, 1 << 20) }[5000..].iter().all(|&b| b == 0));
        }
    }

    #[test]
    fn punch_zeroes_the_span_and_keeps_the_size() {
        let _t = lock();
        for step in STEPS {
            let n = RamNode::with_step(step);
            let data = default(700 << 10, 5);
            n.write_at(0, &data).unwrap();
            let m = mm::map_in(&n, 0, 700 << 10);
            n.punch(10_000, 500 << 10).unwrap();
            mm::follow();
            let mut expected = data.clone();
            expected[10_000..10_000 + (500 << 10)].fill(0);
            assert_eq!(n.size(), data.len() as u64);
            assert_eq!(read(&n, 0, data.len()), expected, "passo={step}");
            // SAFETY: faixa mapeada e dentro do arquivo.
            assert_eq!(unsafe { mem(m, 700 << 10) }, &expected[..]);
            assert_eq!(mm::munmap(m, 700 << 10), 0);
            n.punch(0, 700 << 10).unwrap();
            assert!(
                n.with(|no, _| unsafe { no.segs.slice::<Seg>() }.iter().all(|s| s.id == 0)),
                "sem mapa, tudo é solto"
            );
        }
    }
}
