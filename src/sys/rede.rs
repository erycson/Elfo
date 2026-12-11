//! Syscalls de socket: leem e escrevem as estruturas do convidado.

use super::errno::*;
use crate::files::soquete::{
    AF_UNIX, MSG_TRUNC, SOCK_DGRAM, SOCK_SEQPACKET, SOCK_STREAM, Soquete,
};
use crate::{files, mem};
use std::sync::Arc;
use std::sync::atomic::Ordering;

const SOCK_NONBLOCK: u64 = 0o4000;
const SOCK_CLOEXEC: u64 = 0o2000000;
const MAIOR_ENDERECO: u64 = 128;
const UIO_MAXIOV: u64 = 1024;
const MAIOR_MENSAGEM: u64 = 1 << 24;
const SOL_SOCKET: u32 = 1;
const SCM_RIGHTS: u32 = 1;
const SCM_CREDENTIALS: u32 = 2;
const SO_PASSCRED: u32 = 16;
const MSG_CTRUNC: u32 = 0x8;
const MSG_CMSG_CLOEXEC: u64 = 0x4000_0000;
const SCM_MAX_FD: usize = 253;
const MSG_WAITFORONE: u64 = 0x10000;

fn ret<T>(r: Result<T, i64>, ok: impl FnOnce(T) -> i64) -> i64 {
    r.map_or_else(|e| e, ok)
}

fn pega(fd: u64) -> Result<Arc<Soquete>, i64> {
    match files::soquete(fd) {
        Some(s) => Ok(s),
        None if files::getfl(fd).is_ok() => Err(-ENOTSOCK),
        None => Err(-EBADF),
    }
}

/// # Safety
/// `ptr` aponta para `len` bytes do convidado.
unsafe fn bytes<'a>(ptr: u64, len: u64) -> &'a mut [u8] {
    if len == 0 {
        return &mut [];
    }
    // SAFETY: garantido por quem chama.
    unsafe { mem::slice_mut(ptr, len as usize) }
}

fn le_endereco(ptr: u64, len: u64) -> Result<Vec<u8>, i64> {
    if len as u32 as u64 > MAIOR_ENDERECO {
        return Err(-EINVAL);
    }
    if ptr == 0 {
        return Err(-EFAULT);
    }
    // SAFETY: sockaddr do convidado com `len` bytes.
    Ok(unsafe { bytes(ptr, len as u32 as u64) }.to_vec())
}

/// Grava o endereço respeitando o espaço em `*plen`, que recebe o tamanho real.
fn grava_endereco(end: &[u8], ptr: u64, plen: u64) {
    if ptr == 0 || plen == 0 {
        return;
    }
    // SAFETY: socklen_t e buffer do convidado.
    unsafe {
        let cabe = (mem::read(plen, 4) as usize).min(end.len());
        bytes(ptr, cabe as u64).copy_from_slice(&end[..cabe]);
        mem::write(plen, 4, end.len() as u64);
    }
}

fn instala(s: Soquete, flags: u64) -> i64 {
    s.sem_espera
        .store(flags & SOCK_NONBLOCK != 0, Ordering::Relaxed);
    files::instala_soquete(Arc::new(s), flags & SOCK_CLOEXEC != 0)
}

pub fn socket(dominio: u64, tipo: u64, protocolo: u64) -> i64 {
    let flags = tipo & (SOCK_NONBLOCK | SOCK_CLOEXEC);
    let s = Soquete::novo(
        dominio as u16,
        (tipo & !(SOCK_NONBLOCK | SOCK_CLOEXEC)) as u32,
        protocolo as u32,
    );
    ret(s, |s| instala(s, flags))
}

pub fn socketpair(dominio: u64, tipo: u64, protocolo: u64, saida: u64) -> i64 {
    let flags = tipo & (SOCK_NONBLOCK | SOCK_CLOEXEC);
    let tipo = (tipo & !flags) as u32;
    if dominio as u16 != AF_UNIX {
        return -EOPNOTSUPP;
    }
    if protocolo != 0 || !matches!(tipo, SOCK_STREAM | SOCK_DGRAM | SOCK_SEQPACKET) {
        return -EPROTONOSUPPORT;
    }
    if saida == 0 {
        return -EFAULT;
    }
    let (a, b) = match Soquete::par(tipo) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let x = instala(a, flags);
    if x < 0 {
        return x;
    }
    let y = instala(b, flags);
    if y < 0 {
        files::close(x as u64);
        return y;
    }
    // SAFETY: int[2] do convidado.
    unsafe {
        mem::write(saida, 4, x as u64);
        mem::write(saida + 4, 4, y as u64);
    }
    0
}

