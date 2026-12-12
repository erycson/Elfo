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
//! O nome, o tamanho e o índice vivem na memória comum à árvore de processos (`comum`): pai e
//! filho do fork veem o mesmo arquivo. Cada seção tem o handle entregue a todos os processos.
//!
//! Ordem de travas: TABELA de arquivos -> STATE do mm -> árvore (`comum`) -> este nó. Este nó nunca
//! chama o mm.

pub mod comum;
mod cursor;
mod espaco;

pub use cursor::Cursor;
pub use espaco::{Espaco, RamEntry};

use crate::arvore;
use crate::files::{Attr, Meta, S_IFREG};
use crate::mm::PAGE;
use crate::section::{self, GRAN, Section, View};
use crate::sys::errno::{ENOMEM, EPERM};
use comum::Vetor;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use windows_sys::Win32::System::Memory::PAGE_READWRITE;

/// Passo padrão de crescimento.
const PASSO_PADRAO: u64 = 2 << 20;
/// Limite de posições do índice, para um deslocamento absurdo virar erro e não esgotar a memória.
const MAX_SEGMENTOS: u64 = 1 << 22;

/// Passo configurado em `ELFO_CRESCE`, lido uma vez.
fn passo_configurado() -> u64 {
    static PASSO: OnceLock<u64> = OnceLock::new();
    *PASSO.get_or_init(|| match std::env::var("ELFO_CRESCE") {
        Err(_) => PASSO_PADRAO,
        Ok(v) => le_passo(&v).unwrap_or_else(|| {
            eprintln!("[loader] ELFO_CRESCE invalido ({v}); usando mb:2");
            PASSO_PADRAO
        }),
    })
}

/// `kb:N`, `mb:N` ou `gb:N`, arredondado para cima ao múltiplo de 64 KB.
fn le_passo(v: &str) -> Option<u64> {
    let (unidade, n) = v.split_once(':')?;
    let casas = match unidade {
        "kb" => 10,
        "mb" => 20,
        "gb" => 30,
        _ => return None,
    };
    let bytes = n.parse::<u64>().ok()?.checked_mul(1 << casas)?;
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
    com: u64,
    /// `(pid, handle)`: o handle da seção entregue a cada processo da árvore. É ele que mantém a
    /// seção viva enquanto o arquivo existir; só quem solta o segmento o fecha.
    copias: Vetor,
}

/// O arquivo, na memória comum.
#[repr(C)]
struct No {
    ino: u64,
    attr: Attr,
    passo: u64,
    /// Tamanho do arquivo, como o convidado vê (`fstat`, `lseek`).
    len: u64,
    /// Nomes que apontam para ele.
    nomes: u64,
    /// Processos que o têm aberto ou mapeado (pids).
    donos: Vetor,
    /// Índice = deslocamento / passo.
    segs: Vetor,
    /// Alvo, se é link simbólico.
    alvo: Vetor,
    /// Selos de `fcntl` (`F_SEAL_*`).
    selos: u32,
}

const SELO_SELAR: u32 = 1;
const SELO_ENCOLHER: u32 = 2;
const SELO_CRESCER: u32 = 4;
const SELO_ESCREVER: u32 = 8;
const SELO_ESCRITA_FUTURA: u32 = 0x10;

/// Todos os arquivos que existem (o fork e a varredura precisam deles). Com a trava tomada.
fn todos() -> &'static mut Vetor {
    let p = comum::raiz_dos_nos();
    // SAFETY: campo do cabeçalho; zero é "ainda não criado".
    unsafe {
        if *p == 0 {
            *p = comum::aloca(size_of::<Vetor>()).expect("memoria comum");
        }
        &mut *(*p as *mut Vetor)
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

fn nos() -> MutexGuard<'static, BTreeMap<u64, Weak<RamNode>>> {
    NOS.lock().expect("mutex dos arquivos em RAM envenenado")
}

fn eu() -> u32 {
    std::process::id()
}

fn entra(donos: &mut Vetor, pid: u32) {
    // SAFETY: o vetor de donos é de u32.
    if !unsafe { donos.fatia::<u32>() }.contains(&pid) {
        donos.empurra(pid).expect("memoria comum");
    }
}

fn sai(donos: &mut Vetor, vale: impl Fn(u32) -> bool) {
    let mut i = donos.len();
    while i > 0 {
        i -= 1;
        // SAFETY: idem; `i` dentro do vetor.
        if !vale(unsafe { donos.fatia::<u32>() }[i]) {
            donos.remove::<u32>(i);
        }
    }
}

/// Entrega a seção a todos os processos da árvore.
fn distribui(sec: &Section, copias: &mut Vetor) {
    let mut pids = arvore::pids();
    if !pids.contains(&eu()) {
        pids.push(eu());
    }
    for pid in pids {
        if let Some(h) = sec.entrega_a(pid) {
            copias.empurra((pid, h)).expect("memoria comum");
        }
    }
}

