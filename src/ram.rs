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
//! Ordem de travas: TABELA de arquivos -> STATE do mm -> este nó. Este nó nunca chama o mm.

use crate::files::{Donos, Meta, S_IFREG};
use crate::mm::PAGE;
use crate::section::{self, GRAN, Pedaco, Section, View};
use crate::sys::errno::{EINVAL, ENOMEM};
use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use windows_sys::Win32::Foundation::{ERROR_USER_MAPPED_FILE, HANDLE};
use windows_sys::Win32::System::Memory::{MEM_COMMIT, PAGE_READWRITE};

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

/// Segmento: seção reservada de `passo` bytes e a view do loader sobre ela.
struct Segmento {
    /// Cada mapeamento do convidado guarda um clone; enquanto houver um, o segmento não é solto.
    sec: Arc<Section>,
    view: u64,
    /// Bytes commitados a partir do início do segmento.
    com: u64,
}

impl Segmento {
    fn novo(passo: u64) -> Result<Segmento, i64> {
        let sec = section::create_reserve(passo)?;
        let View { base, .. } = section::map(&sec, 0, passo, PAGE_READWRITE, None)?;
        Ok(Segmento {
            sec: Arc::new(sec),
            view: base,
            com: 0,
        })
    }

    /// Commit até `ate` bytes do segmento (nunca reduz).
    fn commita(&mut self, ate: u64) -> Result<(), i64> {
        if ate > self.com {
            section::commit(self.view + self.com, ate - self.com)?;
            self.com = ate;
        }
        Ok(())
    }

    fn mapeado(&self) -> bool {
        Arc::strong_count(&self.sec) > 1
    }
}

impl Drop for Segmento {
    fn drop(&mut self) {
        section::unmap(self.view);
    }
}

struct Data {
    /// Índice = deslocamento / passo. `None` é buraco (zeros).
    segs: Vec<Option<Segmento>>,
    /// Tamanho do arquivo, como o convidado vê (`fstat`, `lseek`).
    len: u64,
    /// Mapeamentos vivos, para tirar e repor segmentos neles quando o arquivo muda de tamanho.
    mapas: Vec<Weak<Mapa>>,
}

/// Trecho de um mapeamento de arquivo em RAM que cai num segmento.
struct Parte {
    addr: u64,
    len: u64,
    indice: usize,
    /// Deslocamento dentro do segmento.
    dentro: u64,
    /// Bytes da seção que a view mostra (`len`, menos na última página de um arquivo do disco).
    visivel: u64,
    /// `None`: o arquivo não chega ao segmento e o endereço é um placeholder (acesso falha).
    /// O clone da seção impede que ela pareça sem uso enquanto estiver mapeada.
    sec: Option<Arc<Section>>,
}

/// Views de um mapeamento do convidado, desfeitas quando o último dono as solta.
pub struct Mapa {
    /// Endereço que o convidado recebe.
    pub user: u64,
    /// Proteção Win32 com que as views são criadas.
    prot: u32,
    /// Arquivo do disco por trás do mapeamento; `None` no arquivo em RAM.
    disco: Option<Arc<File>>,
    /// Posto em endereço fixo dentro da arena: o que ele solta volta a ser reserva dela.
    na_arena: bool,
    partes: Mutex<Vec<Parte>>,
    /// Proteções pedidas depois (`mprotect`, `munmap` parcial), refeitas quando uma view é reposta.
    ajustes: Mutex<Vec<(u64, u64, u32)>>,
}

/// Commit e proteção da interseção de [ini, ini+len) com a parte.
fn aplica(p: &Parte, ini: u64, len: u64, prot: u32) -> Result<(), i64> {
    let a = ini.max(p.addr);
    let b = (ini + len).min(p.addr + p.len);
    if a >= b || p.sec.is_none() {
        return Ok(());
    }
    // Só as páginas que já existem: commitar aqui criaria memória além do fim do arquivo. As que
    // surgirem quando o arquivo crescer recebem o ajuste em `reaplica`.
    section::regioes(a, b - a, |x, n, info| {
        if info.State == MEM_COMMIT {
            section::protege(x, n, prot)
        } else {
            Ok(())
        }
    })
}

