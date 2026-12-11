//! poll, ppoll, select, pselect6 e epoll.

use super::errno::{EFAULT, EINTR, EINVAL};
use crate::files::espera::{self, POLLERR, POLLHUP, POLLIN, POLLNVAL, POLLOUT};
use crate::{mem, sinais};
use std::time::{Duration, Instant};

const MAX_DESCRITORES: u64 = 4096;

/// Repete `ve` até haver resultado, o prazo acabar (`None`) ou um sinal rodar um handler.
fn ate<T>(prazo: Option<Duration>, mut ve: impl FnMut() -> Option<T>) -> Result<Option<T>, i64> {
    let inicio = Instant::now();
    let mut voltas = 0u32;
    loop {
        if let Some(r) = ve() {
            return Ok(Some(r));
        }
        if sinais::entrega() {
            return Err(-EINTR);
        }
        let passou = inicio.elapsed();
        if prazo.is_some_and(|p| passou >= p) {
            return Ok(None);
        }
        // Primeiro só cede a vez (resposta rápida em pipelines); depois dorme.
        voltas += 1;
        if voltas < 64 {
            std::thread::yield_now();
            continue;
        }
        let passo = if passou < Duration::from_secs(1) {
            Duration::from_millis(1)
        } else {
            Duration::from_millis(10)
        };
        sinais::dorme(prazo.map_or(passo, |p| passo.min(p - passou)));
    }
}

/// # Safety
/// `ts` é nulo ou aponta para 16 bytes do convidado.
unsafe fn le_par(ts: u64, fracao_por_segundo: u64) -> Result<Option<Duration>, i64> {
    if ts == 0 {
        return Ok(None);
    }
    // SAFETY: garantido por quem chama.
    let (s, f) = unsafe { (mem::read(ts, 8) as i64, mem::read(ts + 8, 8) as i64) };
    if s < 0 || f < 0 || f as u64 >= fracao_por_segundo {
        return Err(-EINVAL);
    }
    let nano = f as u64 * (1_000_000_000 / fracao_por_segundo);
    Ok(Some(Duration::new(s as u64, nano as u32)))
}

fn consulta(fds: u64, n: u64, prazo: Option<Duration>) -> i64 {
    if n > MAX_DESCRITORES {
        return -EINVAL;
    }
    if n != 0 && fds == 0 {
        return -EFAULT;
    }
    let passada = || {
        let mut prontos = 0i64;
        for i in 0..n {
            let p = fds + 8 * i;
            // SAFETY: struct pollfd do convidado.
            let (fd, quer) = unsafe { (mem::read(p, 4) as i32, mem::read(p + 4, 2) as u32) };
            let veio = if fd < 0 {
                0
            } else {
                espera::prontidao(fd as u64) & (quer | POLLERR | POLLHUP | POLLNVAL)
            };
            // SAFETY: idem.
            unsafe { mem::write(p + 6, 2, u64::from(veio)) };
            prontos += i64::from(veio != 0);
        }
        (prontos > 0).then_some(prontos)
    };
    match ate(prazo, passada) {
        Ok(r) => r.unwrap_or(0),
        Err(e) => e,
    }
}

/// poll(fds, nfds, timeout_ms).
pub fn poll(fds: u64, n: u64, ms: u64) -> i64 {
    let ms = ms as i32;
    consulta(
        fds,
        n,
        (ms >= 0).then(|| Duration::from_millis(ms as u64)),
    )
}

/// ppoll(fds, nfds, timespec, sigmask).
pub fn ppoll(fds: u64, n: u64, ts: u64, mascara: u64) -> i64 {
    // SAFETY: timespec do convidado.
    let prazo = match unsafe { le_par(ts, 1_000_000_000) } {
        Ok(p) => p,
        Err(e) => return e,
    };
    sinais::com_mascara(mascara, || consulta(fds, n, prazo))
}

