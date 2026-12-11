//! Prontidão dos descritores (poll, select, epoll). O Windows não oferece espera única sobre
//! pipe, console e arquivo: o loader consulta cada um sem bloquear.

use super::{Fd, O_CLOEXEC, Table, install, pipe, with};
use crate::sys::errno::{EBADF, EEXIST, EINVAL, ENOENT, EPERM};
use std::collections::BTreeMap;
use std::os::windows::io::AsRawHandle;
use std::sync::{Arc, Mutex};

pub const POLLIN: u32 = 0x1;
pub const POLLOUT: u32 = 0x4;
pub const POLLERR: u32 = 0x8;
pub const POLLHUP: u32 = 0x10;
pub const POLLNVAL: u32 = 0x20;
const POLLRDNORM: u32 = 0x40;
const POLLWRNORM: u32 = 0x100;

const EPOLLONESHOT: u32 = 1 << 30;
const EPOLLET: u32 = 1 << 31;
const CTL_ADD: u64 = 1;
const CTL_DEL: u64 = 2;
const CTL_MOD: u64 = 3;

const LEITURA: u32 = POLLIN | POLLRDNORM;
const ESCRITA: u32 = POLLOUT | POLLWRNORM;

/// Registro de um descritor num epoll.
#[derive(Clone, Copy)]
pub struct Interesse {
    eventos: u32,
    dados: u64,
    /// Prontidão já relatada (para EPOLLET).
    visto: u32,
    /// EPOLLONESHOT já disparou: parado até o próximo MOD.
    parado: bool,
}

/// Conjunto de um epoll; compartilhado pelas duplicatas do descritor.
pub type Conjunto = Arc<Mutex<BTreeMap<u64, Interesse>>>;

fn trava(c: &Conjunto) -> std::sync::MutexGuard<'_, BTreeMap<u64, Interesse>> {
    c.lock().expect("mutex de epoll envenenado")
}

fn de(e: &Fd) -> u32 {
    match e {
        Fd::Pipe {
            f, escrita: false, ..
        } => pipe::pronto_leitura(f.as_raw_handle()),
        Fd::Pipe { f, .. } => pipe::pronto_escrita(f.as_raw_handle()),
        Fd::Stdin => pipe::pronto_entrada(),
        Fd::Soquete(s) => s.pronto(),
        Fd::Stdout | Fd::Stderr => ESCRITA,
        // Um epoll dentro de outro: o conjunto de dentro não é percorrido aqui.
        Fd::Epoll(_) => 0,
        Fd::Sinais(m, _) => {
            if crate::sinais::pendente_em(m.load(std::sync::atomic::Ordering::Relaxed)) {
                LEITURA
            } else {
                0
            }
        }
        Fd::Objeto(o) => {
            let (le, escreve) = o.pronto();
            (if le { LEITURA } else { 0 }) | (if escreve { ESCRITA } else { 0 })
        }
        Fd::File { .. } | Fd::Ram { .. } | Fd::Dir { .. } | Fd::Mem { .. } | Fd::Dev { .. } => {
            LEITURA | ESCRITA
        }
    }
}

fn do_fd(t: &Table, fd: u64) -> u32 {
    match t.fds.get(fd as usize) {
        Some(Some(e)) => de(e),
        _ => POLLNVAL,
    }
}

/// Eventos prontos de `fd` (`POLLNVAL` se não estiver aberto).
pub fn prontidao(fd: u64) -> u32 {
    with(|t| do_fd(t, fd))
}

/// O descritor foi fechado ou reaproveitado: sai de todos os conjuntos.
pub(super) fn esquece(t: &Table, fd: u64) {
    for e in t.fds.iter().flatten() {
        if let Fd::Epoll(c) = e {
            trava(c).remove(&fd);
        }
    }
}

/// epoll_create1.
pub fn cria(flags: u64) -> i64 {
    if flags & !O_CLOEXEC != 0 {
        return -EINVAL;
    }
    with(|t| {
        let fd = install(&mut t.fds, Fd::Epoll(Conjunto::default()));
        if fd >= 0 {
            if flags & O_CLOEXEC != 0 {
                t.cloexec.insert(fd as usize);
            } else {
                t.cloexec.remove(&(fd as usize));
            }
        }
        fd
    })
}

fn conjunto(t: &Table, epfd: u64) -> Result<Conjunto, i64> {
    match t.fds.get(epfd as usize) {
        Some(Some(Fd::Epoll(c))) => Ok(Arc::clone(c)),
        Some(Some(_)) => Err(-EINVAL),
        _ => Err(-EBADF),
    }
}

/// epoll_ctl; `evento` é (events, data) para ADD e MOD.
pub fn controla(epfd: u64, op: u64, fd: u64, evento: (u32, u64)) -> i64 {
    with(|t| {
        let c = match conjunto(t, epfd) {
            Ok(c) => c,
            Err(e) => return e,
        };
        match t.fds.get(fd as usize) {
            // Arquivo comum e diretório não entram em epoll.
            Some(Some(Fd::File { .. } | Fd::Ram { .. } | Fd::Dir { .. })) => return -EPERM,
            Some(Some(_)) => {}
            _ => return -EBADF,
        }
        if fd == epfd {
            return -EINVAL;
        }
        let mut m = trava(&c);
        let novo = Interesse {
            eventos: evento.0,
            dados: evento.1,
            visto: 0,
            parado: false,
        };
        match op {
            CTL_ADD if m.contains_key(&fd) => -EEXIST,
            CTL_MOD | CTL_DEL if !m.contains_key(&fd) => -ENOENT,
            CTL_ADD | CTL_MOD => {
                m.insert(fd, novo);
                0
            }
            CTL_DEL => {
                m.remove(&fd);
                0
            }
            _ => -EINVAL,
        }
    })
}

/// Até `max` eventos prontos, como (events, data).
pub fn colhe(epfd: u64, max: usize) -> Result<Vec<(u32, u64)>, i64> {
    with(|t| {
        let c = conjunto(t, epfd)?;
        let mut saida = Vec::new();
        for (&fd, i) in trava(&c).iter_mut() {
            if saida.len() == max {
                break;
            }
            if i.parado {
                continue;
            }
            let agora = do_fd(t, fd) & (i.eventos | POLLERR | POLLHUP);
            let novos = if i.eventos & EPOLLET != 0 {
                agora & !i.visto
            } else {
                agora
            };
            i.visto = agora;
            if novos != 0 {
                saida.push((agora, i.dados));
                i.parado = i.eventos & EPOLLONESHOT != 0;
            }
        }
        Ok(saida)
    })
}
