//! O espaço de nomes do temp FS: caminho do convidado -> arquivo, em ordem, na memória comum.

use super::comum::{self, Vetor};
use super::{No, RamNode};
use crate::files::{S_IFDIR, S_IFLNK, S_IFMT};
use std::sync::Arc;

#[repr(C)]
#[derive(Clone, Copy)]
struct Nome {
    texto: u64,
    len: u64,
    no: u64,
}

impl Nome {
    fn caminho<'a>(&self) -> &'a [u8] {
        // SAFETY: bloco de `len` bytes escrito na inserção.
        unsafe { std::slice::from_raw_parts(self.texto as *const u8, self.len as usize) }
    }
}

/// O que um nome é.
pub enum RamEntry {
    File(Arc<RamNode>),
    Dir(Arc<RamNode>),
    Link(Arc<RamNode>, String),
}

impl RamEntry {
    pub fn no(&self) -> &Arc<RamNode> {
        match self {
            RamEntry::File(n) | RamEntry::Dir(n) | RamEntry::Link(n, _) => n,
        }
    }
}

fn entrada(no: u64) -> RamEntry {
    let n = RamNode::abre(no);
    // SAFETY: nó nomeado, logo vivo.
    let mode = unsafe { (*(no as *const No)).attr.mode };
    match mode & S_IFMT {
        S_IFDIR => RamEntry::Dir(n),
        S_IFLNK => {
            let alvo = n.alvo();
            RamEntry::Link(n, alvo)
        }
        _ => RamEntry::File(n),
    }
}

/// Um espaço de nomes: a lista ordenada, na memória comum.
#[derive(Clone, Copy)]
pub struct Espaco(u64);

impl Espaco {
    pub fn novo() -> Espaco {
        let _t = comum::trava();
        Espaco(comum::aloca(size_of::<Vetor>()).expect("memoria comum"))
    }

    fn lista<'a>(&self) -> &'a mut Vetor {
        // SAFETY: bloco do tamanho de um Vetor, zerado ao nascer; usado com a trava tomada.
        unsafe { &mut *(self.0 as *mut Vetor) }
    }

    /// Posição do caminho, ou onde ele entraria.
    fn busca(&self, caminho: &[u8]) -> Result<usize, usize> {
        // SAFETY: a lista é de `Nome`.
        unsafe { self.lista().fatia::<Nome>() }.binary_search_by(|n| n.caminho().cmp(caminho))
    }

    fn nome(&self, i: usize) -> Nome {
        // SAFETY: idem; `i` dentro da lista.
        (unsafe { self.lista().fatia::<Nome>() })[i]
    }

    pub fn get(&self, caminho: &str) -> Option<RamEntry> {
        let _t = comum::trava();
        let i = self.busca(caminho.as_bytes()).ok()?;
        Some(entrada(self.nome(i).no))
    }

    pub fn contains_key(&self, caminho: &str) -> bool {
        let _t = comum::trava();
        self.busca(caminho.as_bytes()).is_ok()
    }

    /// Dá o nome `caminho` ao arquivo (tirando-o de quem o tinha).
    pub fn insert(&self, caminho: String, e: RamEntry) {
        let _t = comum::trava();
        let no = e.no();
        no.nomeia(true);
        let b = caminho.as_bytes();
        match self.busca(b) {
            Ok(i) => {
                let velho = self.nome(i);
                // SAFETY: lista de `Nome`; `i` existe.
                (unsafe { self.lista().fatia::<Nome>() })[i].no = no.no;
                RamNode::abre(velho.no).nomeia(false);
            }
            Err(i) => {
                let texto = comum::aloca(b.len()).expect("memoria comum");
                // SAFETY: bloco novo de pelo menos `b.len()` bytes.
                unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), texto as *mut u8, b.len()) };
                let nome = Nome {
                    texto,
                    len: b.len() as u64,
                    no: no.no,
                };
                self.lista().insere(i, nome).expect("memoria comum");
            }
        }
    }

    /// Tira o nome. O arquivo vive enquanto o devolvido (ou outro aberto) existir.
    pub fn remove(&self, caminho: &str) -> Option<RamEntry> {
        let _t = comum::trava();
        let i = self.busca(caminho.as_bytes()).ok()?;
        let nome = self.nome(i);
        let e = entrada(nome.no);
        self.lista().remove::<Nome>(i);
        comum::solta(nome.texto, nome.len as usize);
        e.no().nomeia(false);
        Some(e)
    }

    /// Caminhos que começam com `prefixo`, em ordem.
    pub fn caminhos(&self, prefixo: &str) -> Vec<String> {
        let _t = comum::trava();
        let p = prefixo.as_bytes();
        let ini = self.busca(p).unwrap_or_else(|i| i);
        // SAFETY: lista de `Nome`.
        (unsafe { self.lista().fatia::<Nome>() })[ini..]
            .iter()
            .map(Nome::caminho)
            .take_while(|c| c.starts_with(p))
            .map(|c| String::from_utf8_lossy(c).into_owned())
            .collect()
    }
}
