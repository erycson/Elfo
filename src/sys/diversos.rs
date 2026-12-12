//! eventfd, timerfd, memfd, pidfd, splice e outras syscalls miúdas.

use super::errno::*;
use crate::files::{self, O_CLOEXEC, O_NONBLOCK, Objeto, Stat, ops};
use crate::{arvore, mem, processo, sinais};
use std::sync::Arc;

const CHUNK: usize = 64 << 10;
const NS: u64 = 1_000_000_000;

fn instala(o: Result<Arc<Objeto>, i64>, cloexec: bool) -> i64 {
    o.map_or_else(|e| e, |o| files::instala_objeto(o, cloexec))
}

pub fn eventfd(inicial: u64, flags: u64) -> i64 {
    const EFD_SEMAPHORE: u64 = 1;
    if flags & !(EFD_SEMAPHORE | O_NONBLOCK | O_CLOEXEC) != 0 {
        return -EINVAL;
    }
    let o = Objeto::evento(
        inicial & 0xffff_ffff,
        flags & EFD_SEMAPHORE != 0,
        flags & O_NONBLOCK != 0,
    );
    instala(o, flags & O_CLOEXEC != 0)
}

/// A fila POSIX aberta em `fd`.
fn fila_de(fd: u64) -> Result<Arc<Objeto>, i64> {
    files::objeto(fd)
        .filter(|o| o.fila_mq().is_some())
        .ok_or(-EBADF)
}

pub fn mq_open(nome: u64, oflag: u64, attr: u64) -> i64 {
    // SAFETY: nome C do convidado.
    let n = unsafe { mem::cstr(nome, 256) };
    let nb = oflag & O_NONBLOCK != 0;
    crate::sysv::mq_abre(&n, oflag, attr).map_or_else(
        |e| e,
        |q| files::instala_objeto(Objeto::mq(q, nb), oflag & O_CLOEXEC != 0),
    )
}

pub fn mq_unlink(nome: u64) -> i64 {
    // SAFETY: nome C do convidado.
    crate::sysv::mq_unlink(&unsafe { mem::cstr(nome, 256) })
}

pub fn mq_timedsend(fd: u64, msg: u64, len: u64, prio: u64, ts: u64) -> i64 {
    match fila_de(fd) {
        Ok(o) => o.fila_mq().map_or(-EBADF, |q| {
            q.envia(
                msg,
                len,
                prio,
                ts,
                o.sem_espera.load(std::sync::atomic::Ordering::Relaxed),
            )
        }),
        Err(e) => e,
    }
}

pub fn mq_timedreceive(fd: u64, buf: u64, len: u64, prio: u64, ts: u64) -> i64 {
    match fila_de(fd) {
        Ok(o) => o.fila_mq().map_or(-EBADF, |q| {
            q.recebe(
                buf,
                len,
                prio,
                ts,
                o.sem_espera.load(std::sync::atomic::Ordering::Relaxed),
            )
        }),
        Err(e) => e,
    }
}

pub fn mq_notify(fd: u64, sev: u64) -> i64 {
    match fila_de(fd) {
        Ok(o) => o.fila_mq().map_or(-EBADF, |q| q.notifica(sev)),
        Err(e) => e,
    }
}

pub fn mq_getsetattr(fd: u64, novo: u64, velho: u64) -> i64 {
    match fila_de(fd) {
        Ok(o) => o
            .fila_mq()
            .map_or(-EBADF, |q| q.atributos(novo, velho, &o.sem_espera)),
        Err(e) => e,
    }
}

pub fn inotify_init(flags: u64) -> i64 {
    const IN_NONBLOCK: u64 = 0o4000;
    const IN_CLOEXEC: u64 = 0o2000000;
    if flags & !(IN_NONBLOCK | IN_CLOEXEC) != 0 {
        return -EINVAL;
    }
    instala(
        Objeto::inotify(flags & IN_NONBLOCK != 0),
        flags & IN_CLOEXEC != 0,
    )
}

