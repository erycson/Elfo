//! A posição de uma descrição de arquivo aberto em RAM: na memória comum, para pai e filho do
//! fork andarem juntos, como no Linux.

use super::comum::{self, Vetor};
use std::convert::Infallible;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex, Weak};

#[repr(C)]
struct Posicao {
    pos: u64,
    /// pids que têm a descrição aberta.
    donos: Vetor,
}

pub struct Cursor(u64);

static ABERTOS: Mutex<Vec<Weak<Cursor>>> = Mutex::new(Vec::new());

fn posicao<'a>(p: u64) -> &'a mut Posicao {
    // SAFETY: bloco de `Cursor::new`, vivo enquanto houver dono; acesso com a trava tomada.
    unsafe { &mut *(p as *mut Posicao) }
}

/// A posição, com a trava da árvore.
pub struct Guarda {
    p: u64,
    _t: comum::Trava,
}

impl Deref for Guarda {
    type Target = u64;
    fn deref(&self) -> &u64 {
        &posicao(self.p).pos
    }
}

impl DerefMut for Guarda {
    fn deref_mut(&mut self) -> &mut u64 {
        &mut posicao(self.p).pos
    }
}

fn entra(donos: &mut Vetor, pid: u32) {
    // SAFETY: o vetor de donos é de u32.
    if !unsafe { donos.fatia::<u32>() }.contains(&pid) {
        donos.empurra(pid).expect("memoria comum");
    }
}

impl Cursor {
    pub fn new() -> Arc<Cursor> {
        let _t = comum::trava();
        let p = comum::aloca(size_of::<Posicao>()).expect("memoria comum");
        entra(&mut posicao(p).donos, std::process::id());
        let c = Arc::new(Cursor(p));
        let mut a = ABERTOS.lock().expect("mutex de cursores envenenado");
        a.retain(|w| w.strong_count() > 0);
        a.push(Arc::downgrade(&c));
        c
    }

    /// Uma descrição a caminho de outro processo (`SCM_RIGHTS`): conta como dono.
    pub fn em_voo(&self) -> u64 {
        let _t = comum::trava();
        posicao(self.0).donos.empurra(0u32).expect("memoria comum");
        self.0
    }

    pub fn recebe(p: u64) -> Arc<Cursor> {
        let _t = comum::trava();
        let d = &mut posicao(p).donos;
        // SAFETY: vetor de u32.
        if let Some(i) = unsafe { d.fatia::<u32>() }.iter().position(|&x| x == 0) {
            d.remove::<u32>(i);
        }
        entra(d, std::process::id());
        let c = Arc::new(Cursor(p));
        ABERTOS
            .lock()
            .expect("mutex de cursores envenenado")
            .push(Arc::downgrade(&c));
        c
    }

    pub fn lock(&self) -> Result<Guarda, Infallible> {
        Ok(Guarda {
            _t: comum::trava(),
            p: self.0,
        })
    }
}

impl Drop for Cursor {
    fn drop(&mut self) {
        let _t = comum::trava();
        let d = &mut posicao(self.0).donos;
        let eu = std::process::id();
        // SAFETY: vetor de u32.
        if let Some(i) = unsafe { d.fatia::<u32>() }.iter().position(|&x| x == eu) {
            d.remove::<u32>(i);
        }
        // Sobras de processos mortos só custam estes bytes até a árvore acabar.
        if d.len() == 0 {
            d.solta::<u32>();
            comum::solta(self.0, size_of::<Posicao>());
        }
    }
}

/// O filho do fork passa a segurar as posições abertas aqui. Com a trava tomada.
pub fn pro_filho(filho: u32) {
    let abertos: Vec<Arc<Cursor>> = ABERTOS
        .lock()
        .expect("mutex de cursores envenenado")
        .iter()
        .filter_map(Weak::upgrade)
        .collect();
    for c in &abertos {
        entra(&mut posicao(c.0).donos, filho);
    }
}
