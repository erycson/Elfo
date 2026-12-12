//! Pipes anônimos do NT. O fim de arquivo e o EPIPE saem do próprio Windows, que conta os
//! handles abertos em todos os processos criados pelo fork.

use super::disco::NtQueryInformationFile;
use super::espera::{POLLERR, POLLHUP, POLLIN, POLLOUT};
use super::meta::{S_IFCHR, S_IFIFO};
use super::{Fd, O_CLOEXEC, O_NONBLOCK, S_IFREG, Stat, install, io_errno, with};
use crate::sys::errno::ERESTART;
use crate::sys::errno::{EAGAIN, EINVAL, EPIPE};
use crate::{sinais, threads};
use std::fs::File;
use std::io::{Read, Write};
use std::mem::ManuallyDrop;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_OPERATION_ABORTED, HANDLE,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType, ReadFile,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, INPUT_RECORD, KEY_EVENT, PeekConsoleInputW, STD_HANDLE, STD_INPUT_HANDLE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Pipes::{
    CreatePipe, PIPE_NOWAIT, PeekNamedPipe, SetNamedPipeHandleState,
};

const LEITURA: u32 = POLLIN | 0x40;
const ESCRITA: u32 = POLLOUT | 0x100;
const FILE_PIPE_LOCAL_INFORMATION: u32 = 24;
const PIPE_CONECTADO: u32 = 3;

/// Capacidade de um pipe no Linux.
const CAPACIDADE: u32 = 64 << 10;

static NUMERO: AtomicU64 = AtomicU64::new(1);