impl Mapa {
    /// Mapeamento de `len` bytes de um arquivo do disco a partir de `off`. A faixa inteira fica
    /// reservada; o que o arquivo alcança é view dele, e o resto é placeholder (o acesso falha,
    /// no Linux SIGBUS) até o arquivo crescer.
    /// `at` (só com `off` múltiplo de 64 KB) usa um trecho que a arena acabou de liberar.
    pub fn de_disco(
        arquivo: Arc<File>,
        off: u64,
        len: u64,
        prot: u32,
        at: Option<u64>,
    ) -> Result<Arc<Mapa>, i64> {
        let delta = off % GRAN;
        let len = (len + delta).next_multiple_of(PAGE);
        let vazio = Pedaco {
            sec: None,
            off: 0,
            len,
        };
        let addr = section::map_contiguo(&[vazio], prot, at)?[0];
        let tam = tamanho(&arquivo);
        let mapa = Arc::new(Mapa {
            user: addr + delta,
            prot,
            disco: Some(arquivo),
            na_arena: at.is_some(),
            partes: Mutex::new(vec![Parte {
                addr,
                len,
                indice: 0,
                dentro: off - delta,
                visivel: 0,
                sec: None,
            }]),
            ajustes: Mutex::new(Vec::new()),
        });
        mapa.reajusta(tam)?;
        let mut lista = do_disco();
        lista.retain(|m| m.strong_count() > 0);
        lista.push(Arc::downgrade(&mapa));
        Ok(mapa)
    }

    /// Faz a view de um arquivo do disco cobrir o que ele tem com `tam` bytes.
    fn reajusta(&self, tam: u64) -> Result<(), i64> {
        let Some(arquivo) = &self.disco else {
            return Ok(());
        };
        let mut partes = self.partes();
        let mut i = 0;
        while i < partes.len() {
            // Faixa contígua [i, j): a view, se houver, e os placeholders que a seguem.
            let (addr, dentro) = (partes[i].addr, partes[i].dentro);
            let (mut j, mut len, mut visto) = (i, 0, 0);
            while j < partes.len()
                && partes[j].addr == addr + len
                && partes[j].dentro == dentro + len
            {
                if partes[j].sec.is_some() {
                    visto += partes[j].len;
                }
                len += partes[j].len;
                j += 1;
            }
            let util = tam.saturating_sub(dentro).min(len);
            let paginas = util.next_multiple_of(PAGE);
            if paginas == visto {
                i = j;
                continue;
            }
            for p in partes[i..j].iter_mut() {
                if p.sec.take().is_some() {
                    section::esvazia(p.addr);
                }
            }
            if j - i > 1 {
                section::junta(addr, len)?;
            }
            let mut novas = Vec::new();
            if paginas > 0 {
                let sec = section::create_for_file(arquivo.as_raw_handle() as HANDLE, self.prot)?;
                if paginas < len {
                    section::divide(addr, paginas)?;
                }
                section::preenche(addr, &sec, dentro, util, self.prot)?;
                novas.push(Parte {
                    addr,
                    len: paginas,
                    indice: 0,
                    dentro,
                    visivel: util,
                    sec: Some(Arc::new(sec)),
                });
            }
            if paginas < len {
                novas.push(Parte {
                    addr: addr + paginas,
                    len: len - paginas,
                    indice: 0,
                    dentro: dentro + paginas,
                    visivel: 0,
                    sec: None,
                });
            }
            let n = novas.len();
            partes.splice(i..j, novas);
            i += n;
        }
        drop(partes);
        self.reaplica()
    }

    /// Escreve no arquivo o que há de view em [a, b) (msync).
    pub fn grava(&self, a: u64, b: u64) -> Result<(), i64> {
        for p in self.partes().iter().filter(|p| p.sec.is_some()) {
            let (x, y) = (a.max(p.addr), b.min(p.addr + p.len));
            if x < y {
                section::flush(x, y - x)?;
            }
        }
        Ok(())
    }

    /// Arquivo do disco por trás do mapeamento.
    pub fn arquivo(&self) -> Option<&File> {
        self.disco.as_deref()
    }