pub fn bind(fd: u64, end: u64, len: u64) -> i64 {
    ret(
        pega(fd).and_then(|s| s.bind(&le_endereco(end, len)?)),
        |()| 0,
    )
}

pub fn connect(fd: u64, end: u64, len: u64) -> i64 {
    ret(
        pega(fd).and_then(|s| s.connect(&le_endereco(end, len)?)),
        |()| 0,
    )
}

pub fn listen(fd: u64, fila: u64) -> i64 {
    ret(pega(fd).and_then(|s| s.listen(fila as i32)), |()| 0)
}

pub fn accept(fd: u64, end: u64, plen: u64, flags: u64) -> i64 {
    if flags & !(SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
        return -EINVAL;
    }
    ret(pega(fd).and_then(|s| s.accept()), |(novo, de)| {
        grava_endereco(&de, end, plen);
        instala(novo, flags)
    })
}

pub fn shutdown(fd: u64, como: u64) -> i64 {
    ret(pega(fd).and_then(|s| s.shutdown(como)), |()| 0)
}

pub fn getsockname(fd: u64, end: u64, plen: u64) -> i64 {
    ret(pega(fd).and_then(|s| s.nome()), |e| {
        grava_endereco(&e, end, plen);
        0
    })
}

pub fn getpeername(fd: u64, end: u64, plen: u64) -> i64 {
    ret(pega(fd).and_then(|s| s.nome_par()), |e| {
        grava_endereco(&e, end, plen);
        0
    })
}

pub fn sendto(fd: u64, buf: u64, len: u64, flags: u64, end: u64, elen: u64) -> i64 {
    let r = pega(fd).and_then(|s| {
        let destino = (end != 0).then(|| le_endereco(end, elen)).transpose()?;
        if len != 0 && buf == 0 {
            return Err(-EFAULT);
        }
        // SAFETY: buffer do convidado.
        let dados = unsafe { bytes(buf, len.min(MAIOR_MENSAGEM)) };
        s.send(dados, flags as u32, destino.as_deref())
    });
    ret(r, |n| n as i64)
}

pub fn recvfrom(fd: u64, buf: u64, len: u64, flags: u64, end: u64, plen: u64) -> i64 {
    let r = pega(fd).and_then(|s| {
        if len != 0 && buf == 0 {
            return Err(-EFAULT);
        }
        // SAFETY: buffer do convidado.
        let destino = unsafe { bytes(buf, len.min(MAIOR_MENSAGEM)) };
        let r = s.recv(destino, flags as u32);
        files::descarta_recebidos();
        r
    });
    ret(r, |(n, total, de)| {
        if !de.is_empty() {
            grava_endereco(&de, end, plen);
        } else if plen != 0 {
            // SAFETY: socklen_t do convidado.
            unsafe { mem::write(plen, 4, 0) };
        }
        if flags as u32 & MSG_TRUNC != 0 {
            total as i64
        } else {
            n as i64
        }
    })
}

/// Blocos (base, tamanho) de um vetor iovec.
fn blocos(iov: u64, cnt: u64) -> Result<Vec<(u64, u64)>, i64> {
    if cnt > UIO_MAXIOV {
        return Err(-EMSGSIZE);
    }
    if cnt != 0 && iov == 0 {
        return Err(-EFAULT);
    }
    let v: Vec<(u64, u64)> = (0..cnt)
        // SAFETY: vetor iovec do convidado com `cnt` entradas.
        .map(|i| unsafe { (mem::read(iov + 16 * i, 8), mem::read(iov + 16 * i + 8, 8)) })
        .collect();
    if v.iter().map(|b| b.1).fold(0, u64::saturating_add) > MAIOR_MENSAGEM {
        return Err(-EMSGSIZE);
    }
    Ok(v)
}

fn junta(v: &[(u64, u64)]) -> Vec<u8> {
    let mut dados = Vec::new();
    for &(base, len) in v {
        // SAFETY: bloco do convidado.
        dados.extend_from_slice(unsafe { bytes(base, len) });
    }
    dados
}

fn espalha(v: &[(u64, u64)], mut dados: &[u8]) {
    for &(base, len) in v {
        let n = dados.len().min(len as usize);
        // SAFETY: bloco gravável do convidado.
        unsafe { bytes(base, n as u64) }.copy_from_slice(&dados[..n]);
        dados = &dados[n..];
    }
}

/// writev em socket: uma mensagem só.
pub fn writev(s: &Soquete, iov: u64, cnt: u64) -> i64 {
    ret(
        blocos(iov, cnt).and_then(|v| s.send(&junta(&v), 0, None)),
        |n| n as i64,
    )
}

