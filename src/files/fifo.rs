//! FIFO (`mkfifo`): um pipe com nome. O anel de bytes e as contagens de leitores e escritores
//! ficam na memória comum da árvore, então qualquer processo que abra o nome chega ao mesmo
//! pipe, tenha ou não nascido do mesmo fork. O Windows só tem pipe nomeado 1:1, que não serve.

use crate::ram::{RamNode, common};
use crate::sys::errno::*;
use crate::tree;
use crate::{signals, threads};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Capacidade do pipe do Linux (`F_GETPIPE_SZ`).
const CAP: usize = 65536;
/// Até aqui a escrita é atômica (`PIPE_BUF`).
const ATOMIC: usize = 4096;
const SLOTS: usize = 64;

#[repr(C)]
#[derive(Clone, Copy)]
struct Slot {
    /// pid + 1; 0 é livre. O pid 0 guarda os descritores a caminho por `SCM_RIGHTS`.
    key: u64,
    readers: u32,
    writers: u32,
}

#[repr(C)]
struct Ring {
    written: u64,
    read: u64,
    /// Quantas aberturas de leitura e de escrita já houve (o encontro do `open`).
    openings_l: u64,
    openings_and: u64,
    slots: [Slot; SLOTS],
    data: [u8; CAP],
}

fn self_pid() -> u32 {
    std::process::id()
}

fn registry() -> &'static mut common::Vector {
    let p = common::fifos_root();
    // SAFETY: campo do cabeçalho; zero é "ainda não criado". Com a trava tomada.
    unsafe {
        if *p == 0 {
            *p = common::allocate(size_of::<common::Vector>()).expect("memoria comum");
        }
        &mut *(*p as *mut common::Vector)
    }
}

/// O anel do FIFO `key`, criado se ainda não existe. Com a trava tomada.
fn ring_of(key: u64) -> Result<u64, i64> {
    // SAFETY: o registro é de (chave, anel).
    if let Some(e) = unsafe { registry().slice::<(u64, u64)>() }
        .iter()
        .find(|e| e.0 == key)
    {
        return Ok(e.1);
    }
    let a = common::allocate(size_of::<Ring>()).ok_or(-ENOMEM)?;
    registry().push((key, a)).expect("memoria comum");
    Ok(a)
}

fn ring<'a>(a: u64) -> &'a mut Ring {
    // SAFETY: o anel vive enquanto algum descritor o segura; com a trava tomada.
    unsafe { &mut *(a as *mut Ring) }
}

fn alive(key: u64) -> bool {
    let pid = (key - 1) as u32;
    pid == 0 || pid == self_pid() || tree::pids().contains(&pid)
}

/// Quantas pontas de leitura (ou de escrita) há em processos vivos.
fn ends(a: &Ring, write: bool) -> u32 {
    let n = |s: &Slot| if write { s.writers } else { s.readers };
    let my = a.slots.iter().find(|s| s.key == u64::from(self_pid()) + 1);
    if my.is_some_and(|s| n(s) > 0) {
        return 1;
    }
    a.slots
        .iter()
        .filter(|s| s.key != 0 && n(s) > 0 && alive(s.key))
        .map(n)
        .sum()
}

/// Soma `l` leitores e `e` escritores do processo `pid` (que pode ser 0). Com a trava tomada.
fn count(a: &mut Ring, pid: u32, l: i64, e: i64) -> Result<(), i64> {
    let key = u64::from(pid) + 1;
    let i = match a.slots.iter().position(|s| s.key == key) {
        Some(i) => i,
        None => {
            let i = a.slots.iter().position(|s| s.key == 0).ok_or(-ENFILE)?;
            a.slots[i] = Slot {
                key,
                readers: 0,
                writers: 0,
            };
            i
        }
    };
    let s = &mut a.slots[i];
    s.readers = (i64::from(s.readers) + l).max(0) as u32;
    s.writers = (i64::from(s.writers) + e).max(0) as u32;
    if s.readers == 0 && s.writers == 0 {
        s.key = 0;
    }
    Ok(())
}