    fn partes(&self) -> MutexGuard<'_, Vec<Parte>> {
        self.partes.lock().expect("mutex de mapa envenenado")
    }

    /// O mapeamento ainda detém `addr`? Depois de solto, o Windows pode dar o endereço a outro.
    #[cfg(test)]
    pub fn cobre(&self, addr: u64) -> bool {
        self.partes()
            .iter()
            .any(|p| (p.addr..p.addr + p.len).contains(&addr))
    }

    /// Aplica a proteção Win32 `prot` em [addr, addr+len). Em arquivo em RAM ela vale também
    /// para os segmentos que ainda vão aparecer ou ser trocados.
    pub fn protege(&self, addr: u64, len: u64, prot: u32) -> Result<(), i64> {
        let partes = self.partes();
        let mut ajustes = self.ajustes.lock().expect("mutex de ajustes envenenado");
        // Um ajuste novo substitui os que ele cobre por inteiro.
        ajustes.retain(|&(a, n, _)| a < addr || a + n > addr + len);
        ajustes.push((addr, len, prot));
        partes.iter().try_for_each(|p| aplica(p, addr, len, prot))
    }

    /// `munmap` de [a, b): devolve ao sistema os blocos de 64 KB inteiros do trecho (o NT não
    /// solta menos que isso). A view que os cruza é desfeita e o que sobra dela volta ao mesmo
    /// endereço. As bordas que não completam um bloco ficam como estão (o chamador as bloqueia).
    pub fn solta(&self, a: u64, b: u64) -> Result<(), i64> {
        let mut partes = self.partes();
        // Os limites valem para o mapeamento todo: assim nenhuma sobra começa fora de 64 KB.
        let topo = partes.last().map_or(0, |p| p.addr + p.len);
        let de = a.next_multiple_of(GRAN);
        let ate_bloco = if b >= topo { topo } else { b & !(GRAN - 1) };
        let mut i = 0;
        let mut solto: Option<(u64, u64)> = None;
        while i < partes.len() {
            let (addr, fim) = (partes[i].addr, partes[i].addr + partes[i].len);
            let (x, y) = (de.max(addr), ate_bloco.min(fim));
            if x >= y {
                i += 1;
                continue;
            }
            let p = partes.remove(i);
            if p.sec.is_some() {
                section::esvazia(addr);
            }
            if x > addr {
                section::divide(addr, x - addr)?;
            }
            if y < fim {
                section::divide(x, y - x)?;
            }
            section::libera(x);
            solto = Some((solto.map_or(x, |(ini, _)| ini), y));
            for (ini, ate) in [(addr, x), (y, fim)] {
                if ini == ate {
                    continue;
                }
                let dentro = p.dentro + (ini - addr);
                let visivel = p.visivel.saturating_sub(ini - addr).min(ate - ini);
                if let Some(sec) = &p.sec {
                    section::preenche(ini, sec, dentro, visivel, self.prot)?;
                }
                partes.insert(
                    i,
                    Parte {
                        addr: ini,
                        len: ate - ini,
                        indice: p.indice,
                        dentro,
                        visivel,
                        sec: p.sec.clone(),
                    },
                );
                i += 1;
            }
        }
        drop(partes);
        if self.na_arena
            && let Some((x, y)) = solto
        {
            section::reserva_de_volta(x, y - x);
        }
        self.reaplica()
    }

    /// Refaz os ajustes de proteção nas páginas que passaram a existir.
    fn reaplica(&self) -> Result<(), i64> {
        let partes = self.partes();
        let ajustes = self.ajustes.lock().expect("mutex de ajustes envenenado");
        for &(a, n, prot) in ajustes.iter() {
            partes.iter().try_for_each(|p| aplica(p, a, n, prot))?;
        }
        Ok(())
    }

    /// Tira o segmento `indice` do mapeamento, deixando o endereço vazio.
    fn esvazia(&self, indice: usize) {
        for p in self.partes().iter_mut().filter(|p| p.indice == indice) {
            if p.sec.is_some() {
                section::esvazia(p.addr);
                p.sec = None;
            }
        }
    }

    /// Põe o segmento `indice` nas partes vazias, no mesmo endereço de sempre.
    fn preenche(&self, indice: usize, sec: &Arc<Section>) -> Result<(), i64> {
        let mut partes = self.partes();
        let ajustes = self.ajustes.lock().expect("mutex de ajustes envenenado");
        for p in partes.iter_mut().filter(|p| p.indice == indice) {
            if p.sec.is_some() {
                continue;
            }
            section::preenche(p.addr, sec, p.dentro, p.len, self.prot)?;
            p.sec = Some(Arc::clone(sec));
            for &(a, n, prot) in ajustes.iter() {
                aplica(p, a, n, prot)?;
            }
        }
        Ok(())
    }

    /// Índices das partes vazias cujo segmento começa antes de `len`.
    fn vazias(&self, passo: u64, len: u64, saida: &mut Vec<usize>) {
        for p in self.partes().iter() {
            if p.sec.is_none() && (p.indice as u64) * passo < len {
                saida.push(p.indice);
            }
        }
    }
}

impl Drop for Mapa {
    fn drop(&mut self) {
        let partes = self.partes.get_mut().expect("mutex de mapa envenenado");
        for p in partes.iter() {
            if p.sec.is_some() {
                section::unmap(p.addr);
            } else {
                section::libera(p.addr);
            }
        }
        if self.na_arena
            && let (Some(a), Some(b)) = (partes.first(), partes.last())
        {
            section::reserva_de_volta(a.addr, b.addr + b.len - a.addr);
        }
    }
}

/// Mapeamentos de arquivos do disco, para acompanharem o tamanho deles.
static DO_DISCO: Mutex<Vec<Weak<Mapa>>> = Mutex::new(Vec::new());

fn do_disco() -> MutexGuard<'static, Vec<Weak<Mapa>>> {
    DO_DISCO
        .lock()
        .expect("mutex dos mapas do disco envenenado")
}

fn tamanho(f: &File) -> u64 {
    f.metadata().map_or(0, |m| m.len())
}

/// Chamado depois de uma syscall que pode ter mudado o tamanho de um arquivo do disco.
pub fn acompanha_disco() {
    let mapas: Vec<Arc<Mapa>> = do_disco().iter().filter_map(Weak::upgrade).collect();
    for m in mapas {
        let tam = m.arquivo().map_or(0, tamanho);
        if let Err(e) = m.reajusta(tam) {
            eprintln!("[loader] nao consegui ajustar o mapeamento ao arquivo (errno {e})");
        }
    }
}