/// readv em socket: uma mensagem só, espalhada nos blocos.
pub fn readv(s: &Soquete, iov: u64, cnt: u64) -> i64 {
    let r = blocos(iov, cnt).and_then(|v| {
        let mut dados = vec![0u8; v.iter().map(|b| b.1 as usize).sum()];
        let (n, _, _) = s.recv(&mut dados, 0)?;
        files::descarta_recebidos();
        espalha(&v, &dados[..n]);
        Ok(n)
    });
    ret(r, |n| n as i64)
}

/// Campos de struct msghdr.
fn campos(msg: u64) -> Result<[u64; 6], i64> {
    if msg == 0 {
        return Err(-EFAULT);
    }
    // SAFETY: struct msghdr de 56 bytes do convidado.
    Ok(unsafe {
        [
            mem::read(msg, 8),
            mem::read(msg + 8, 4),
            mem::read(msg + 16, 8),
            mem::read(msg + 24, 8),
            mem::read(msg + 32, 8),
            mem::read(msg + 40, 8),
        ]
    })
}

/// Os descritores de um controle `SCM_RIGHTS`.
fn descritores(controle: u64, len: u64) -> Result<Vec<u64>, i64> {
    let mut fds = Vec::new();
    let mut p = 0;
    while controle != 0 && p + 16 <= len {
        // SAFETY: struct cmsghdr dentro do controle do convidado.
        let (n, nivel, tipo) = unsafe {
            (
                mem::read(controle + p, 8),
                mem::read(controle + p + 8, 4) as u32,
                mem::read(controle + p + 12, 4) as u32,
            )
        };
        if n < 16 || n > len - p {
            return Err(-EINVAL);
        }
        if nivel == SOL_SOCKET && tipo == SCM_RIGHTS {
            for i in 0..(n - 16) / 4 {
                // SAFETY: dentro do cmsg.
                fds.push(unsafe { mem::read(controle + p + 16 + 4 * i, 4) });
            }
        }
        p += n.next_multiple_of(8);
    }
    if fds.len() > SCM_MAX_FD {
        return Err(-EINVAL);
    }
    Ok(fds)
}

/// Escreve o controle de uma mensagem recebida: devolve o tamanho usado e `MSG_CTRUNC`, se couber
/// menos do que veio.
fn grava_controle(s: &Soquete, controle: u64, len: u64, flags: u64) -> (u64, u64) {
    let (mut usado, mut marca) = (0, 0);
    let poe = |tipo: u32, dados: &[u32], usado: &mut u64| {
        let n = 16 + 4 * dados.len() as u64;
        // SAFETY: cabe em `len` (conferido por quem chama).
        unsafe {
            let p = controle + *usado;
            mem::write(p, 8, n);
            mem::write(p + 8, 4, u64::from(SOL_SOCKET));
            mem::write(p + 12, 4, u64::from(tipo));
            for (i, &d) in dados.iter().enumerate() {
                mem::write(p + 16 + 4 * i as u64, 4, u64::from(d));
            }
        }
        *usado = (*usado + n.next_multiple_of(8)).min(len);
    };
    let espaco = if controle == 0 { 0 } else { len };
    if s.quer_credenciais(SOL_SOCKET, SO_PASSCRED) {
        if espaco >= 28 {
            poe(SCM_CREDENTIALS, &[s.pid_do_par(), 0, 0], &mut usado);
        } else {
            marca = u64::from(MSG_CTRUNC);
        }
    }
    let cabem = espaco.saturating_sub(usado).saturating_sub(16) / 4;
    let (fds, cortado) =
        files::instala_recebidos(cabem as usize, flags & MSG_CMSG_CLOEXEC != 0);
    if !fds.is_empty() {
        let fds: Vec<u32> = fds.iter().map(|&f| f as u32).collect();
        poe(SCM_RIGHTS, &fds, &mut usado);
    }
    if cortado {
        marca = u64::from(MSG_CTRUNC);
    }
    (usado, marca)
}

fn manda_msg(s: &Soquete, msg: u64, flags: u64) -> Result<usize, i64> {
    let [nome, nlen, iov, cnt, controle, clen] = campos(msg)?;
    let fds = descritores(controle, clen)?;
    let destino = (nome != 0 && nlen != 0)
        .then(|| le_endereco(nome, nlen))
        .transpose()?;
    let dados = junta(&blocos(iov, cnt)?);
    if !fds.is_empty() && s.dominio == AF_UNIX {
        // Num fluxo os descritores vão presos a um byte; sem dados, nada vai.
        if s.tipo == SOCK_STREAM && dados.is_empty() {
            return Ok(0);
        }
        files::anexa_descritores(&fds)?;
    }
    let r = s.send(&dados, flags as u32, destino.as_deref());
    files::passa::sobra();
    r
}

