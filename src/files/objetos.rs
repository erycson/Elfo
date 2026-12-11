//! Descritores que o Linux cria sem arquivo: eventfd, timerfd e pidfd. O estado do eventfd e do
//! timerfd fica num arquivo em RAM sem nome, então vale entre pai e filho do fork.

use crate::ram::{RamNode, comum};
use crate::sys::errno::*;
use crate::{sinais, sys, threads};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

const CHEIO: u64 = u64::MAX - 1;
const EVENTO: u64 = 1;
const RELOGIO: u64 = 2;
pub const PROCESSO: u64 = 3;
const TFD_TIMER_ABSTIME: u64 = 1;

enum Tipo {
    Evento {
        node: Arc<RamNode>,
        semaforo: bool,
    },
    /// Estado: próximo disparo (0 = parado) e intervalo, em ns.
    Relogio {
        node: Arc<RamNode>,
        clock: u64,
    },
    Processo {
        pid: u32,
        h: usize,
    },
}

pub struct Objeto {
    tipo: Tipo,
    /// O_NONBLOCK: vale para as duplicatas.
    pub sem_espera: AtomicBool,
}

fn estado<const N: usize>(node: &RamNode) -> [u64; N] {
    let mut b = [[0u8; 8]; N];
    node.read_at(0, b.as_flattened_mut());
    b.map(u64::from_le_bytes)
}

fn grava<const N: usize>(node: &RamNode, v: [u64; N]) -> Result<(), i64> {
    node.write_at(0, v.map(u64::to_le_bytes).as_flattened())
        .map(drop)
}

fn agora(clock: u64) -> u64 {
    sys::relogio(clock).map_or(0, |d| d.as_nanos() as u64)
}

/// Quantas vezes o relógio disparou até `agora`, e o próximo disparo.
fn disparos(prox: u64, intervalo: u64, agora: u64) -> (u64, u64) {
    if prox == 0 || agora < prox {
        return (0, prox);
    }
    match (agora - prox).checked_div(intervalo) {
        None => (1, 0),
        Some(q) => (
            1 + q,
            prox.saturating_add((1 + q).saturating_mul(intervalo)),
        ),
    }
}

impl Objeto {
    fn novo(tipo: Tipo, sem_espera: bool) -> Arc<Objeto> {
        Arc::new(Objeto {
            tipo,
            sem_espera: AtomicBool::new(sem_espera),
        })
    }

    pub fn evento(inicial: u64, semaforo: bool, sem_espera: bool) -> Result<Arc<Objeto>, i64> {
        let node = RamNode::new();
        grava(&node, [inicial])?;
        Ok(Objeto::novo(Tipo::Evento { node, semaforo }, sem_espera))
    }

    pub fn relogio(clock: u64, sem_espera: bool) -> Result<Arc<Objeto>, i64> {
        if sys::relogio(clock).is_none() {
            return Err(-EINVAL);
        }
        let node = RamNode::new();
        grava(&node, [0, 0])?;
        Ok(Objeto::novo(Tipo::Relogio { node, clock }, sem_espera))
    }