pub fn inotify_add_watch(fd: u64, path: u64, mask: u64) -> i64 {
    use files::inotify::{IN_DONT_FOLLOW, IN_ISDIR, IN_ONLYDIR};
    let Some(o) = files::objeto(fd) else {
        return -EBADF;
    };
    let Some(i) = o.vigia() else {
        return -EINVAL;
    };
    let mask = mask as u32;
    let r = super::fs::guest_path(path).and_then(|p| {
        let segue = mask & IN_DONT_FOLLOW == 0;
        let g = ops::com_caminho(ops::AT_FDCWD, &p, segue, |g| {
            ops::stat_guest(g).map(|s| (g.to_string(), s.eh_dir()))
        })?;
        if mask & IN_ONLYDIR != 0 && !g.1 {
            return Err(-ENOTDIR);
        }
        i.add(&g.0, mask & !IN_ISDIR)
    });
    r.map_or_else(|e| e, i64::from)
}

pub fn inotify_rm_watch(fd: u64, wd: u64) -> i64 {
    let Some(o) = files::objeto(fd) else {
        return -EBADF;
    };
    o.vigia()
        .map_or(-EINVAL, |v| v.remove(wd as i32).map_or_else(|e| e, |()| 0))
}

pub fn timerfd_create(clock: u64, flags: u64) -> i64 {
    if flags & !(O_NONBLOCK | O_CLOEXEC) != 0 {
        return -EINVAL;
    }
    instala(
        Objeto::relogio(clock, flags & O_NONBLOCK != 0),
        flags & O_CLOEXEC != 0,
    )
}

/// Um `struct itimerspec`: (intervalo, valor) em ns.
fn le_itimerspec(ptr: u64) -> Result<(u64, u64), i64> {
    if ptr == 0 {
        return Err(-EFAULT);
    }
    // SAFETY: struct de 4 longs do convidado.
    let v: [u64; 4] = std::array::from_fn(|i| unsafe { mem::read(ptr + 8 * i as u64, 8) });
    if v[1] >= NS || v[3] >= NS || (v[0] as i64) < 0 || (v[2] as i64) < 0 {
        return Err(-EINVAL);
    }
    let ns = |s: u64, n: u64| s.saturating_mul(NS).saturating_add(n);
    Ok((ns(v[0], v[1]), ns(v[2], v[3])))
}

fn grava_itimerspec(ptr: u64, (intervalo, valor): (u64, u64)) {
    for (i, x) in [intervalo / NS, intervalo % NS, valor / NS, valor % NS]
        .into_iter()
        .enumerate()
    {
        // SAFETY: struct de 4 longs do convidado.
        unsafe { mem::write(ptr + 8 * i as u64, 8, x) };
    }
}

pub fn timerfd_settime(fd: u64, flags: u64, novo: u64, velho: u64) -> i64 {
    let Some(o) = files::objeto(fd) else {
        return -EINVAL;
    };
    let r = le_itimerspec(novo).and_then(|(i, v)| o.arma(flags, i, v));
    match r {
        Ok(antes) => {
            if velho != 0 {
                grava_itimerspec(velho, antes);
            }
            0
        }
        Err(e) => e,
    }
}

pub fn timerfd_gettime(fd: u64, ptr: u64) -> i64 {
    let Some(o) = files::objeto(fd) else {
        return -EINVAL;
    };
    match o.consulta() {
        Ok(v) if ptr != 0 => {
            grava_itimerspec(ptr, v);
            0
        }
        Ok(_) => -EFAULT,
        Err(e) => e,
    }
}