fn recebe_msg(s: &Soquete, msg: u64, flags: u64) -> Result<(usize, usize), i64> {
    let [nome, _, iov, cnt, controle, clen] = campos(msg)?;
    let v = blocos(iov, cnt)?;
    let mut dados = vec![0u8; v.iter().map(|b| b.1 as usize).sum()];
    let (n, total, de) = s.recv(&mut dados, flags as u32)?;
    espalha(&v, &dados[..n]);
    if nome != 0 {
        if de.is_empty() {
            // SAFETY: msg_namelen.
            unsafe { mem::write(msg + 8, 4, 0) };
        } else {
            grava_endereco(&de, nome, msg + 8);
        }
    }
    let marca = if total > n {
        u64::from(MSG_TRUNC)
    } else {
        0
    };
    let (usado, cortado) = grava_controle(s, controle, clen, flags);
    // SAFETY: msg_controllen e msg_flags.
    unsafe {
        mem::write(msg + 40, 8, usado);
        mem::write(msg + 48, 4, marca | cortado);
    }
    Ok((n, total))
}

pub fn sendmsg(fd: u64, msg: u64, flags: u64) -> i64 {
    ret(pega(fd).and_then(|s| manda_msg(&s, msg, flags)), |n| {
        n as i64
    })
}

pub fn recvmsg(fd: u64, msg: u64, flags: u64) -> i64 {
    ret(
        pega(fd).and_then(|s| recebe_msg(&s, msg, flags)),
        |(n, total)| {
            if flags as u32 & MSG_TRUNC != 0 {
                total as i64
            } else {
                n as i64
            }
        },
    )
}

/// sendmmsg: struct mmsghdr tem 64 bytes (msghdr + msg_len).
pub fn sendmmsg(fd: u64, vetor: u64, n: u64, flags: u64) -> i64 {
    let s = match pega(fd) {
        Ok(s) => s,
        Err(e) => return e,
    };
    for i in 0..n.min(UIO_MAXIOV) {
        let msg = vetor + 64 * i;
        match manda_msg(&s, msg, flags) {
            // SAFETY: msg_len.
            Ok(k) => unsafe { mem::write(msg + 56, 4, k as u64) },
            Err(e) => return if i == 0 { e } else { i as i64 },
        }
    }
    n.min(UIO_MAXIOV) as i64
}

/// recvmmsg. O prazo vale pelo SO_RCVTIMEO do socket.
pub fn recvmmsg(fd: u64, vetor: u64, n: u64, flags: u64) -> i64 {
    let s = match pega(fd) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let mut atuais = flags;
    for i in 0..n.min(UIO_MAXIOV) {
        let msg = vetor + 64 * i;
        match recebe_msg(&s, msg, atuais) {
            // SAFETY: msg_len.
            Ok((k, _)) => unsafe { mem::write(msg + 56, 4, k as u64) },
            Err(e) => return if i == 0 { e } else { i as i64 },
        }
        if flags & MSG_WAITFORONE != 0 {
            atuais |= u64::from(crate::files::soquete::MSG_DONTWAIT);
        }
    }
    n.min(UIO_MAXIOV) as i64
}

pub fn setsockopt(fd: u64, nivel: u64, nome: u64, valor: u64, len: u64) -> i64 {
    let r = pega(fd).and_then(|s| {
        if len > 1024 {
            return Err(-EINVAL);
        }
        if len != 0 && valor == 0 {
            return Err(-EFAULT);
        }
        // SAFETY: valor do convidado.
        s.setsockopt(nivel as u32, nome as u32, unsafe { bytes(valor, len) })
    });
    ret(r, |()| 0)
}

pub fn getsockopt(fd: u64, nivel: u64, nome: u64, valor: u64, plen: u64) -> i64 {
    let r = pega(fd).and_then(|s| s.getsockopt(nivel as u32, nome as u32));
    ret(r, |v| {
        if valor == 0 || plen == 0 {
            return -EFAULT;
        }
        // SAFETY: socklen_t e buffer do convidado.
        unsafe {
            let cabe = (mem::read(plen, 4) as usize).min(v.len());
            bytes(valor, cabe as u64).copy_from_slice(&v[..cabe]);
            mem::write(plen, 4, cabe as u64);
        }
        0
    })
}