/// Solta o segmento: fecha a seção em cada processo. Com a trava tomada.
fn solta_seg(s: &mut Seg) {
    if s.id == 0 {
        return;
    }
    let vivos = arvore::pids();
    // SAFETY: o vetor de cópias é de (pid, handle).
    for &(pid, h) in unsafe { s.copias.fatia::<(u32, u32)>() }.iter() {
        if pid == eu() || vivos.contains(&pid) {
            section::fecha_em(pid, h);
        }
    }
    s.copias.solta::<(u32, u32)>();
    *s = Seg {
        id: 0,
        com: 0,
        copias: Vetor::VAZIO,
    };
}

/// Outro processo também tem o arquivo: um segmento dele não pode ser trocado nem solto, ou o
/// mapeamento de lá ficaria olhando a seção velha. Zera-se no lugar.
fn partilhado(n: &No) -> bool {
    n.donos.len() > 1
}

/// Zera [a, b) do segmento `i` (dentro do que está commitado) e devolve as páginas físicas.
fn zera(n: &mut No, l: &mut Vec<Option<Local>>, i: usize, a: u64, b: u64) -> Result<(), i64> {
    // SAFETY: vetor de Seg; `i` existe.
    let com = (unsafe { n.segs.fatia::<Seg>() })[i].com;
    let (a, b) = (a.min(com), b.min(com));
    if a < b {
        let v = local(n, l, i)?.view;
        // SAFETY: [a, b) está commitado na view do segmento.
        unsafe { std::ptr::write_bytes((v + a) as *mut u8, 0, (b - a) as usize) };
        section::descarta(v + a, b - a);
    }
    Ok(())
}

/// Apaga o arquivo se ninguém mais o nomeia nem o tem aberto. Com a trava tomada.
fn talvez_apaga(no: u64) {
    // SAFETY: nó vivo (está em `todos`).
    let n = unsafe { &mut *(no as *mut No) };
    if n.nomes != 0 || n.donos.len() != 0 {
        return;
    }
    // SAFETY: o vetor de segmentos é de Seg.
    for s in unsafe { n.segs.fatia::<Seg>() } {
        solta_seg(s);
    }
    n.segs.solta::<Seg>();
    n.donos.solta::<u32>();
    n.alvo.solta::<u8>();
    let t = todos();
    // SAFETY: o vetor de nós é de u64.
    if let Some(i) = unsafe { t.fatia::<u64>() }.iter().position(|&x| x == no) {
        t.remove::<u64>(i);
    }
    comum::solta(no, size_of::<No>());
}

/// Tira os donos que morreram sem avisar (SIGKILL) e apaga o que sobrou sem ninguém.
pub fn varre() {
    let _t = comum::trava();
    let mut vivos = arvore::pids();
    vivos.push(eu());
    // SAFETY: o vetor de nós é de u64; a cópia permite apagar durante o laço.
    let lista = unsafe { todos().fatia::<u64>() }.to_vec();
    for no in lista {
        // SAFETY: nó da lista.
        sai(&mut unsafe { &mut *(no as *mut No) }.donos, |p| {
            // 0: um descritor a caminho por `SCM_RIGHTS`.
            p == 0 || vivos.contains(&p)
        });
        talvez_apaga(no);
    }
}

/// No pai, logo depois do fork e ainda na trava: o filho passa a segurar o que herdou (arquivos
/// abertos, seções e posições). Os handles herdados têm no filho o mesmo valor que têm aqui.
pub fn pro_filho(filho: u32) {
    let _t = comum::trava();
    let abertos: Vec<u64> = nos()
        .iter()
        .filter(|(_, w)| w.strong_count() > 0)
        .map(|(&no, _)| no)
        .collect();
    // SAFETY: o vetor de nós é de u64.
    for &no in unsafe { todos().fatia::<u64>() }.iter() {
        // SAFETY: nó da lista.
        let n = unsafe { &mut *(no as *mut No) };
        // Um processo morto pode ter tido o mesmo pid.
        sai(&mut n.donos, |p| p != filho);
        if abertos.contains(&no) {
            entra(&mut n.donos, filho);
        }
        // SAFETY: vetor de Seg.
        for s in unsafe { n.segs.fatia::<Seg>() } {
            let mut i = s.copias.len();
            while i > 0 {
                i -= 1;
                // SAFETY: vetor de (pid, handle).
                if unsafe { s.copias.fatia::<(u32, u32)>() }[i].0 == filho {
                    s.copias.remove::<(u32, u32)>(i);
                }
            }
            // SAFETY: idem.
            let meu = unsafe { s.copias.fatia::<(u32, u32)>() }
                .iter()
                .find(|c| c.0 == eu())
                .map(|c| c.1);
            if let Some(h) = meu {
                s.copias.empurra((filho, h)).expect("memoria comum");
            }
        }
    }
    cursor::pro_filho(filho);
}

static PROXIMO: AtomicU64 = AtomicU64::new(1);

/// Número único na árvore (inodes e segmentos).
fn novo_id() -> u64 {
    (u64::from(eu()) << 32) | PROXIMO.fetch_add(1, Ordering::Relaxed)
}