    pub fn processo(pid: u32, sem_espera: bool) -> Result<Arc<Objeto>, i64> {
        // SAFETY: handle herdável pelo filho do fork; fechado no Drop.
        let h = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                1,
                pid,
            )
        };
        if h.is_null() {
            return Err(-ESRCH);
        }
        Ok(Objeto::novo(
            Tipo::Processo { pid, h: h as usize },
            sem_espera,
        ))
    }

    /// Para `SCM_RIGHTS`: tipo, dois dados e o handle, se houver.
    pub fn exporta(&self) -> ([u64; 3], Option<HANDLE>) {
        let esp = u64::from(self.sem_espera.load(Relaxed)) << 8;
        match &self.tipo {
            Tipo::Evento { node, semaforo } => (
                [EVENTO, esp | u64::from(*semaforo), node.em_voo()],
                None,
            ),
            Tipo::Relogio { node, clock } => ([RELOGIO, esp | clock, node.em_voo()], None),
            Tipo::Processo { pid, h } => {
                ([PROCESSO, esp, u64::from(*pid)], Some(*h as HANDLE))
            }
        }
    }

    pub fn importa([tipo, dado, x]: [u64; 3], h: Option<HANDLE>) -> Arc<Objeto> {
        let tipo = match tipo {
            EVENTO => Tipo::Evento {
                node: RamNode::recebe(x),
                semaforo: dado & 0xff != 0,
            },
            RELOGIO => Tipo::Relogio {
                node: RamNode::recebe(x),
                clock: dado & 0xff,
            },
            _ => Tipo::Processo {
                pid: x as u32,
                h: h.map_or(0, |h| h as usize),
            },
        };
        Objeto::novo(tipo, dado >> 8 != 0)
    }

    pub fn nome(&self) -> &'static str {
        match self.tipo {
            Tipo::Evento { .. } => "anon_inode:[eventfd]",
            Tipo::Relogio { .. } => "anon_inode:[timerfd]",
            Tipo::Processo { .. } => "anon_inode:[pidfd]",
        }
    }

    pub fn pid(&self) -> Option<u32> {
        match self.tipo {
            Tipo::Processo { pid, .. } => Some(pid),
            _ => None,
        }
    }

    /// Prontidão para poll: (leitura, escrita).
    pub fn pronto(&self) -> (bool, bool) {
        let _t = comum::trava();
        match &self.tipo {
            Tipo::Evento { node, .. } => {
                let [v] = estado(node);
                (v > 0, v < CHEIO)
            }
            Tipo::Relogio { node, clock } => {
                let [prox, intervalo] = estado(node);
                (disparos(prox, intervalo, agora(*clock)).0 > 0, false)
            }
            // SAFETY: handle de processo aberto por este objeto.
            Tipo::Processo { h, .. } => (
                unsafe { WaitForSingleObject(*h as HANDLE, 0) } == WAIT_OBJECT_0,
                false,
            ),
        }
    }

    /// Repete `tenta` até dar um resultado, a espera ser interrompida ou o descritor não esperar.
    fn espera(&self, mut tenta: impl FnMut() -> Option<i64>) -> i64 {
        loop {
            {
                let _t = comum::trava();
                if let Some(r) = tenta() {
                    return r;
                }
            }
            if self.sem_espera.load(Relaxed) {
                return -EAGAIN;
            }
            if sinais::entrega() || threads::morrendo() {
                return -ERESTART;
            }
            sinais::dorme(Duration::from_millis(1));
        }
    }

    pub fn le(&self, buf: &mut [u8]) -> i64 {
        if buf.len() < 8 {
            return -EINVAL;
        }
        let v = match &self.tipo {
            Tipo::Evento { node, semaforo } => self.espera(|| {
                let [v] = estado(node);
                if v == 0 {
                    return None;
                }
                let tira = if *semaforo { 1 } else { v };
                Some(grava(node, [v - tira]).map_or_else(|e| e, |()| tira as i64))
            }),
            Tipo::Relogio { node, clock } => self.espera(|| {
                let [prox, intervalo] = estado(node);
                let (n, depois) = disparos(prox, intervalo, agora(*clock));
                if n == 0 {
                    return None;
                }
                Some(grava(node, [depois, intervalo]).map_or_else(|e| e, |()| n as i64))
            }),
            Tipo::Processo { .. } => return -EINVAL,
        };
        // Os contadores não passam de `CHEIO`; erros são negativos pequenos.
        if (-4095..0).contains(&v) {
            return v;
        }
        buf[..8].copy_from_slice(&(v as u64).to_le_bytes());
        8
    }

    pub fn escreve(&self, data: &[u8]) -> i64 {
        let Tipo::Evento { node, .. } = &self.tipo else {
            return -EINVAL;
        };
        let Some(&b) = data.first_chunk::<8>() else {
            return -EINVAL;
        };
        let soma = u64::from_le_bytes(b);
        if soma == u64::MAX {
            return -EINVAL;
        }
        self.espera(|| {
            let [v] = estado(node);
            (soma <= CHEIO - v).then(|| grava(node, [v + soma]).map_or_else(|e| e, |()| 8))
        })
    }

    /// (intervalo, falta) do relógio, em ns.
    pub fn consulta(&self) -> Result<(u64, u64), i64> {
        let Tipo::Relogio { node, clock } = &self.tipo else {
            return Err(-EINVAL);
        };
        let _t = comum::trava();
        let [prox, intervalo] = estado(node);
        let t = agora(*clock);
        let (_, prox) = disparos(prox, intervalo, t);
        Ok((
            intervalo,
            if prox == 0 {
                0
            } else {
                prox.saturating_sub(t).max(1)
            },
        ))
    }

    /// timerfd_settime; devolve o estado anterior.
    pub fn arma(&self, flags: u64, intervalo: u64, valor: u64) -> Result<(u64, u64), i64> {
        let Tipo::Relogio { node, clock } = &self.tipo else {
            return Err(-EINVAL);
        };
        let _t = comum::trava();
        let antes = self.consulta()?;
        let prox = match valor {
            0 => 0,
            v if flags & TFD_TIMER_ABSTIME != 0 => v,
            v => agora(*clock).saturating_add(v),
        };
        grava(node, [prox, intervalo])?;
        Ok(antes)
    }
}

impl Drop for Objeto {
    fn drop(&mut self) {
        if let Tipo::Processo { h, .. } = self.tipo {
            // SAFETY: handle deste objeto.
            unsafe { CloseHandle(h as HANDLE) };
        }
    }
}