pub fn memfd_create(nome: u64, flags: u64) -> i64 {
    const CLOEXEC: u64 = 1;
    const ALLOW_SEALING: u64 = 2;
    // HUGETLB não muda o que o programa vê.
    if flags & !(CLOEXEC | ALLOW_SEALING | 4 | (0x3f << 26)) != 0 {
        return -EINVAL;
    }
    match super::fs::guest_path(nome) {
        Ok(n) if n.len() <= 249 => {
            files::memfd(&n, flags & CLOEXEC != 0, flags & ALLOW_SEALING != 0)
        }
        Ok(_) => -EINVAL,
        Err(e) => e,
    }
}

pub fn pidfd_open(pid: u64, flags: u64) -> i64 {
    if flags & !O_NONBLOCK != 0 || pid as i32 <= 0 {
        return -EINVAL;
    }
    let Some(pid) = arvore::real(pid as u32) else {
        return -ESRCH;
    };
    if pid != std::process::id() && !arvore::pids().contains(&pid) {
        return -ESRCH;
    }
    instala(Objeto::processo(pid, flags & O_NONBLOCK != 0), true)
}

fn pid_de(fd: u64) -> Result<u32, i64> {
    files::objeto(fd).and_then(|o| o.pid()).ok_or(-EBADF)
}

pub fn pidfd_send_signal(fd: u64, sinal: u64) -> i64 {
    pid_de(fd).map_or_else(|e| e, |p| sinais::kill(u64::from(arvore::virt(p)), sinal))
}

/// waitid, com `P_PIDFD`.
pub fn waitid(tipo: u64, id: u64, info: u64, opcoes: u64, rusage: u64) -> i64 {
    const P_PID: u64 = 1;
    const P_PIDFD: u64 = 3;
    if tipo != P_PIDFD {
        return processo::waitid(tipo, id, info, opcoes, rusage);
    }
    pid_de(id).map_or_else(
        |e| e,
        |p| processo::waitid(P_PID, u64::from(arvore::virt(p)), info, opcoes, rusage),
    )
}

pub fn close_range(primeiro: u64, ultimo: u64, flags: u64) -> i64 {
    const UNSHARE: u64 = 2;
    const CLOEXEC: u64 = 4;
    if flags & !(UNSHARE | CLOEXEC) != 0 || primeiro > ultimo {
        return -EINVAL;
    }
    for fd in files::fd_numbers() {
        if (primeiro..=ultimo).contains(&fd) {
            if flags & CLOEXEC != 0 {
                files::marca_cloexec(fd, true);
            } else {
                files::close(fd);
            }
        }
    }
    0
}

pub fn openat2(dirfd: u64, caminho: u64, how: u64, tam: u64) -> i64 {
    if how == 0 || tam < 24 {
        return -EINVAL;
    }
    // SAFETY: struct open_how do convidado.
    let [flags, mode, resolve] =
        std::array::from_fn(|i| unsafe { mem::read(how + 8 * i as u64, 8) });
    // Sem as restrições de resolução, quem pede cai no openat.
    if resolve != 0 {
        return -ENOSYS;
    }
    super::fs::openat(dirfd, caminho, flags, mode)
}

