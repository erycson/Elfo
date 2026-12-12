//! A posição de uma descrição de arquivo aberto em RAM: na memória comum, para pai e filho do
//! fork andarem juntos, como no Linux.

use super::common::{self, Vector};
use std::convert::Infallible;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex, Weak};

#[repr(C)]
struct Position {
    pos: u64,
    /// pids que têm a descrição aberta.
    owners: Vector,
}

pub struct Cursor(u64);

static OPEN: Mutex<Vec<Weak<Cursor>>> = Mutex::new(Vec::new());

fn position<'a>(p: u64) -> &'a mut Position {
    // SAFETY: bloco de `Cursor::new`, vivo enquanto houver dono; acesso com a trava tomada.
    unsafe { &mut *(p as *mut Position) }
}

/// A posição, com a trava da árvore.
pub struct Keep {
    p: u64,
    _t: common::Lock,
}

impl Deref for Keep {
    type Target = u64;
    fn deref(&self) -> &u64 {
        &position(self.p).pos
    }
}

impl DerefMut for Keep {
    fn deref_mut(&mut self) -> &mut u64 {
        &mut position(self.p).pos
    }
}

fn enter(owners: &mut Vector, pid: u32) {
    // SAFETY: o vetor de donos é de u32.
    if !unsafe { owners.slice::<u32>() }.contains(&pid) {
        owners.push(pid).expect("memoria comum");
    }
}

impl Cursor {
    pub fn new() -> Arc<Cursor> {
        let _t = common::lock();
        let p = common::allocate(size_of::<Position>()).expect("memoria comum");
        enter(&mut position(p).owners, std::process::id());
        let c = Arc::new(Cursor(p));
        let mut a = OPEN.lock().expect("mutex de cursores envenenado");
        a.retain(|w| w.strong_count() > 0);
        a.push(Arc::downgrade(&c));
        c
    }

    /// Uma descrição a caminho de outro processo (`SCM_RIGHTS`): conta como dono.
    pub fn in_flight(&self) -> u64 {
        let _t = common::lock();
        position(self.0).owners.push(0u32).expect("memoria comum");
        self.0
    }

    pub fn receive(p: u64) -> Arc<Cursor> {
        let _t = common::lock();
        let d = &mut position(p).owners;
        // SAFETY: vetor de u32.
        if let Some(i) = unsafe { d.slice::<u32>() }.iter().position(|&x| x == 0) {
            d.remove::<u32>(i);
        }
        enter(d, std::process::id());
        let c = Arc::new(Cursor(p));
        OPEN.lock()
            .expect("mutex de cursores envenenado")
            .push(Arc::downgrade(&c));
        c
    }

    pub fn lock(&self) -> Result<Keep, Infallible> {
        Ok(Keep {
            _t: common::lock(),
            p: self.0,
        })
    }
}

impl Drop for Cursor {
    fn drop(&mut self) {
        let _t = common::lock();
        let d = &mut position(self.0).owners;
        let self_pid = std::process::id();
        // SAFETY: vetor de u32.
        if let Some(i) = unsafe { d.slice::<u32>() }
            .iter()
            .position(|&x| x == self_pid)
        {
            d.remove::<u32>(i);
        }
        // Sobras de processos mortos só custam estes bytes até a árvore acabar.
        if d.len() == 0 {
            d.release::<u32>();
            common::release(self.0, size_of::<Position>());
        }
    }
}

/// O filho do fork passa a segurar as posições abertas aqui. Com a trava tomada.
pub fn to_child(child: u32) {
    let open: Vec<Arc<Cursor>> = OPEN
        .lock()
        .expect("mutex de cursores envenenado")
        .iter()
        .filter_map(Weak::upgrade)
        .collect();
    for c in &open {
        enter(&mut position(c.0).owners, child);
    }
}