/// Número de inode de pipes e sockets.
pub fn novo_ino() -> u64 {
    u64::from(std::process::id()) << 32 | NUMERO.fetch_add(1, Ordering::Relaxed)
}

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
    // A ponta de leitura não bloqueia no Windows: quem espera é o loader, que pode ser
    // interrompido por um sinal e não deixa um pedido pendente no objeto (que atrasaria as
    // outras threads).
    // SAFETY: handle do pipe recém-criado.
    if unsafe {
        SetNamedPipeHandleState(
            r.as_raw_handle(),
            &PIPE_NOWAIT,
            std::ptr::null(),
            std::ptr::null(),
        )
    } == 0
    {
        return Err(io_errno(&std::io::Error::last_os_error()));
    }
    // Os pids diferem entre os processos: o número é único em toda a árvore.
    let ino = novo_ino();
    let ponta = |f, escrita| Fd::Pipe {
        f: Arc::new(f),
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
pub fn disponivel(h: HANDLE) -> Option<u32> {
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

/// ReadFile direto: o `File::read` do Rust transforma "pipe vazio" (ERROR_NO_DATA) em fim.
fn le_cru(f: &File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
    // SAFETY: buffer de `len` bytes; handle síncrono.
    let ok = unsafe {
        ReadFile(
            f.as_raw_handle(),
            buf.as_mut_ptr(),
            len,
            &mut n,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

pub fn le(f: &File, sem_espera: bool, buf: &mut [u8]) -> i64 {
    let mut voltas = 0u32;
    loop {
        match le_cru(f, buf) {
            Ok(n) => return n as i64,
            Err(e) if e.raw_os_error() == Some(ERROR_NO_DATA as i32) => {
                if sem_espera {
                    return -EAGAIN;
                }
            }
            Err(e) if e.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) => return 0,
            Err(e) => return io_errno(&e),
        }
        if sinais::entrega() || threads::morrendo() {
            return -ERESTART;
        }
        // Quem escreve costuma estar a poucos microssegundos: cede antes de dormir.
        voltas = voltas.saturating_add(1);
        if voltas < 64 {
            threads::bloqueia(std::thread::yield_now);
        } else {
            let passo = u64::from(voltas - 63).min(100) * 10;
            sinais::dorme(Duration::from_micros(passo));
        }
    }
}

pub fn pronto_leitura(h: HANDLE) -> u32 {
    match disponivel(h) {
        Some(0) => 0,
        Some(_) => LEITURA,
        None => POLLHUP,
    }
}

pub fn pronto_escrita(h: HANDLE) -> u32 {
    // FILE_PIPE_LOCAL_INFORMATION: dez ULONGs.
    let mut info = [0u32; 10];
    // SAFETY: estrutura de saída, zerada é válida.
    let mut estado: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: buffers do tamanho que a classe pede; IO_STATUS_BLOCK de dois ponteiros.
    let st = unsafe {
        NtQueryInformationFile(
            h,
            &mut estado,
            info.as_mut_ptr().cast(),
            size_of_val(&info) as u32,
            FILE_PIPE_LOCAL_INFORMATION,
        )
    };
    if st < 0 || info[8] != PIPE_CONECTADO {
        return POLLERR | ESCRITA;
    }
    // O Linux só diz que há espaço quando cabe PIPE_BUF.
    if info[7] >= 4096 { ESCRITA } else { 0 }
}

pub fn pronto_entrada() -> u32 {
    // SAFETY: GetStdHandle não tem pré-condições.
    let h = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    // SAFETY: handle inválido só faz a consulta falhar.
    match unsafe { GetFileType(h) } {
        FILE_TYPE_PIPE => pronto_leitura(h),
        FILE_TYPE_DISK => LEITURA,
        _ => {
            let mut eventos = [INPUT_RECORD::default(); 64];
            let mut n = 0;
            // SAFETY: buffer com 64 registros.
            if unsafe { PeekConsoleInputW(h, eventos.as_mut_ptr(), 64, &mut n) } == 0 {
                // Não é console (NUL): a leitura devolve fim na hora.
                return LEITURA;
            }
            let tecla = eventos[..n as usize].iter().any(|e| {
                // SAFETY: KeyEvent vale quando EventType é KEY_EVENT.
                u32::from(e.EventType) == KEY_EVENT
                    && unsafe {
                        e.Event.KeyEvent.bKeyDown != 0 && e.Event.KeyEvent.uChar.UnicodeChar != 0
                    }
            });
            if tecla { LEITURA } else { 0 }
        }
    }
}

/// Escreve; sem leitor devolve -EPIPE (quem chama trata o SIGPIPE).
pub fn escreve(mut f: &File, data: &[u8]) -> i64 {
    let mut feito = 0;
    loop {
        match threads::bloqueia(|| f.write(&data[feito..])) {
            Ok(n) => {
                feito += n;
                if feito >= data.len() {
                    return feito as i64;
                }
            }
            // Um sinal cancelou a escrita: como no Linux, vale o que já foi.
            Err(e) if e.raw_os_error() == Some(ERROR_OPERATION_ABORTED as i32) => {
                if sinais::entrega() || threads::morrendo() {
                    return if feito > 0 { feito as i64 } else { -ERESTART };
                }
            }
            Err(e)
                if matches!(
                    e.raw_os_error().map(|c| c as u32),
                    Some(ERROR_BROKEN_PIPE | ERROR_NO_DATA)
                ) =>
            {
                return -EPIPE;
            }
            Err(e) => return io_errno(&e),
        }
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
            super::disco::stat_handle(&f).unwrap_or_else(|_| Stat::simples(S_IFREG | 0o644, 0, ino))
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
    let f = ManuallyDrop::new(unsafe { File::from_raw_handle(h) });
    loop {
        match threads::bloqueia(|| (&*f).read(buf)) {
            Ok(n) => return n as i64,
            Err(e) if e.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) => return 0,
            Err(e) if e.raw_os_error() == Some(ERROR_OPERATION_ABORTED as i32) => {
                if sinais::entrega() || threads::morrendo() {
                    return -ERESTART;
                }
            }
            Err(e) => return io_errno(&e),
        }
    }
}