pub fn statx(dirfd: u64, caminho: u64, flags: u64, buf: u64) -> i64 {
    const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
    const AT_EMPTY_PATH: u64 = 0x1000;
    const BASICOS: u64 = 0x7ff;
    let p = match super::fs::guest_path(caminho) {
        Ok(p) => p,
        Err(_) if caminho == 0 && flags & AT_EMPTY_PATH != 0 => String::new(),
        Err(e) => return e,
    };
    let s: Result<Stat, i64> = if p.is_empty() && flags & AT_EMPTY_PATH != 0 {
        if dirfd as u32 == ops::AT_FDCWD as u32 {
            ops::stat_at(dirfd, ".", true)
        } else {
            files::fstat(dirfd)
        }
    } else {
        ops::stat_at(dirfd, &p, flags & AT_SYMLINK_NOFOLLOW == 0)
    };
    let s = match s {
        Ok(s) => s,
        Err(e) => return e,
    };
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: struct statx de 256 bytes do convidado.
    let d = unsafe { mem::slice_mut(buf, 256) };
    d.fill(0);
    let mut poe = |off: usize, v: &[u8]| d[off..off + v.len()].copy_from_slice(v);
    poe(0, &(BASICOS as u32).to_le_bytes());
    poe(4, &4096u32.to_le_bytes());
    poe(16, &(s.nlink as u32).to_le_bytes());
    poe(20, &s.uid.to_le_bytes());
    poe(24, &s.gid.to_le_bytes());
    poe(28, &(s.mode as u16).to_le_bytes());
    poe(32, &s.ino.to_le_bytes());
    poe(40, &s.size.to_le_bytes());
    poe(48, &s.blocks.to_le_bytes());
    for (off, t) in [(64, s.atime), (96, s.ctime), (112, s.mtime)] {
        poe(off, &t.seg.to_le_bytes());
        poe(off + 8, &(t.nano as u32).to_le_bytes());
    }
    // st_rdev no formato do Linux (major:minor).
    poe(128, &((s.rdev >> 8) as u32 & 0xfff).to_le_bytes());
    poe(132, &(s.rdev as u32 & 0xff).to_le_bytes());
    poe(140, &(s.dev.max(1) as u32).to_le_bytes());
    0
}

/// splice(fd_in, off_in, fd_out, off_out, len, flags): um bloco por chamada, como o Linux pode.
pub fn splice(a: [u64; 6]) -> i64 {
    const NONBLOCK: u64 = 2;
    let [entra, off_in, sai, off_out, len, flags] = a;
    let mut buf = vec![0u8; (len as usize).min(CHUNK)];
    if buf.is_empty() {
        return 0;
    }
    // SAFETY: loff_t do convidado, quando não nulo.
    let le_off = |p: u64| (p != 0).then(|| unsafe { mem::read(p, 8) });
    let (pi, po) = (le_off(off_in), le_off(off_out));
    let n = match pi {
        Some(o) => match files::pread(entra, o, &mut buf) {
            Ok(n) => n as i64,
            Err(e) => return e,
        },
        None => {
            if flags & NONBLOCK != 0 && files::espera::prontidao(entra) & 1 == 0 {
                return -EAGAIN;
            }
            files::read(entra, &mut buf)
        }
    };
    if n <= 0 {
        return n;
    }
    let mut feito = 0;
    while feito < n as usize {
        let dados = &buf[feito..n as usize];
        let w = match po {
            Some(o) => files::pwrite(sai, o + feito as u64, dados).map_or_else(|e| e, |n| n as i64),
            None => super::io::write_bytes(sai, dados),
        };
        if w <= 0 {
            if feito == 0 {
                return w;
            }
            break;
        }
        feito += w as usize;
    }
    for (p, antes) in [(off_in, pi), (off_out, po)] {
        if let Some(o) = antes {
            // SAFETY: mesmo loff_t.
            unsafe { mem::write(p, 8, o + feito as u64) };
        }
    }
    feito as i64
}

/// process_vm_readv/writev: no próprio processo ou noutro da árvore.
pub fn process_vm(a: [u64; 6], escreve: bool) -> i64 {
    let [pid, local, n_local, remoto, n_remoto, flags] = a;
    if flags != 0 || n_local > 1024 || n_remoto > 1024 {
        return -EINVAL;
    }
    let Some(pid) = arvore::real(pid as u32) else {
        return -ESRCH;
    };
    if pid != std::process::id() && !arvore::pids().contains(&pid) {
        return -ESRCH;
    }
    let iov = |p: u64, n: u64| -> Vec<(u64, usize)> {
        (0..n)
            .map(|i| {
                // SAFETY: vetor de iovec do convidado.
                let (base, len) =
                    unsafe { (mem::read(p + 16 * i, 8), mem::read(p + 16 * i + 8, 8)) };
                (base, len as usize)
            })
            .collect()
    };
    processo::copia_memoria(pid, &iov(local, n_local), &iov(remoto, n_remoto), escreve)
}