/// Conjuntos de select: leitura, escrita e exceção (este nunca fica pronto).
fn seleciona(n: u64, conjuntos: [u64; 3], prazo: Option<Duration>) -> i64 {
    if n > MAX_DESCRITORES {
        return -EINVAL;
    }
    let palavras = n.div_ceil(64) as usize;
    let pedidos: [Vec<u64>; 3] = conjuntos.map(|c| {
        (0..palavras)
            // SAFETY: fd_set do convidado com ao menos `n` bits.
            .map(|i| {
                if c == 0 {
                    0
                } else {
                    unsafe { mem::read(c + 8 * i as u64, 8) }
                }
            })
            .collect()
    });
    let marcas = [POLLIN | POLLHUP | POLLERR, POLLOUT | POLLERR, 0];
    let mut achados: [Vec<u64>; 3] = std::array::from_fn(|_| vec![0; palavras]);
    let mut ruim = false;
    let passada = || {
        let mut total = 0i64;
        for fd in 0..n {
            let (w, b) = ((fd / 64) as usize, 1u64 << (fd % 64));
            if pedidos.iter().all(|p| p[w] & b == 0) {
                continue;
            }
            let pronto = espera::prontidao(fd);
            if pronto & POLLNVAL != 0 {
                ruim = true;
                return Some(0);
            }
            for k in 0..3 {
                if pedidos[k][w] & b != 0 && pronto & marcas[k] != 0 {
                    achados[k][w] |= b;
                    total += 1;
                }
            }
        }
        (total > 0).then_some(total)
    };
    let total = match ate(prazo, passada) {
        Ok(r) => r.unwrap_or(0),
        Err(e) => return e,
    };
    if ruim {
        return -super::errno::EBADF;
    }
    for (c, v) in conjuntos.into_iter().zip(achados) {
        if c != 0 {
            for (i, x) in v.into_iter().enumerate() {
                // SAFETY: fd_set do convidado.
                unsafe { mem::write(c + 8 * i as u64, 8, x) };
            }
        }
    }
    total
}

/// O Linux devolve no próprio timeout o tempo que sobrou.
fn sobra(ts: u64, prazo: Option<Duration>, inicio: Instant, fracao: u64) {
    if let Some(p) = prazo {
        let resto = p.saturating_sub(inicio.elapsed());
        let f = u64::from(resto.subsec_nanos()) / (1_000_000_000 / fracao);
        // SAFETY: mesmo struct de onde o prazo foi lido.
        unsafe {
            mem::write(ts, 8, resto.as_secs());
            mem::write(ts + 8, 8, f);
        }
    }
}

/// select(nfds, readfds, writefds, exceptfds, timeval).
pub fn select(n: u64, r: u64, w: u64, e: u64, tv: u64) -> i64 {
    // SAFETY: timeval do convidado.
    let prazo = match unsafe { le_par(tv, 1_000_000) } {
        Ok(p) => p,
        Err(e) => return e,
    };
    let inicio = Instant::now();
    let ret = seleciona(n, [r, w, e], prazo);
    sobra(tv, prazo, inicio, 1_000_000);
    ret
}

/// pselect6: o sexto argumento é {ponteiro da máscara, tamanho}.
pub fn pselect6(n: u64, r: u64, w: u64, e: u64, ts: u64, sig: u64) -> i64 {
    // SAFETY: timespec do convidado.
    let prazo = match unsafe { le_par(ts, 1_000_000_000) } {
        Ok(p) => p,
        Err(e) => return e,
    };
    // SAFETY: struct de 16 bytes do convidado.
    let mascara = if sig == 0 {
        0
    } else {
        unsafe { mem::read(sig, 8) }
    };
    let inicio = Instant::now();
    let ret = sinais::com_mascara(mascara, || seleciona(n, [r, w, e], prazo));
    sobra(ts, prazo, inicio, 1_000_000_000);
    ret
}

/// epoll_ctl(epfd, op, fd, event). `struct epoll_event` tem 12 bytes no x86-64.
pub fn epoll_ctl(epfd: u64, op: u64, fd: u64, ev: u64) -> i64 {
    const CTL_DEL: u64 = 2;
    if op != CTL_DEL && ev == 0 {
        return -EFAULT;
    }
    let dados = if op == CTL_DEL {
        (0, 0)
    } else {
        // SAFETY: struct epoll_event do convidado.
        unsafe { (mem::read(ev, 4) as u32, mem::read(ev + 4, 8)) }
    };
    espera::controla(epfd, op, fd, dados)
}

/// epoll_wait e epoll_pwait (`mascara` 0 no primeiro).
pub fn epoll_wait(epfd: u64, saida: u64, max: u64, ms: u64, mascara: u64) -> i64 {
    if max as i32 <= 0 {
        return -EINVAL;
    }
    let ms = ms as i32;
    let prazo = (ms >= 0).then(|| Duration::from_millis(ms as u64));
    let max = (max as usize).min(MAX_DESCRITORES as usize);
    sinais::com_mascara(mascara, || {
        let passada = || match espera::colhe(epfd, max) {
            Ok(v) if v.is_empty() => None,
            r => Some(r),
        };
        match ate(prazo, passada) {
            Ok(Some(Ok(v))) => {
                for (i, (eventos, dados)) in v.iter().enumerate() {
                    let p = saida + 12 * i as u64;
                    // SAFETY: vetor de epoll_event do convidado com `max` posições.
                    unsafe {
                        mem::write(p, 4, u64::from(*eventos));
                        mem::write(p + 4, 8, *dados);
                    }
                }
                v.len() as i64
            }
            Ok(Some(Err(e))) | Err(e) => e,
            Ok(None) => 0,
        }
    })
}