/// O Windows recusa cortar ou furar um arquivo com view mapeada, e o Linux permite: tira as views,
/// repete a operação e as repõe com o tamanho que o arquivo passou a ter.
pub fn com_disco_solto<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    match op() {
        Err(e) if e.raw_os_error() == Some(ERROR_USER_MAPPED_FILE as i32) => {}
        r => return r,
    }
    let mapas: Vec<Arc<Mapa>> = do_disco().iter().filter_map(Weak::upgrade).collect();
    for m in &mapas {
        m.reajusta(0)
            .map_err(|_| io::Error::from(io::ErrorKind::Other))?;
    }
    let r = op();
    acompanha_disco();
    r
}

/// Mapeamentos ainda vivos (os desfeitos saem da lista).
fn vivos(d: &mut Data) -> Vec<Arc<Mapa>> {
    d.mapas.retain(|m| m.strong_count() > 0);
    d.mapas.iter().filter_map(Weak::upgrade).collect()
}

/// Solta o segmento `i`: sai dos mapeamentos e a memória volta ao sistema.
fn solta_segmento(d: &mut Data, i: usize) {
    for m in vivos(d) {
        m.esvazia(i);
    }
    d.segs[i] = None;
}

pub struct RamNode {
    /// Inode, modo, dono e tempos do arquivo.
    pub meta: Meta,
    /// Donos do flock.
    pub donos: Mutex<Donos>,
    passo: u64,
    d: Mutex<Data>,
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

impl RamNode {
    pub fn new() -> Arc<RamNode> {
        RamNode::com_passo(passo_configurado())
    }