/// Divide [off, off+n) pelos segmentos: (índice, deslocamento dentro do segmento, bytes).
fn pedacos(passo: u64, off: u64, n: u64) -> impl Iterator<Item = (usize, u64, u64)> {
    let mut pos = off;
    let fim = off + n;
    std::iter::from_fn(move || {
        if pos >= fim {
            return None;
        }
        let i = pos / passo;
        let dentro = pos % passo;
        let take = (passo - dentro).min(fim - pos);
        pos += take;
        Some((i as usize, dentro, take))
    })
}

/// Segmento `i` (que existe) como este processo o vê, abrindo-o na primeira vez.
fn local<'a>(n: &mut No, l: &'a mut Vec<Option<Local>>, i: usize) -> Result<&'a Local, i64> {
    // SAFETY: vetor de Seg; `i` existe.
    let s = unsafe { n.segs.fatia::<Seg>() }[i];
    if l.len() <= i {
        l.resize_with(i + 1, || None);
    }
    if l[i].as_ref().is_none_or(|x| x.id != s.id) {
        // SAFETY: vetor de (pid, handle).
        let h = unsafe { s.copias.fatia::<(u32, u32)>() }
            .iter()
            .find(|c| c.0 == eu())
            .ok_or(-ENOMEM)?
            .1;
        let sec = section::duplica_local(h)?;
        let View { base, .. } = section::map(&sec, 0, n.passo, PAGE_READWRITE, None)?;
        l[i] = Some(Local {
            id: s.id,
            sec: Arc::new(sec),
            view: base,
        });
    }
    Ok(l[i].as_ref().expect("segmento aberto acima"))
}

/// Cria o segmento `i`, se for buraco.
fn cria_seg(n: &mut No, i: usize) -> Result<(), i64> {
    // SAFETY: vetor de Seg; `i` existe.
    let s = &mut unsafe { n.segs.fatia::<Seg>() }[i];
    if s.id != 0 {
        return Ok(());
    }
    let sec = section::create_reserve(n.passo)?;
    distribui(&sec, &mut s.copias);
    s.id = novo_id();
    s.com = 0;
    Ok(())
}

/// Commit até `ate` bytes do segmento (nunca reduz).
fn commita(n: &mut No, l: &mut Vec<Option<Local>>, i: usize, ate: u64) -> Result<(), i64> {
    let view = local(n, l, i)?.view;
    // SAFETY: vetor de Seg; `i` existe.
    let s = &mut unsafe { n.segs.fatia::<Seg>() }[i];
    if ate > s.com {
        section::commit(view + s.com, ate - s.com)?;
        s.com = ate;
    }
    Ok(())
}

/// Troca o segmento `i` por um com só os `fica` primeiros bytes.
fn refaz_segmento(n: &mut No, l: &mut Vec<Option<Local>>, i: usize, fica: u64) -> Result<(), i64> {
    local(n, l, i)?;
    let velho = l[i].take().expect("segmento aberto");
    // SAFETY: vetor de Seg; `i` existe.
    let mut antigo = unsafe { n.segs.fatia::<Seg>() }[i];
    // SAFETY: idem.
    (unsafe { n.segs.fatia::<Seg>() })[i] = Seg {
        id: 0,
        com: 0,
        copias: Vetor::VAZIO,
    };
    cria_seg(n, i)?;
    commita(n, l, i, fica.next_multiple_of(PAGE))?;
    let novo = local(n, l, i)?.view;
    // SAFETY: [0, fica) está commitado nos dois segmentos, que são distintos.
    unsafe {
        std::ptr::copy_nonoverlapping(velho.view as *const u8, novo as *mut u8, fica as usize);
    }
    solta_seg(&mut antigo);
    Ok(())
}

/// Mantém só os `fica` primeiros bytes do segmento `i`. O commit de uma seção só volta quando ela
/// é fechada: se há o que devolver, o começo é copiado para um segmento novo.
fn corta_segmento(n: &mut No, l: &mut Vec<Option<Local>>, i: usize, fica: u64) -> Result<(), i64> {
    let paginas = fica.next_multiple_of(PAGE);
    // SAFETY: vetor de Seg; `i` existe.
    let com = unsafe { n.segs.fatia::<Seg>() }[i].com;
    // Só compensa copiar se a sobra passa de um grão. As views de quem mapeou o arquivo não
    // passam do fim dele: `mm` as refaz depois da syscall.
    if com >= paginas + GRAN && !partilhado(n) {
        refaz_segmento(n, l, i, fica)?;
    } else if com > fica {
        zera(n, l, i, fica, com)?;
    }
    Ok(())
}

impl RamNode {
    pub fn new() -> Arc<RamNode> {
        RamNode::cria(S_IFREG | 0o644, passo_configurado())
    }

    /// Arquivo, diretório ou link, conforme o tipo em `mode`. Sem nome ainda.
    pub fn novo(mode: u32) -> Arc<RamNode> {
        RamNode::cria(mode, passo_configurado())
    }

