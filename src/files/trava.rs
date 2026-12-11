//! flock. No disco usa a trava de bytes do próprio Windows (vale entre processos), numa faixa
//! longe de qualquer conteúdo para continuar consultiva. No temp FS o loader conta os donos.

use super::{Node, io_errno};
use crate::sys::errno::{EAGAIN, EINVAL};
use std::fs::File;
use std::os::windows::io::AsRawHandle;
use std::sync::Mutex;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Storage::FileSystem::{
    LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, UnlockFileEx,
};
use windows_sys::Win32::System::IO::OVERLAPPED;

const LOCK_SH: u64 = 1;
const LOCK_EX: u64 = 2;
const LOCK_NB: u64 = 4;
const LOCK_UN: u64 = 8;
/// Parte alta do deslocamento do byte usado como trava.
const FAIXA_ALTA: u32 = 0x7FFF_0000;

#[derive(Clone, Copy, PartialEq)]
pub enum Pedido {
    Solta,
    Trava { exclusiva: bool, espera: bool },
}

pub fn valida(op: u64) -> Result<Pedido, i64> {
    let espera = op & LOCK_NB == 0;
    match op & !LOCK_NB {
        LOCK_UN => Ok(Pedido::Solta),
        LOCK_SH => Ok(Pedido::Trava {
            exclusiva: false,
            espera,
        }),
        LOCK_EX => Ok(Pedido::Trava {
            exclusiva: true,
            espera,
        }),
        _ => Err(-EINVAL),
    }
}

pub fn disco(f: &File, op: u64) -> Result<(), i64> {
    let pedido = valida(op)?;
    let h = f.as_raw_handle() as HANDLE;
    // SAFETY: OVERLAPPED zerada é válida.
    let mut o: OVERLAPPED = unsafe { std::mem::zeroed() };
    o.Anonymous.Anonymous.OffsetHigh = FAIXA_ALTA;
    // Trocar de tipo solta a trava anterior, como no Linux.
    // SAFETY: handle válido; chamadas síncronas.
    while unsafe { UnlockFileEx(h, 0, 1, 0, &mut o) } != 0 {}
    let Pedido::Trava { exclusiva, espera } = pedido else {
        return Ok(());
    };
    let mut flags = 0;
    if exclusiva {
        flags |= LOCKFILE_EXCLUSIVE_LOCK;
    }
    if !espera {
        flags |= LOCKFILE_FAIL_IMMEDIATELY;
    }
    // SAFETY: handle válido e síncrono: a chamada bloqueia até travar.
    if unsafe { LockFileEx(h, flags, 0, 1, 0, &mut o) } != 0 {
        return Ok(());
    }
    let e = std::io::Error::last_os_error();
    if e.raw_os_error() == Some(33) {
        Err(-EAGAIN)
    } else {
        Err(io_errno(&e))
    }
}

/// Donos da trava de um arquivo em RAM.
#[derive(Default)]
pub struct Donos {
    compartilhados: u32,
    exclusivo: bool,
}

/// Trava de uma descrição de arquivo aberto em RAM; solta quando o último descritor fecha.
pub struct TravaRam {
    node: Node,
    tenho: Mutex<Option<bool>>,
}

impl TravaRam {
    pub fn new(node: Node) -> TravaRam {
        TravaRam {
            node,
            tenho: Mutex::new(None),
        }
    }

    fn solta(&self) {
        let mut tenho = self.tenho.lock().expect("mutex de trava envenenado");
        let mut d = self.node.donos.lock().expect("mutex de donos envenenado");
        match tenho.take() {
            Some(true) => d.exclusivo = false,
            Some(false) => d.compartilhados -= 1,
            None => {}
        }
    }

    pub fn aplica(&self, op: u64) -> Result<(), i64> {
        let pedido = valida(op)?;
        self.solta();
        let Pedido::Trava { exclusiva, espera } = pedido else {
            return Ok(());
        };
        let mut tenho = self.tenho.lock().expect("mutex de trava envenenado");
        let mut d = self.node.donos.lock().expect("mutex de donos envenenado");
        if d.exclusivo || (exclusiva && d.compartilhados > 0) {
            if espera {
                // Só há uma thread: ninguém poderia soltar a trava.
                eprintln!("[loader] flock sem LOCK_NB travaria para sempre");
                std::process::exit(134);
            }
            return Err(-EAGAIN);
        }
        if exclusiva {
            d.exclusivo = true;
        } else {
            d.compartilhados += 1;
        }
        *tenho = Some(exclusiva);
        Ok(())
    }
}

impl Drop for TravaRam {
    fn drop(&mut self) {
        self.solta();
    }
}