    fn com_passo(passo: u64) -> Arc<RamNode> {
        Arc::new(RamNode {
            meta: Meta::novo(S_IFREG | 0o644),
            donos: Mutex::default(),
            passo,
            d: Mutex::new(Data {
                segs: Vec::new(),
                len: 0,
                mapas: Vec::new(),
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Data> {
        self.d.lock().expect("mutex de arquivo em RAM envenenado")
    }

    /// Tamanho do arquivo em bytes.
    pub fn size(&self) -> u64 {
        self.lock().len
    }

    /// Copia até `buf.len()` bytes a partir de `off`, limitado ao tamanho do arquivo.
    pub fn read_at(&self, off: u64, buf: &mut [u8]) -> usize {
        let d = self.lock();
        if off >= d.len {
            return 0;
        }
        let n = buf.len().min((d.len - off) as usize);
        let mut feito = 0usize;
        for (i, dentro, take) in pedacos(self.passo, off, n as u64) {
            let out = &mut buf[feito..feito + take as usize];
            feito += take as usize;
            let mut copia = 0usize;
            if let Some(Some(s)) = d.segs.get(i) {
                // Só o trecho commitado é lido; o resto é zero.
                copia = s.com.saturating_sub(dentro).min(take) as usize;
                // SAFETY: [dentro, dentro+copia) está commitado na view do segmento.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        (s.view + dentro) as *const u8,
                        out.as_mut_ptr(),
                        copia,
                    );
                }
            }
            out[copia..].fill(0);
        }
        n
    }

    /// Garante que o índice alcança a posição `i`.
    fn alcanca(&self, d: &mut Data, i: u64) -> Result<(), i64> {
        if i >= MAX_SEGMENTOS {
            return Err(-ENOMEM);
        }
        if d.segs.len() <= i as usize {
            d.segs.resize_with(i as usize + 1, || None);
        }
        Ok(())
    }

    /// Repõe nos mapeamentos os segmentos que o arquivo, com tamanho `len`, alcança.
    fn acompanha(&self, d: &mut Data, len: u64) -> Result<(), i64> {
        let mapas = vivos(d);
        let mut faltam = Vec::new();
        for m in &mapas {
            m.vazias(self.passo, len, &mut faltam);
        }
        faltam.sort_unstable();
        faltam.dedup();
        for i in faltam {
            self.alcanca(d, i as u64)?;
            if d.segs[i].is_none() {
                d.segs[i] = Some(Segmento::novo(self.passo)?);
            }
            let s = d.segs[i].as_mut().expect("segmento recem-criado");
            let usado = (len - i as u64 * self.passo).next_multiple_of(PAGE);
            s.commita(usado.min(self.passo))?;
            for m in &mapas {
                m.preenche(i, &s.sec)?;
            }
        }
        Ok(())
    }

    /// Commita nos segmentos mapeados tudo que passou a fazer parte do arquivo em [de, ate).
    fn commita_mapeados(&self, d: &mut Data, de: u64, ate: u64) -> Result<(), i64> {
        if ate <= de {
            return Ok(());
        }
        let primeiro = (de / self.passo) as usize;
        let ultimo = ((ate - 1) / self.passo) as usize;
        for (i, s) in d
            .segs
            .iter_mut()
            .enumerate()
            .take(ultimo + 1)
            .skip(primeiro)
        {
            let Some(s) = s else { continue };
            if s.mapeado() {
                let ini = i as u64 * self.passo;
                s.commita((ate - ini).next_multiple_of(PAGE).min(self.passo))?;
            }
        }
        vivos(d).iter().try_for_each(|m| m.reaplica())
    }

    /// Grava `data` em `off`, estendendo o arquivo se preciso (o buraco fica com zeros).
    pub fn write_at(&self, off: u64, data: &[u8]) -> Result<usize, i64> {
        let end = off.checked_add(data.len() as u64).ok_or(-ENOMEM)?;
        self.meta.tocado();
        let mut d = self.lock();
        if !data.is_empty() {
            self.alcanca(&mut d, (end - 1) / self.passo)?;
            // Toda a memória é obtida antes de gravar: a falha não deixa escrita pela metade.
            for (i, dentro, take) in pedacos(self.passo, off, data.len() as u64) {
                if d.segs[i].is_none() {
                    d.segs[i] = Some(Segmento::novo(self.passo)?);
                }
                let s = d.segs[i].as_mut().expect("segmento recem-criado");
                // Commit em múltiplos de 64 KB (menos chamadas); na página exata quando mapeado ou
                // no começo do segmento, para arquivo pequeno não cobrar 64 KB.
                let pequeno = dentro + take <= GRAN;
                let grao = if pequeno || s.mapeado() { PAGE } else { GRAN };
                s.commita((dentro + take).next_multiple_of(grao).min(self.passo))?;
            }
        }
        if end > d.len {
            let antes = d.len;
            self.acompanha(&mut d, end)?;
            self.commita_mapeados(&mut d, antes, end)?;
        }
        let mut feito = 0usize;
        for (i, dentro, take) in pedacos(self.passo, off, data.len() as u64) {
            let src = &data[feito..feito + take as usize];
            feito += take as usize;
            let s = d.segs[i].as_ref().expect("segmento criado acima");
            // SAFETY: [dentro, dentro+take) foi commitado acima na view do segmento. `src` pode ser
            // um mapeamento do próprio arquivo, por isso `copy` e não `copy_nonoverlapping`.
            unsafe {
                std::ptr::copy(src.as_ptr(), (s.view + dentro) as *mut u8, src.len());
            }
        }
        d.len = d.len.max(end);
        Ok(data.len())
    }

    /// Define o tamanho: encolhe (devolvendo a memória cortada) ou estende com zeros. Como no
    /// Linux, o que fica além do fim deixa de existir mesmo para quem tem o arquivo mapeado.
    pub fn set_len(&self, new_len: u64) -> Result<(), i64> {
        self.meta.tocado();
        let mut d = self.lock();
        let len = d.len;
        if new_len < len {
            for i in (new_len / self.passo) as usize..d.segs.len() {
                if d.segs[i].is_none() {
                    continue;
                }
                let ini = i as u64 * self.passo;
                if ini >= new_len {
                    solta_segmento(&mut d, i);
                } else {
                    self.corta_segmento(&mut d, i, new_len - ini)?;
                }
            }
            while d.segs.last().is_some_and(|s| s.is_none()) {
                d.segs.pop();
            }
        } else {
            self.acompanha(&mut d, new_len)?;
            self.commita_mapeados(&mut d, len, new_len)?;
        }
        d.len = new_len;
        Ok(())
    }

    /// Troca o segmento `i` por um com só os `fica` primeiros bytes, nos mesmos endereços.
    fn refaz_segmento(&self, d: &mut Data, i: usize, fica: u64) -> Result<(), i64> {
        let mut novo = Segmento::novo(self.passo)?;
        novo.commita(fica.next_multiple_of(PAGE))?;
        let velho = d.segs[i].as_ref().expect("segmento existente");
        // SAFETY: [0, fica) está commitado nos dois segmentos, que são distintos.
        unsafe {
            std::ptr::copy_nonoverlapping(
                velho.view as *const u8,
                novo.view as *mut u8,
                fica as usize,
            );
        }
        solta_segmento(d, i);
        for m in vivos(d) {
            m.preenche(i, &novo.sec)?;
        }
        d.segs[i] = Some(novo);
        Ok(())
    }

    /// Mantém só os `fica` primeiros bytes do segmento `i`. O commit de uma seção só volta quando
    /// ela é fechada: se há o que devolver, o começo é copiado para um segmento novo.
    fn corta_segmento(&self, d: &mut Data, i: usize, fica: u64) -> Result<(), i64> {
        let paginas = fica.next_multiple_of(PAGE);
        let s = d.segs[i].as_mut().expect("segmento existente");
        // Mapeado não pode sobrar página nenhuma; sem mapeamento só compensa copiar se a sobra
        // passa de um grão.
        if s.com >= paginas + GRAN || (s.mapeado() && s.com > paginas) {
            self.refaz_segmento(d, i, fica)?;
        } else if s.com > fica {
            // SAFETY: [fica, com) está commitado na view do segmento.
            unsafe {
                std::ptr::write_bytes((s.view + fica) as *mut u8, 0, (s.com - fica) as usize);
            }
        }
        Ok(())
    }

    /// `fallocate(PUNCH_HOLE)`: zera [off, off+n) sem mudar o tamanho e devolve a memória.
    pub fn fura(&self, off: u64, n: u64) -> Result<(), i64> {
        self.meta.tocado();
        let mut d = self.lock();
        let len = d.len;
        let fim = off.saturating_add(n).min(len);
        if off >= fim {
            return Ok(());
        }
        for i in (off / self.passo) as usize..d.segs.len() {
            let ini = i as u64 * self.passo;
            if ini >= fim {
                break;
            }
            if d.segs[i].is_none() {
                continue;
            }
            if off <= ini && fim >= (ini + self.passo).min(len) {
                solta_segmento(&mut d, i);
                continue;
            }
            let s = d.segs[i].as_ref().expect("segmento existente");
            let a = off.saturating_sub(ini).min(s.com);
            let b = (fim - ini).min(s.com);
            // SAFETY: [a, b) está commitado na view do segmento.
            unsafe { std::ptr::write_bytes((s.view + a) as *mut u8, 0, (b - a) as usize) };
            section::descarta(s.view + a, b - a);
        }
        // Onde há mapeamento, o buraco precisa continuar acessível (lendo zeros).
        self.acompanha(&mut d, len)
    }

    /// Mapeia [off, off+len) numa faixa contínua.
    #[cfg(test)]
    fn map(&self, off: u64, len: u64, prot: u32) -> Result<Arc<Mapa>, i64> {
        self.map_em(off, len, prot, None)
    }

    /// Como `map`; `at` (só com `off` múltiplo de 64 KB) usa um trecho que a arena liberou.
    pub fn map_em(&self, off: u64, len: u64, prot: u32, at: Option<u64>) -> Result<Arc<Mapa>, i64> {
        // O NT só começa uma view em múltiplo de 64 KB do arquivo: a sobra à esquerda entra junto.
        let delta = off % GRAN;
        let ini = off - delta;
        let fim = off.checked_add(len).ok_or(-EINVAL)?;
        if len == 0 {
            return Err(-EINVAL);
        }
        if (fim - 1) / self.passo >= MAX_SEGMENTOS {
            return Err(-ENOMEM);
        }
        let mut d = self.lock();
        let tam = d.len;
        // Só os segmentos que o arquivo alcança existem; o resto da faixa fica vazio.
        let mut secs = Vec::new();
        for (i, _, _) in pedacos(self.passo, ini, fim - ini) {
            let base = i as u64 * self.passo;
            if base >= tam {
                secs.push(None);
                continue;
            }
            self.alcanca(&mut d, i as u64)?;
            if d.segs[i].is_none() {
                d.segs[i] = Some(Segmento::novo(self.passo)?);
            }
            let usado = (tam - base).min(self.passo);
            let s = d.segs[i].as_mut().expect("segmento recem-criado");
            s.commita(usado.next_multiple_of(PAGE))?;
            // Sobra de commit por grão de 64 KB: sai antes de o convidado enxergar o segmento.
            if !s.mapeado() && s.com > usado.next_multiple_of(PAGE) {
                self.refaz_segmento(&mut d, i, usado)?;
            }
            let s = d.segs[i].as_ref().expect("segmento mantido");
            secs.push(Some(Arc::clone(&s.sec)));
        }
        let partes: Vec<Pedaco> = pedacos(self.passo, ini, fim - ini)
            .zip(&secs)
            .map(|((_, dentro, take), sec)| Pedaco {
                sec: sec.as_deref(),
                off: dentro,
                len: take.next_multiple_of(PAGE),
            })
            .collect();
        let bases = section::map_contiguo(&partes, prot, at)?;
        let partes: Vec<Parte> = pedacos(self.passo, ini, fim - ini)
            .zip(secs)
            .zip(&bases)
            .map(|(((indice, dentro, take), sec), &addr)| Parte {
                addr,
                len: take.next_multiple_of(PAGE),
                indice,
                dentro,
                visivel: take.next_multiple_of(PAGE),
                sec,
            })
            .collect();
        let mapa = Arc::new(Mapa {
            user: bases[0] + delta,
            prot,
            disco: None,
            na_arena: at.is_some(),
            partes: Mutex::new(partes),
            ajustes: Mutex::new(Vec::new()),
        });
        vivos(&mut d);
        d.mapas.push(Arc::downgrade(&mapa));
        Ok(mapa)
    }
}

#[cfg(test)]
mod testes {
    use super::*;
    use windows_sys::Win32::System::Memory::{PAGE_NOACCESS, PAGE_READONLY};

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
        // SAFETY: garantido por quem chama.
        unsafe { std::slice::from_raw_parts_mut(addr as *mut u8, len) }
    }

    /// A página em `addr` existe (acesso permitido) ou falharia.
    fn acessivel(addr: u64) -> bool {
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
        for passo in PASSOS {
            let n = RamNode::com_passo(passo);
            // Escrita grande: o loader commita em grãos de 64 KB, além do fim.
            let dados = padrao(68 << 10, 5);
            n.write_at(0, &dados).unwrap();
            let m = n.map(0, 1 << 20, PAGE_READWRITE).expect("map");
            let confere = |tam: u64| {
                let fim = tam.next_multiple_of(PAGE);
                assert!(acessivel(m.user + fim - PAGE), "passo={passo} tam={tam}");
                assert!(!acessivel(m.user + fim), "passo={passo} tam={tam}");
            };
            confere(68 << 10);
            // Corte pequeno dentro do mesmo segmento.
            n.set_len((60 << 10) + 1).unwrap();
            confere((60 << 10) + 1);
            assert_eq!(le(&n, 0, (60 << 10) + 1), &dados[..(60 << 10) + 1]);
            // mprotect não cria páginas além do fim, e vale para as que aparecem depois.
            m.protege(m.user, 1 << 20, PAGE_READONLY).expect("protege");
            confere((60 << 10) + 1);
            n.set_len(80 << 10).unwrap();
            confere(80 << 10);
            let mut protecao = 0;
            section::regioes(m.user + (72 << 10), PAGE, |_, _, info| {
                protecao = info.Protect;
                Ok(())
            })
            .unwrap();
            assert_eq!(protecao, PAGE_READONLY, "passo={passo}");
        }
    }

    #[test]
    fn desmapear_um_pedaco_devolve_os_blocos_de_64k() {
        for passo in PASSOS {
            let n = RamNode::com_passo(passo);
            let dados = padrao(1 << 20, 11);
            n.write_at(0, &dados).unwrap();
            let m = n.map(0, 1 << 20, PAGE_READWRITE).expect("map");
            // [100 KB, 500 KB): os blocos inteiros são de 128 KB a 448 KB.
            m.solta(m.user + (100 << 10), m.user + (500 << 10))
                .expect("solta");
            assert!(!m.cobre(m.user + (128 << 10)), "passo={passo}");
            assert!(!m.cobre(m.user + (448 << 10) - PAGE));
            for resta in [0, (128 << 10) - PAGE, 448 << 10, (1 << 20) - PAGE] {
                // SAFETY: fora do trecho solto, dentro do arquivo.
                let visto = unsafe { mem(m.user + resta, PAGE as usize) };
                assert_eq!(visto, &dados[resta as usize..(resta + PAGE) as usize]);
            }
            // O que sobrou continua compartilhado com o arquivo.
            n.write_at(600 << 10, b"depois").unwrap();
            // SAFETY: página mapeada e dentro do arquivo.
            assert_eq!(unsafe { mem(m.user + (600 << 10), 6) }, b"depois");
            // Cortar e crescer com o buraco não volta a ocupar o trecho solto.
            n.set_len(0).unwrap();
            n.set_len(1 << 20).unwrap();
            assert!(!m.cobre(m.user + (128 << 10)), "passo={passo}");
            assert!(!m.cobre(m.user + (448 << 10) - PAGE), "passo={passo}");
            assert!(acessivel(m.user + (600 << 10)));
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
            n.set_len(500 << 10).unwrap();
            assert_eq!(le(&n, 0, 70_000), padrao(70_000, 3));
            let resto = le(&n, 70_000, (500 << 10) - 70_000);
            assert!(resto.iter().all(|&b| b == 0), "passo={passo}");
        }
    }

    #[test]
    fn crescer_nao_move_nem_recria_o_que_ja_existe() {
        let n = RamNode::com_passo(GRAN);
        n.write_at(0, &[1u8; 4]).unwrap();
        let antes = n.lock().segs[0].as_ref().map(|s| s.view);
        for i in 1..200u64 {
            n.write_at(i * GRAN, &[2u8; 4]).unwrap();
        }
        assert_eq!(n.lock().segs[0].as_ref().map(|s| s.view), antes);
        assert_eq!(n.lock().segs.len(), 200);
    }

    #[test]
    fn mapa_continuo_acompanha_o_crescimento_do_arquivo() {
        for passo in PASSOS {
            let n = RamNode::com_passo(passo);
            n.write_at(0, &padrao(1000, 1)).unwrap();
            // Faixa de 1 MB sobre um arquivo de 1000 bytes.
            let m = n.map(0, 1 << 20, PAGE_READWRITE).expect("map");
            // SAFETY: a página 0 está dentro do arquivo, logo commitada.
            assert_eq!(unsafe { mem(m.user, 1000) }, padrao(1000, 1));
            // Cresce por write: o mesmo ponteiro enxerga os dados novos.
            let novo = padrao(700 << 10, 9);
            n.write_at(1000, &novo).unwrap();
            // SAFETY: [0, tamanho do arquivo) está commitado nos segmentos mapeados.
            let faixa = unsafe { mem(m.user, 1000 + novo.len()) };
            assert_eq!(&faixa[1000..], &novo[..], "passo={passo}");
            // Escrita pelo ponteiro aparece no read.
            faixa[600 << 10] = 0x5A;
            assert_eq!(le(&n, 600 << 10, 1), [0x5A]);
            // Cresce por ftruncate: a área nova é acessível, zerada e gravável.
            n.set_len(1 << 20).unwrap();
            // SAFETY: o arquivo tem agora o tamanho da faixa mapeada.
            let tudo = unsafe { mem(m.user, 1 << 20) };
            assert!(tudo[1000 + novo.len()..].iter().all(|&b| b == 0));
            tudo[(1 << 20) - 1] = 7;
            assert_eq!(le(&n, (1 << 20) - 1, 1), [7]);
            // Encolhe e volta: o mesmo ponteiro vê zeros.
            n.set_len(10).unwrap();
            n.set_len(1 << 20).unwrap();
            // SAFETY: mesma faixa de antes, ainda mapeada.
            assert!(
                unsafe { mem(m.user, 1 << 20) }[10..]
                    .iter()
                    .all(|&b| b == 0)
            );
            n.write_at(900 << 10, b"depois").unwrap();
            // SAFETY: idem.
            assert_eq!(
                &unsafe { mem(m.user, 1 << 20) }[900 << 10..][..6],
                b"depois"
            );
            drop(m);
        }
    }

    #[test]
    fn mapa_com_deslocamento_fora_de_64k() {
        let n = RamNode::com_passo(GRAN);
        let dados = padrao(400 << 10, 4);
        n.write_at(0, &dados).unwrap();
        let off = GRAN * 2 + 4096;
        let m = n.map(off, 200 << 10, PAGE_READWRITE).expect("map");
        // SAFETY: faixa mapeada e dentro do arquivo.
        let visto = unsafe { mem(m.user, 200 << 10) };
        assert_eq!(visto, &dados[off as usize..][..200 << 10]);
        assert_eq!(m.user % GRAN, off % GRAN);
    }

    #[test]
    fn truncar_solta_segmentos_mapeados_e_crescer_os_repoe() {
        for passo in PASSOS {
            let n = RamNode::com_passo(passo);
            n.write_at(0, &padrao(300 << 10, 2)).unwrap();
            let m = n.map(0, 1 << 20, PAGE_READWRITE).expect("map");
            n.set_len(0).unwrap();
            assert!(n.lock().segs.is_empty(), "nada sobra no índice");
            assert!(m.partes().iter().all(|p| p.sec.is_none()), "nem no mapa");
            n.write_at(0, &padrao(300 << 10, 8)).unwrap();
            // SAFETY: faixa mapeada; o arquivo voltou a 300 KB.
            assert_eq!(unsafe { mem(m.user, 300 << 10) }, padrao(300 << 10, 8));
            // Corte no meio de um segmento: o começo continua no mesmo ponteiro.
            n.set_len(5000).unwrap();
            // SAFETY: [0, 5000) está dentro do arquivo.
            assert_eq!(unsafe { mem(m.user, 5000) }, padrao(5000, 8));
            n.set_len(1 << 20).unwrap();
            // SAFETY: o arquivo tem o tamanho da faixa mapeada.
            assert!(
                unsafe { mem(m.user, 1 << 20) }[5000..]
                    .iter()
                    .all(|&b| b == 0)
            );
        }
    }

    #[test]
    fn furar_zera_o_trecho_e_mantem_o_tamanho() {
        for passo in PASSOS {
            let n = RamNode::com_passo(passo);
            let dados = padrao(700 << 10, 5);
            n.write_at(0, &dados).unwrap();
            let m = n.map(0, 700 << 10, PAGE_READWRITE).expect("map");
            n.fura(10_000, 500 << 10).unwrap();
            let mut esperado = dados.clone();
            esperado[10_000..10_000 + (500 << 10)].fill(0);
            assert_eq!(n.size(), dados.len() as u64);
            assert_eq!(le(&n, 0, dados.len()), esperado, "passo={passo}");
            // SAFETY: faixa mapeada e dentro do arquivo.
            assert_eq!(unsafe { mem(m.user, 700 << 10) }, &esperado[..]);
            drop(m);
            n.fura(0, 700 << 10).unwrap();
            assert!(
                n.lock().segs.iter().all(Option::is_none),
                "sem mapa, tudo é solto"
            );
        }
    }
}