    #[cfg(test)]
    fn com_passo(passo: u64) -> Arc<RamNode> {
        RamNode::cria(S_IFREG | 0o644, passo)
    }

    fn cria(mode: u32, passo: u64) -> Arc<RamNode> {
        let _t = comum::trava();
        let no = comum::aloca(size_of::<No>()).expect("memoria comum do temp FS esgotada");
        let ino = novo_id();
        // SAFETY: bloco novo, zerado (vetores vazios).
        unsafe {
            let n = &mut *(no as *mut No);
            n.ino = ino;
            n.attr = Attr::novo(mode);
            n.passo = passo;
            // Só um memfd que pede aceita selos.
            n.selos = SELO_SELAR;
        }
        todos().empurra(no).expect("memoria comum");
        RamNode::local(no, ino)
    }

    fn local(no: u64, ino: u64) -> Arc<RamNode> {
        // SAFETY: nó vivo; quem chama tem a trava.
        entra(&mut unsafe { &mut *(no as *mut No) }.donos, eu());
        let r = Arc::new(RamNode {
            no,
            meta: Meta::de(ino, no + std::mem::offset_of!(No, attr) as u64),
            local: Mutex::default(),
        });
        nos().insert(no, Arc::downgrade(&r));
        r
    }

    /// O arquivo do endereço `no`, que o espaço de nomes guarda. Com a trava tomada.
    fn abre(no: u64) -> Arc<RamNode> {
        let aberto = nos().get(&no).and_then(Weak::upgrade);
        // SAFETY: o nó está no espaço de nomes.
        aberto.unwrap_or_else(|| RamNode::local(no, unsafe { (*(no as *const No)).ino }))
    }

    /// Um descritor a caminho de outro processo (`SCM_RIGHTS`) mantém o arquivo.
    pub fn em_voo(&self) -> u64 {
        self.com(|n, _| n.donos.empurra(0u32).expect("memoria comum"));
        self.no
    }

    /// Quantos processos têm o arquivo aberto ou mapeado (o `em_voo` não conta).
    pub fn donos_externos(no: u64) -> usize {
        let _t = comum::trava();
        // SAFETY: o nó vive enquanto alguém o mantém em voo.
        let donos = &unsafe { &*(no as *const No) }.donos;
        // SAFETY: vetor de u32.
        unsafe { donos.fatia::<u32>() }
            .iter()
            .filter(|&&p| p != 0)
            .count()
    }

    /// Abre o arquivo do endereço `no` sem tirar o que o mantém (o `em_voo`).
    pub fn segura(no: u64) -> Arc<RamNode> {
        let _t = comum::trava();
        // SAFETY: o nó vive enquanto alguém o mantém em voo.
        entra(&mut unsafe { &mut *(no as *mut No) }.donos, eu());
        RamNode::abre(no)
    }

    /// Larga o que `em_voo` mantinha; o arquivo some quando ninguém mais o tem.
    pub fn larga_em_voo(no: u64) {
        let _t = comum::trava();
        // SAFETY: o nó vive enquanto alguém o mantém em voo.
        let donos = &mut unsafe { &mut *(no as *mut No) }.donos;
        // SAFETY: vetor de u32.
        if let Some(i) = unsafe { donos.fatia::<u32>() }.iter().position(|&p| p == 0) {
            donos.remove::<u32>(i);
        }
        talvez_apaga(no);
    }

    /// O arquivo de um descritor que chegou.
    pub fn recebe(no: u64) -> Arc<RamNode> {
        let _t = comum::trava();
        // SAFETY: o nó vive enquanto o descritor a caminho constar nos donos.
        let donos = &mut unsafe { &mut *(no as *mut No) }.donos;
        entra(donos, eu());
        let r = RamNode::abre(no);
        // SAFETY: vetor de u32.
        if let Some(i) = unsafe { donos.fatia::<u32>() }.iter().position(|&p| p == 0) {
            donos.remove::<u32>(i);
        }
        r
    }

    /// Roda `f` com o nó e os segmentos deste processo, na trava da árvore.
    fn com<R>(&self, f: impl FnOnce(&mut No, &mut Vec<Option<Local>>) -> R) -> R {
        let _t = comum::trava();
        let mut local = self
            .local
            .lock()
            .expect("mutex de arquivo em RAM envenenado");
        // SAFETY: o nó vive enquanto este processo constar nos donos.
        f(unsafe { &mut *(self.no as *mut No) }, &mut local)
    }

    /// Um nome a mais ou a menos (o espaço de nomes). Com a trava tomada.
    fn nomeia(&self, mais: bool) {
        self.com(|n, _| {
            n.nomes = if mais { n.nomes + 1 } else { n.nomes - 1 };
        });
    }

    /// Alvo do link simbólico.
    pub fn alvo(&self) -> String {
        // SAFETY: o vetor do alvo é de bytes.
        self.com(|n, _| String::from_utf8_lossy(unsafe { n.alvo.fatia::<u8>() }).into_owned())
    }

