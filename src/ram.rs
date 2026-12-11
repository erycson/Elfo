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
//! - um segmento mapeado pelo convidado (`Arc` da seção com mais de um dono) está commitado até o
//!   tamanho do arquivo.
//!
//! Ordem de travas: TABELA de arquivos -> STATE do mm -> este nó. Este nó nunca chama o mm.

use crate::mm::PAGE;
use crate::section::{self, GRAN, Pedaco, Section, View};
use crate::sys::errno::{EINVAL, ENOMEM};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use windows_sys::Win32::System::Memory::PAGE_READWRITE;

/// Passo padrão de crescimento.
const PASSO_PADRAO: u64 = 8 << 20;
/// Limite de posições do índice, para um deslocamento absurdo virar erro e não esgotar a memória.
const MAX_SEGMENTOS: u64 = 1 << 22;

/// Passo configurado em `ELFO_CRESCE`, lido uma vez.
fn passo_configurado() -> u64 {
    static PASSO: OnceLock<u64> = OnceLock::new();
    *PASSO.get_or_init(|| match std::env::var("ELFO_CRESCE") {
        Err(_) => PASSO_PADRAO,
        Ok(v) => le_passo(&v).unwrap_or_else(|| {
            eprintln!("[loader] ELFO_CRESCE invalido ({v}); usando mb:8");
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
}

/// Views de um mapeamento do convidado, desfeitas quando o último dono as solta.
pub struct Mapa {
    /// Endereço que o convidado recebe.
    pub user: u64,
    /// Início de cada pedaço da faixa (cada um é uma view do NT).
    pub bases: Vec<u64>,
    /// Seções usadas pela faixa: impedem o arquivo de soltar os segmentos enquanto mapeados.
    pub _secs: Vec<Arc<Section>>,
}

impl Drop for Mapa {
    fn drop(&mut self) {
        for &b in &self.bases {
            section::unmap(b);
        }
    }
}

pub struct RamNode {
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
            passo,
            d: Mutex::new(Data {
                segs: Vec::new(),
                len: 0,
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

    /// Commita nos segmentos mapeados tudo que passou a fazer parte do arquivo em [de, ate).
    fn commita_mapeados(&self, d: &mut Data, de: u64, ate: u64) -> Result<(), i64> {
        if ate <= de {
            return Ok(());
        }
        let primeiro = (de / self.passo) as usize;
        let ultimo = ((ate - 1) / self.passo) as usize;
        for (i, s) in d.segs.iter_mut().enumerate().take(ultimo + 1).skip(primeiro) {
            let Some(s) = s else { continue };
            if s.mapeado() {
                let ini = i as u64 * self.passo;
                s.commita((ate - ini).next_multiple_of(PAGE).min(self.passo))?;
            }
        }
        Ok(())
    }

    /// Grava `data` em `off`, estendendo o arquivo se preciso (o buraco fica com zeros).
    pub fn write_at(&self, off: u64, data: &[u8]) -> Result<usize, i64> {
        let end = off.checked_add(data.len() as u64).ok_or(-ENOMEM)?;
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

    /// Define o tamanho: encolhe (zerando a sobra) ou estende com zeros.
    pub fn set_len(&self, new_len: u64) -> Result<(), i64> {
        let mut d = self.lock();
        let len = d.len;
        if new_len < len {
            let passo = self.passo;
            for (i, s) in d.segs.iter_mut().enumerate() {
                let ini = i as u64 * passo;
                let Some(seg) = s else { continue };
                if ini >= new_len && !seg.mapeado() {
                    // Ninguém enxerga o segmento: a memória é devolvida.
                    *s = None;
                    continue;
                }
                // Zera o commitado além do novo tamanho (também o que um mapeamento escreveu
                // depois do antigo fim).
                let de = new_len.saturating_sub(ini).min(seg.com);
                // SAFETY: [de, com) está commitado na view do segmento.
                unsafe {
                    std::ptr::write_bytes((seg.view + de) as *mut u8, 0, (seg.com - de) as usize);
                }
            }
            while d.segs.last().is_some_and(|s| s.is_none()) {
                d.segs.pop();
            }
        } else {
            self.commita_mapeados(&mut d, len, new_len)?;
        }
        d.len = new_len;
        Ok(())
    }

    /// Mapeia [off, off+len) numa faixa contínua.
    pub fn map(&self, off: u64, len: u64, prot: u32) -> Result<Mapa, i64> {
        // O NT só começa uma view em múltiplo de 64 KB do arquivo: a sobra à esquerda entra junto.
        let delta = off % GRAN;
        let ini = off - delta;
        let fim = off.checked_add(len).ok_or(-EINVAL)?;
        if len == 0 {
            return Err(-EINVAL);
        }
        let mut d = self.lock();
        self.alcanca(&mut d, (fim - 1) / self.passo)?;
        let tam = d.len;
        let mut secs = Vec::new();
        for (i, _, _) in pedacos(self.passo, ini, fim - ini) {
            if d.segs[i].is_none() {
                d.segs[i] = Some(Segmento::novo(self.passo)?);
            }
            let s = d.segs[i].as_mut().expect("segmento recem-criado");
            let base = i as u64 * self.passo;
            let usado = tam.saturating_sub(base).next_multiple_of(PAGE);
            s.commita(usado.min(self.passo))?;
            secs.push(Arc::clone(&s.sec));
        }
        let partes: Vec<Pedaco> = pedacos(self.passo, ini, fim - ini)
            .zip(&secs)
            .map(|((_, dentro, take), sec)| Pedaco {
                sec,
                off: dentro,
                len: take.next_multiple_of(PAGE),
            })
            .collect();
        let bases = section::map_contiguo(&partes, prot)?;
        Ok(Mapa {
            user: bases[0] + delta,
            bases,
            _secs: secs,
        })
    }
}

#[cfg(test)]
mod testes {
    use super::*;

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
            assert!(unsafe { mem(m.user, 1 << 20) }[10..].iter().all(|&b| b == 0));
            n.write_at(900 << 10, b"depois").unwrap();
            // SAFETY: idem.
            assert_eq!(&unsafe { mem(m.user, 1 << 20) }[900 << 10..][..6], b"depois");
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
    fn segmento_mapeado_nao_e_solto_ao_truncar() {
        let n = RamNode::com_passo(GRAN);
        n.write_at(0, &padrao(300 << 10, 2)).unwrap();
        let m = n.map(0, 300 << 10, PAGE_READWRITE).expect("map");
        n.set_len(0).unwrap();
        n.write_at(0, &padrao(300 << 10, 8)).unwrap();
        // SAFETY: faixa mapeada; o arquivo voltou ao mesmo tamanho.
        assert_eq!(unsafe { mem(m.user, 300 << 10) }, padrao(300 << 10, 8));
        drop(m);
        n.set_len(0).unwrap();
        assert!(n.lock().segs.is_empty(), "segmentos sem mapa são soltos");
    }
}
