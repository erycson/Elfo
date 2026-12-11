//! Pipes anônimos do NT. O fim de arquivo e o EPIPE saem do próprio Windows, que conta os
//! handles abertos em todos os processos criados pelo fork.

use super::meta::{S_IFCHR, S_IFIFO};
use super::{Fd, O_CLOEXEC, O_NONBLOCK, S_IFREG, Stat, install, io_errno, with};
use crate::sys::errno::{EAGAIN, EINVAL, EPIPE};
use std::fs::File;
use std::io::{Read, Write};
use std::mem::ManuallyDrop;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use windows_sys::Win32::Foundation::{ERROR_BROKEN_PIPE, ERROR_NO_DATA, HANDLE};
use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType};
use windows_sys::Win32::System::Console::{GetStdHandle, STD_HANDLE, STD_INPUT_HANDLE};
use windows_sys::Win32::System::Pipes::{CreatePipe, PeekNamedPipe};

/// Capacidade de um pipe no Linux.
const CAPACIDADE: u32 = 64 << 10;

static NUMERO: AtomicU64 = AtomicU64::new(1);

/// pipe2: devolve (descritor de leitura, descritor de escrita).
pub fn cria_pipe(flags: u64) -> Result<(u64, u64), i64> {
    if flags & !(O_CLOEXEC | O_NONBLOCK) != 0 {
        return Err(-EINVAL);
    }
    let (mut r, mut w): (HANDLE, HANDLE) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: dois ponteiros de saída válidos; sem atributos de segurança.
    if unsafe { CreatePipe(&mut r, &mut w, std::ptr::null(), CAPACIDADE) } == 0 {
        return Err(io_errno(&std::io::Error::last_os_error()));
    }
    // SAFETY: handles recém-criados, com um dono só.
    let (r, w) = unsafe {
        (
            File::from(OwnedHandle::from_raw_handle(r)),
            File::from(OwnedHandle::from_raw_handle(w)),
        )
    };
    // Os pids diferem entre os processos: o número é único em toda a árvore.
    let ino = u64::from(std::process::id()) << 32 | NUMERO.fetch_add(1, Ordering::Relaxed);
    let ponta = |f, escrita| Fd::Pipe {
        f,
        escrita,
        sem_espera: Arc::new(AtomicBool::new(flags & O_NONBLOCK != 0)),
        ino,
    };
    with(|t| {
        let a = install(&mut t.fds, ponta(r, false));
        if a < 0 {
            return Err(a);
        }
        let b = install(&mut t.fds, ponta(w, true));
        if b < 0 {
            t.fds[a as usize] = None;
            return Err(b);
        }
        for fd in [a, b] {
            if flags & O_CLOEXEC != 0 {
                t.cloexec.insert(fd as usize);
            } else {
                t.cloexec.remove(&(fd as usize));
            }
        }
        Ok((a as u64, b as u64))
    })
}

/// Bytes esperando no pipe; `None` se não há mais quem escreva (ou não é um pipe).
fn disponivel(h: HANDLE) -> Option<u32> {
    let mut n = 0;
    // SAFETY: handle válido; só o total disponível é pedido.
    let ok = unsafe {
        PeekNamedPipe(
            h,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &mut n,
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(n)
}

pub fn le(f: &mut File, sem_espera: bool, buf: &mut [u8]) -> i64 {
    if sem_espera && disponivel(f.as_raw_handle()) == Some(0) {
        return -EAGAIN;
    }
    match f.read(buf) {
        Ok(n) => n as i64,
        Err(e) if e.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) => 0,
        Err(e) => io_errno(&e),
    }
}

/// Escreve; sem leitor devolve -EPIPE (quem chama trata o SIGPIPE).
pub fn escreve(f: &mut File, data: &[u8]) -> i64 {
    match f.write_all(data) {
        Ok(()) => data.len() as i64,
        Err(e)
            if matches!(
                e.raw_os_error().map(|c| c as u32),
                Some(ERROR_BROKEN_PIPE | ERROR_NO_DATA)
            ) =>
        {
            -EPIPE
        }
        Err(e) => io_errno(&e),
    }
}

/// fstat de um handle padrão herdado do Windows: pipe e arquivo redirecionado aparecem como o
/// que são; o resto (console, NUL) é um dispositivo de caracteres.
pub fn stat_padrao(id: STD_HANDLE, ino: u64) -> Stat {
    // SAFETY: sem pré-condições; handle inválido só faz a consulta falhar.
    let (h, tipo) = unsafe {
        let h = GetStdHandle(id);
        (h, GetFileType(h))
    };
    match tipo {
        FILE_TYPE_PIPE => Stat::simples(S_IFIFO | 0o600, 0, ino),
        FILE_TYPE_DISK => {
            // SAFETY: o handle é do processo; ManuallyDrop impede que seja fechado aqui.
            let f = ManuallyDrop::new(unsafe { File::from_raw_handle(h) });
            super::disco::stat_handle(&f)
                .unwrap_or_else(|_| Stat::simples(S_IFREG | 0o644, 0, ino))
        }
        _ => Stat::simples(S_IFCHR | 0o620, 0, ino),
    }
}

/// read do stdin herdado do Windows, direto no handle: um buffer do loader seria copiado pelo
/// fork e os dados seriam lidos duas vezes.
pub fn le_entrada(buf: &mut [u8]) -> i64 {
    // SAFETY: GetStdHandle não tem pré-condições.
    let h = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    if h.is_null() || h as isize == -1 {
        return 0;
    }
    // SAFETY: o handle é do processo; ManuallyDrop impede que seja fechado aqui.
    let mut f = ManuallyDrop::new(unsafe { File::from_raw_handle(h) });
    le(&mut f, false, buf)
}