/// Os FIFOs que este processo tem abertos: (chave, anel), um por ponta.
static LOCAL: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

/// No pai, logo depois do fork e ainda na trava: o filho herda as pontas abertas.
pub fn to_child(child: u32) {
    let _t = common::lock();
    let mut done: Vec<u64> = Vec::new();
    for &(_, a) in LOCAL.lock().expect("fifos locais").iter() {
        if done.contains(&a) {
            continue;
        }
        done.push(a);
        let a = ring(a);
        // Um processo morto pode ter tido o mesmo pid.
        if let Some(s) = a.slots.iter_mut().find(|s| s.key == u64::from(child) + 1) {
            s.key = 0;
        }
        let Some(&my) = a.slots.iter().find(|s| s.key == u64::from(self_pid()) + 1) else {
            continue;
        };
        let _ = count(a, child, i64::from(my.readers), i64::from(my.writers));
    }
}

/// Uma abertura do FIFO: o que o descritor segura.
pub struct Fifo {
    key: u64,
    ring: u64,
    pub read: bool,
    pub write: bool,
    name: String,
    /// O arquivo em RAM que dá nome ao FIFO (os atributos vêm dele).
    pub no: Option<Arc<RamNode>>,
}

impl Fifo {
    /// Abre. `acc` é `O_ACCMODE`. Sem `without_wait`, só `wait_rendezvous` espera a outra ponta.
    pub fn open(
        key: u64,
        no: Option<Arc<RamNode>>,
        name: String,
        acc: u64,
        without_wait: bool,
    ) -> Result<(Fifo, [u64; 2]), i64> {
        let (read, write) = match acc {
            0 => (true, false),
            1 => (false, true),
            _ => (true, true),
        };
        let _t = common::lock();
        let a = ring_of(key)?;
        let r = ring(a);
        if write && !read && without_wait && ends(r, false) == 0 {
            maybe_release(key, a);
            return Err(-ENXIO);
        }
        let gens = [r.openings_l, r.openings_and];
        if let Err(e) = count(r, self_pid(), i64::from(read), i64::from(write)) {
            maybe_release(key, a);
            return Err(e);
        }
        r.openings_l += u64::from(read);
        r.openings_and += u64::from(write);
        LOCAL.lock().expect("fifos locais").push((key, a));
        Ok((
            Fifo {
                key,
                ring: a,
                read,
                write,
                name,
                no,
            },
            gens,
        ))
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn key(&self) -> u64 {
        self.key
    }

    /// O `open` bloqueante de uma só ponta espera a outra aparecer.
    pub fn rendezvous(&self, gens: [u64; 2]) -> Option<i64> {
        let _t = common::lock();
        let a = ring(self.ring);
        if self.read && self.write {
            return Some(0);
        }
        let (openings, before, other) = if self.read {
            (a.openings_and, gens[1], true)
        } else {
            (a.openings_l, gens[0], false)
        };
        (openings != before || ends(a, other) > 0).then_some(0)
    }

    /// (leitura, escrita) para poll.
    pub fn ready(&self) -> (bool, bool) {
        let _t = common::lock();
        let a = ring(self.ring);
        let read = self.read && (a.written > a.read || ends(a, true) == 0);
        let write =
            self.write && (CAP - (a.written - a.read) as usize >= ATOMIC || ends(a, false) == 0);
        (read, write)
    }

    /// Uma tentativa de leitura; `None` se precisa esperar.
    pub fn try_le(&self, buf: &mut [u8]) -> Option<i64> {
        if !self.read {
            return Some(-EBADF);
        }
        let a = ring(self.ring);
        let used = (a.written - a.read) as usize;
        if used == 0 {
            return (ends(a, true) == 0).then_some(0);
        }
        let n = used.min(buf.len());
        let ini = (a.read % CAP as u64) as usize;
        let until_end = n.min(CAP - ini);
        buf[..until_end].copy_from_slice(&a.data[ini..ini + until_end]);
        buf[until_end..n].copy_from_slice(&a.data[..n - until_end]);
        a.read += n as u64;
        Some(n as i64)
    }

    /// Uma tentativa de escrita do que falta em `data`; `None` se precisa esperar.
    pub fn try_write(&self, data: &[u8]) -> Option<i64> {
        if !self.write {
            return Some(-EBADF);
        }
        let a = ring(self.ring);
        if ends(a, false) == 0 {
            return Some(-EPIPE);
        }
        let free_slot = CAP - (a.written - a.read) as usize;
        // Até `PIPE_BUF` é tudo ou nada; o resto entra aos pedaços.
        let need = if data.len() <= ATOMIC { data.len() } else { 1 };
        if free_slot < need {
            return None;
        }
        let n = free_slot.min(data.len());
        let ini = (a.written % CAP as u64) as usize;
        let until_end = n.min(CAP - ini);
        a.data[ini..ini + until_end].copy_from_slice(&data[..until_end]);
        a.data[..n - until_end].copy_from_slice(&data[until_end..n]);
        a.written += n as u64;
        Some(n as i64)
    }

    /// Bytes à espera de leitura (`FIONREAD`).
    pub fn used(&self) -> usize {
        let _t = common::lock();
        let a = ring(self.ring);
        (a.written - a.read) as usize
    }
}

/// Apaga o anel se ninguém vivo o tem aberto: o pipe perde o que guardava. Com a trava tomada.
fn maybe_release(key: u64, a: u64) {
    let r = ring(a);
    if ends(r, false) + ends(r, true) > 0 {
        return;
    }
    let reg = registry();
    // SAFETY: o registro é de (chave, anel).
    if let Some(i) = unsafe { reg.slice::<(u64, u64)>() }
        .iter()
        .position(|e| e.0 == key)
    {
        reg.remove::<(u64, u64)>(i);
    }
    common::release(a, size_of::<Ring>());
}

impl Drop for Fifo {
    fn drop(&mut self) {
        let _t = common::lock();
        {
            let mut l = LOCAL.lock().expect("fifos locais");
            if let Some(i) = l.iter().position(|&(_, a)| a == self.ring) {
                l.remove(i);
            }
        }
        let a = ring(self.ring);
        let _ = count(a, self_pid(), -i64::from(self.read), -i64::from(self.write));
        maybe_release(self.key, self.ring);
    }
}

/// Para `SCM_RIGHTS`: a ponta passa a constar como a caminho (pid 0) até alguém recebê-la.
pub fn in_flight(f: &Fifo) {
    let _t = common::lock();
    let _ = count(ring(f.ring), 0, i64::from(f.read), i64::from(f.write));
}

/// O descritor que chegou: a ponta deixa de estar a caminho.
pub fn receive(key: u64, read: bool, write: bool, name: String) -> Result<Fifo, i64> {
    let _t = common::lock();
    let a = ring_of(key)?;
    let r = ring(a);
    count(r, self_pid(), i64::from(read), i64::from(write))?;
    let _ = count(r, 0, -i64::from(read), -i64::from(write));
    LOCAL.lock().expect("fifos locais").push((key, a));
    Ok(Fifo {
        key,
        ring: a,
        read,
        write,
        name,
        no: None,
    })
}

/// Espera até `attempt` dar resultado, ser interrompida ou o descritor não esperar.
pub fn wait(without_wait: bool, mut attempt: impl FnMut() -> Option<i64>) -> i64 {
    loop {
        {
            let _t = common::lock();
            if let Some(r) = attempt() {
                return r;
            }
        }
        if without_wait {
            return -EAGAIN;
        }
        if signals::delivery() || threads::dying() {
            return -ERESTART;
        }
        signals::sleep(Duration::from_millis(1));
    }
}