    pub fn define_alvo(&self, alvo: &str) {
        self.com(|n, _| {
            for &b in alvo.as_bytes() {
                n.alvo.empurra(b).expect("memoria comum");
            }
        });
    }

    pub fn selos(&self) -> u32 {
        self.com(|n, _| n.selos)
    }

    pub fn define_selos(&self, selos: u32) {
        self.com(|n, _| n.selos = selos);
    }

    /// Os selos proíbem mapear o arquivo compartilhado e gravável?
    pub fn selado_para_escrita(&self) -> bool {
        self.selos() & (SELO_ESCREVER | SELO_ESCRITA_FUTURA) != 0
    }

    /// Tamanho do arquivo em bytes.
    pub fn size(&self) -> u64 {
        self.com(|n, _| n.len)
    }

    /// Copia até `buf.len()` bytes a partir de `off`, limitado ao tamanho do arquivo.
    pub fn read_at(&self, off: u64, buf: &mut [u8]) -> usize {
        self.com(|no, l| {
            if off >= no.len {
                return 0;
            }
            let n = buf.len().min((no.len - off) as usize);
            let mut feito = 0usize;
            for (i, dentro, take) in pedacos(no.passo, off, n as u64) {
                let out = &mut buf[feito..feito + take as usize];
                feito += take as usize;
                let mut copia = 0usize;
                // SAFETY: vetor de Seg.
                let s = unsafe { no.segs.fatia::<Seg>() }.get(i).copied();
                if let Some(s) = s.filter(|s| s.id != 0)
                    && let Ok(v) = local(no, l, i).map(|x| x.view)
                {
                    // Só o trecho commitado é lido; o resto é zero.
                    copia = s.com.saturating_sub(dentro).min(take) as usize;
                    // SAFETY: [dentro, dentro+copia) está commitado na view do segmento.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            (v + dentro) as *const u8,
                            out.as_mut_ptr(),
                            copia,
                        );
                    }
                }
                out[copia..].fill(0);
            }
            n
        })
    }

    /// Garante que o índice alcança a posição `i`.
    fn alcanca(n: &mut No, i: u64) -> Result<(), i64> {
        if i >= MAX_SEGMENTOS {
            return Err(-ENOMEM);
        }
        while n.segs.len() <= i as usize {
            let vazio = Seg {
                id: 0,
                com: 0,
                copias: Vetor::VAZIO,
            };
            n.segs.empurra(vazio).ok_or(-ENOMEM)?;
        }
        Ok(())
    }

    /// Grava `data` em `off`, estendendo o arquivo se preciso (o buraco fica com zeros).
    pub fn write_at(&self, off: u64, data: &[u8]) -> Result<usize, i64> {
        let end = off.checked_add(data.len() as u64).ok_or(-ENOMEM)?;
        self.meta.tocado();
        self.com(|n, l| {
            if n.selos & (SELO_ESCREVER | SELO_ESCRITA_FUTURA) != 0
                || end > n.len && n.selos & SELO_CRESCER != 0
            {
                return Err(-EPERM);
            }
            if !data.is_empty() {
                Self::alcanca(n, (end - 1) / n.passo)?;
                // Toda a memória é obtida antes de gravar: a falha não deixa escrita pela metade.
                for (i, dentro, take) in pedacos(n.passo, off, data.len() as u64) {
                    cria_seg(n, i)?;
                    // Commit em múltiplos de 64 KB (menos chamadas); na página exata quando
                    // mapeado ou no começo do segmento, para arquivo pequeno não cobrar 64 KB.
                    let mapeado = Arc::strong_count(&local(n, l, i)?.sec) > 1;
                    let pequeno = dentro + take <= GRAN;
                    let grao = if pequeno || mapeado { PAGE } else { GRAN };
                    commita(n, l, i, (dentro + take).next_multiple_of(grao).min(n.passo))?;
                }
            }
            let mut feito = 0usize;
            for (i, dentro, take) in pedacos(n.passo, off, data.len() as u64) {
                let src = &data[feito..feito + take as usize];
                feito += take as usize;
                let v = local(n, l, i)?.view;
                // SAFETY: [dentro, dentro+take) foi commitado acima na view do segmento. `src`
                // pode ser um mapeamento do próprio arquivo, por isso `copy`.
                unsafe {
                    std::ptr::copy(src.as_ptr(), (v + dentro) as *mut u8, src.len());
                }
            }
            n.len = n.len.max(end);
            Ok(data.len())
        })
    }

    /// Define o tamanho: encolhe (devolvendo a memória cortada) ou estende com zeros. Como no
    /// Linux, o que fica além do fim deixa de existir mesmo para quem tem o arquivo mapeado.
    pub fn set_len(&self, new_len: u64) -> Result<(), i64> {
        self.meta.tocado();
        self.com(|n, l| {
            if new_len < n.len && n.selos & SELO_ENCOLHER != 0
                || new_len > n.len && n.selos & SELO_CRESCER != 0
            {
                return Err(-EPERM);
            }
            if new_len < n.len {
                for i in (new_len / n.passo) as usize..n.segs.len() {
                    // SAFETY: vetor de Seg.
                    if unsafe { n.segs.fatia::<Seg>() }[i].id == 0 {
                        continue;
                    }
                    let ini = i as u64 * n.passo;
                    if ini >= new_len && !partilhado(n) {
                        // SAFETY: idem.
                        solta_seg(&mut unsafe { n.segs.fatia::<Seg>() }[i]);
                        if let Some(x) = l.get_mut(i) {
                            *x = None;
                        }
                    } else {
                        corta_segmento(n, l, i, new_len.saturating_sub(ini))?;
                    }
                }
                // SAFETY: idem.
                while unsafe { n.segs.fatia::<Seg>() }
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
    pub fn fura(&self, off: u64, n: u64) -> Result<(), i64> {
        self.meta.tocado();
        self.com(|no, l| {
            let len = no.len;
            let fim = off.saturating_add(n).min(len);
            if off >= fim {
                return Ok(());
            }
            for i in (off / no.passo) as usize..no.segs.len() {
                let ini = i as u64 * no.passo;
                if ini >= fim {
                    break;
                }
                // SAFETY: vetor de Seg.
                let s = unsafe { no.segs.fatia::<Seg>() }[i];
                if s.id == 0 {
                    continue;
                }
                if off <= ini && fim >= (ini + no.passo).min(len) && !partilhado(no) {
                    // SAFETY: idem.
                    solta_seg(&mut unsafe { no.segs.fatia::<Seg>() }[i]);
                    if let Some(x) = l.get_mut(i) {
                        *x = None;
                    }
                    continue;
                }
                zera(no, l, i, off.saturating_sub(ini), fim - ini)?;
            }
            Ok(())
        })
    }

    /// Seção e deslocamento que mostram o arquivo a partir de `off` (múltiplo de página), e quantos
    /// bytes de endereço seguem nela. `None`: além do fim do arquivo.
    pub fn trecho(&self, off: u64) -> Result<Option<(Arc<Section>, u64, u64)>, i64> {
        self.com(|n, l| {
            if off >= n.len {
                return Ok(None);
            }
            let (i, dentro) = (off / n.passo, off % n.passo);
            Self::alcanca(n, i)?;
            let usado = (n.len - i * n.passo).min(n.passo).next_multiple_of(PAGE);
            let i = i as usize;
            cria_seg(n, i)?;
            commita(n, l, i, usado)?;
            Ok(Some((
                Arc::clone(&local(n, l, i)?.sec),
                dentro,
                usado - dentro,
            )))
        })
    }

    /// Uma view de `len` bytes em `off` sobre `sec` ainda mostra este arquivo?
    pub fn mostra(&self, off: u64, len: u64, sec: &Arc<Section>) -> bool {
        self.com(|n, l| {
            let i = (off / n.passo) as usize;
            // SAFETY: vetor de Seg.
            let atual = unsafe { n.segs.fatia::<Seg>() }.get(i).map_or(0, |s| s.id);
            off + len <= n.len.next_multiple_of(PAGE)
                && matches!(l.get(i), Some(Some(x)) if x.id == atual && Arc::ptr_eq(&x.sec, sec))
        })
    }
}

impl Drop for RamNode {
    fn drop(&mut self) {
        let _t = comum::trava();
        let mut mapa = nos();
        // Outro `RamNode` do mesmo arquivo pode ter nascido enquanto este morria.
        if mapa.get(&self.no).is_some_and(|w| w.strong_count() > 0) {
            return;
        }
        mapa.remove(&self.no);
        drop(mapa);
        // SAFETY: nó vivo: este processo ainda consta nos donos.
        sai(&mut unsafe { &mut *(self.no as *mut No) }.donos, |p| {
            p != eu()
        });
        talvez_apaga(self.no);
    }
}

#[cfg(test)]
mod testes {
    use super::*;
    use crate::mm::{self, PROT_READ};
    use crate::section;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, PAGE_NOACCESS, PAGE_READONLY};

    /// Passos usados nos testes: o menor possível (muitas emendas), um médio e o padrão.
    const PASSOS: [u64; 3] = [GRAN, 3 * GRAN, PASSO_PADRAO];

    fn padrao(n: usize, semente: u8) -> Vec<u8> {
        (0..n)
            .map(|i| (i % 251) as u8 ^ semente.wrapping_add((i >> 12) as u8))
            .collect()
    }

    fn le(n: &RamNode, off: u64, len: usize) -> Vec<u8> {
        let mut v = vec![0xEE; len];
        let lidos = n.read_at(off, &mut v);
        v.truncate(lidos);
        v
    }

    /// # Safety
    /// [addr, addr+len) precisa estar mapeado e legível enquanto a fatia for usada.
    unsafe fn mem<'a>(addr: u64, len: usize) -> &'a mut [u8] {
        mm::toca(addr, len);
        // SAFETY: garantido por quem chama.
        unsafe { std::slice::from_raw_parts_mut(addr as *mut u8, len) }
    }

    fn trava() -> std::sync::MutexGuard<'static, ()> {
        mm::tests::TRAVA.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A página em `addr` existe (acesso permitido) ou falharia.
    fn acessivel(addr: u64) -> bool {
        mm::acompanha();
        let mut ok = false;
        section::regioes(addr, PAGE, |_, _, info| {
            ok = info.State == MEM_COMMIT && info.Protect != PAGE_NOACCESS;
            Ok(())
        })
        .expect("VirtualQuery");
        ok
    }

    #[test]
    fn pagina_inteira_alem_do_fim_nao_e_acessivel() {
        let _t = trava();
        for passo in PASSOS {
            let n = RamNode::com_passo(passo);
            // Escrita grande: o loader commita em grãos de 64 KB, além do fim.
            let dados = padrao(68 << 10, 5);
            n.write_at(0, &dados).unwrap();
            let m = mm::mapeia_no(&n, 0, 1 << 20);
            let confere = |tam: u64| {
                let fim = tam.next_multiple_of(PAGE);
                assert!(acessivel(m + fim - PAGE), "passo={passo} tam={tam}");
                assert!(!acessivel(m + fim), "passo={passo} tam={tam}");
            };
            confere(68 << 10);
            // Corte pequeno dentro do mesmo segmento.
            n.set_len((60 << 10) + 1).unwrap();
            mm::acompanha();
            confere((60 << 10) + 1);
            assert_eq!(le(&n, 0, (60 << 10) + 1), &dados[..(60 << 10) + 1]);
            // mprotect não cria páginas além do fim, e vale para as que aparecem depois.
            assert_eq!(mm::mprotect(m, 1 << 20, PROT_READ), 0);
            confere((60 << 10) + 1);
            n.set_len(80 << 10).unwrap();
            mm::acompanha();
            confere(80 << 10);
            let mut protecao = 0;
            section::regioes(m + (72 << 10), PAGE, |_, _, info| {
                protecao = info.Protect;
                Ok(())
            })
            .unwrap();
            assert_eq!(protecao, PAGE_READONLY, "passo={passo}");
        }
    }

    #[test]
    fn passo_aceita_unidades_e_arredonda() {
        assert_eq!(le_passo("mb:8"), Some(8 << 20));
        assert_eq!(le_passo("gb:1"), Some(1 << 30));
        assert_eq!(le_passo("kb:1"), Some(GRAN));
        for ruim in ["", "8", "mb:0", "mb:x", "tb:1", "gb:999999999"] {
            assert_eq!(le_passo(ruim), None, "{ruim}");
        }
    }

    #[test]
    fn escrita_atravessa_segmentos_e_buraco_le_zeros() {
        for passo in PASSOS {
            let n = RamNode::com_passo(passo);
            let dados = padrao(500 << 10, 7);
            assert_eq!(n.write_at(300 << 10, &dados), Ok(dados.len()));
            assert_eq!(n.size(), (300 << 10) + dados.len() as u64);
            assert_eq!(le(&n, 300 << 10, dados.len()), dados, "passo={passo}");
            assert!(le(&n, 0, 300 << 10).iter().all(|&b| b == 0));
            assert!(le(&n, n.size(), 10).is_empty());
        }
    }

    #[test]
    fn set_len_encolhe_zerando_e_estende_com_zeros() {
        for passo in PASSOS {
            let n = RamNode::com_passo(passo);
            n.write_at(0, &padrao(500 << 10, 3)).unwrap();
            n.set_len(70_000).unwrap();
            mm::acompanha();
            n.set_len(500 << 10).unwrap();
            mm::acompanha();
            assert_eq!(le(&n, 0, 70_000), padrao(70_000, 3));
            let resto = le(&n, 70_000, (500 << 10) - 70_000);
            assert!(resto.iter().all(|&b| b == 0), "passo={passo}");
        }
    }

    #[test]
    fn crescer_nao_move_nem_recria_o_que_ja_existe() {
        let n = RamNode::com_passo(GRAN);
        n.write_at(0, &[1u8; 4]).unwrap();
        let antes = n.com(|no, l| local(no, l, 0).map(|x| x.view));
        for i in 1..200u64 {
            n.write_at(i * GRAN, &[2u8; 4]).unwrap();
        }
        assert_eq!(n.com(|no, l| local(no, l, 0).map(|x| x.view)), antes);
        assert_eq!(n.com(|no, _| no.segs.len()), 200);
    }

    #[test]
    fn mapa_continuo_acompanha_o_crescimento_do_arquivo() {
        let _t = trava();
        for passo in PASSOS {
            let n = RamNode::com_passo(passo);
            n.write_at(0, &padrao(1000, 1)).unwrap();
            // Faixa de 1 MB sobre um arquivo de 1000 bytes.
            let m = mm::mapeia_no(&n, 0, 1 << 20);
            // SAFETY: a página 0 está dentro do arquivo, logo commitada.
            assert_eq!(unsafe { mem(m, 1000) }, padrao(1000, 1));
            // Cresce por write: o mesmo ponteiro enxerga os dados novos.
            let novo = padrao(700 << 10, 9);
            n.write_at(1000, &novo).unwrap();
            // SAFETY: [0, tamanho do arquivo) está commitado nos segmentos mapeados.
            let faixa = unsafe { mem(m, 1000 + novo.len()) };
            assert_eq!(&faixa[1000..], &novo[..], "passo={passo}");
            // Escrita pelo ponteiro aparece no read.
            faixa[600 << 10] = 0x5A;
            assert_eq!(le(&n, 600 << 10, 1), [0x5A]);
            // Cresce por ftruncate: a área nova é acessível, zerada e gravável.
            n.set_len(1 << 20).unwrap();
            mm::acompanha();
            // SAFETY: o arquivo tem agora o tamanho da faixa mapeada.
            let tudo = unsafe { mem(m, 1 << 20) };
            assert!(tudo[1000 + novo.len()..].iter().all(|&b| b == 0));
            tudo[(1 << 20) - 1] = 7;
            assert_eq!(le(&n, (1 << 20) - 1, 1), [7]);
            // Encolhe e volta: o mesmo ponteiro vê zeros.
            n.set_len(10).unwrap();
            mm::acompanha();
            n.set_len(1 << 20).unwrap();
            mm::acompanha();
            // SAFETY: mesma faixa de antes, ainda mapeada.
            assert!(unsafe { mem(m, 1 << 20) }[10..].iter().all(|&b| b == 0));
            n.write_at(900 << 10, b"depois").unwrap();
            // SAFETY: idem.
            assert_eq!(&unsafe { mem(m, 1 << 20) }[900 << 10..][..6], b"depois");
            assert_eq!(mm::munmap(m, 1 << 20), 0);
        }
    }

    #[test]
    fn mapa_com_deslocamento_fora_de_64k() {
        let _t = trava();
        let n = RamNode::com_passo(GRAN);
        let dados = padrao(400 << 10, 4);
        n.write_at(0, &dados).unwrap();
        let off = GRAN * 2 + PAGE;
        let m = mm::mapeia_no(&n, off, 200 << 10);
        // SAFETY: faixa mapeada e dentro do arquivo.
        let visto = unsafe { mem(m, 200 << 10) };
        assert_eq!(visto, &dados[off as usize..][..200 << 10]);
        assert_eq!(m % PAGE, 0);
    }

    #[test]
    fn truncar_solta_segmentos_mapeados_e_crescer_os_repoe() {
        let _t = trava();
        for passo in PASSOS {
            let n = RamNode::com_passo(passo);
            n.write_at(0, &padrao(300 << 10, 2)).unwrap();
            let m = mm::mapeia_no(&n, 0, 1 << 20);
            n.set_len(0).unwrap();
            mm::acompanha();
            assert_eq!(n.com(|no, _| no.segs.len()), 0, "nada sobra no índice");
            assert!(!acessivel(m), "nem no mapa");
            n.write_at(0, &padrao(300 << 10, 8)).unwrap();
            // SAFETY: faixa mapeada; o arquivo voltou a 300 KB.
            assert_eq!(unsafe { mem(m, 300 << 10) }, padrao(300 << 10, 8));
            // Corte no meio de um segmento: o começo continua no mesmo ponteiro.
            n.set_len(5000).unwrap();
            mm::acompanha();
            // SAFETY: [0, 5000) está dentro do arquivo.
            assert_eq!(unsafe { mem(m, 5000) }, padrao(5000, 8));
            n.set_len(1 << 20).unwrap();
            mm::acompanha();
            // SAFETY: o arquivo tem o tamanho da faixa mapeada.
            assert!(unsafe { mem(m, 1 << 20) }[5000..].iter().all(|&b| b == 0));
        }
    }

    #[test]
    fn furar_zera_o_trecho_e_mantem_o_tamanho() {
        let _t = trava();
        for passo in PASSOS {
            let n = RamNode::com_passo(passo);
            let dados = padrao(700 << 10, 5);
            n.write_at(0, &dados).unwrap();
            let m = mm::mapeia_no(&n, 0, 700 << 10);
            n.fura(10_000, 500 << 10).unwrap();
            mm::acompanha();
            let mut esperado = dados.clone();
            esperado[10_000..10_000 + (500 << 10)].fill(0);
            assert_eq!(n.size(), dados.len() as u64);
            assert_eq!(le(&n, 0, dados.len()), esperado, "passo={passo}");
            // SAFETY: faixa mapeada e dentro do arquivo.
            assert_eq!(unsafe { mem(m, 700 << 10) }, &esperado[..]);
            assert_eq!(mm::munmap(m, 700 << 10), 0);
            n.fura(0, 700 << 10).unwrap();
            assert!(
                n.com(|no, _| unsafe { no.segs.fatia::<Seg>() }.iter().all(|s| s.id == 0)),
                "sem mapa, tudo é solto"
            );
        }
    }
}
