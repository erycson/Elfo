//! futex: filas de espera na memória do loader; cada thread dorme no próprio evento.
//!
//! Entre processos do `fork` (futex sem `FUTEX_PRIVATE_FLAG`) a fila é de cada processo: quem
//! espera acorda de tempos em tempos, o que o Linux permite (despertar espúrio).

use crate::sys::errno::{EAGAIN, EFAULT, EINTR, EINVAL, ENOSYS, EPERM, ERESTART, ETIMEDOUT};
use crate::sys::relogio;
use crate::{mem, processo, sinais, threads};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const WAIT: u64 = 0;
const WAKE: u64 = 1;
const REQUEUE: u64 = 3;
const CMP_REQUEUE: u64 = 4;
const WAKE_OP: u64 = 5;
const LOCK_PI: u64 = 6;
const UNLOCK_PI: u64 = 7;
const TRYLOCK_PI: u64 = 8;
const WAIT_BITSET: u64 = 9;
const WAKE_BITSET: u64 = 10;
const PRIVATE: u64 = 128;
const RELOGIO_REAL: u64 = 256;
const TODOS: u32 = u32::MAX;

const COM_ESPERA: u32 = 0x8000_0000;
const DONO_MORREU: u32 = 0x4000_0000;
const MASCARA_TID: u32 = 0x3fff_ffff;

struct Espera {
    thread: usize,
    mascara: u32,
    acordado: AtomicBool,
}

static FILA: Mutex<Vec<(u64, Arc<Espera>)>> = Mutex::new(Vec::new());

fn fila() -> MutexGuard<'static, Vec<(u64, Arc<Espera>)>> {
    FILA.lock().expect("mutex de futex envenenado")
}

/// No filho do fork não há ninguém esperando.
pub fn no_filho() {
    fila().clear();
}

/// # Safety
/// `addr` aponta para um u32 alinhado do convidado.
unsafe fn palavra<'a>(addr: u64) -> &'a AtomicU32 {
    // SAFETY: garantido por quem chama.
    unsafe { AtomicU32::from_ptr(addr as *mut u32) }
}

fn valida(addr: u64) -> Result<(), i64> {
    match addr {
        0 => Err(-EFAULT),
        a if !a.is_multiple_of(4) => Err(-EINVAL),
        _ => Ok(()),
    }
}

fn retira(e: &Arc<Espera>) -> bool {
    let mut f = fila();
    let antes = f.len();
    f.retain(|(_, x)| !Arc::ptr_eq(x, e));
    f.len() != antes
}

/// Dorme na fila de `addr` enquanto o valor for `val`.
fn espera(
    addr: u64,
    val: u32,
    mascara: u32,
    prazo: Option<Duration>,
    entre_processos: bool,
) -> i64 {
    let inicio = Instant::now();
    let e = Arc::new(Espera {
        thread: threads::indice(),
        mascara,
        acordado: AtomicBool::new(false),
    });
    {
        let mut f = fila();
        // SAFETY: validado por quem chama.
        if unsafe { palavra(addr) }.load(Ordering::SeqCst) != val {
            return -EAGAIN;
        }
        f.push((addr, Arc::clone(&e)));
    }
    loop {
        if e.acordado.load(Ordering::SeqCst) {
            return 0;
        }
        if threads::morrendo() || sinais::pendente() {
            return match (retira(&e), prazo) {
                (false, _) => 0,
                (true, None) => -ERESTART,
                (true, Some(_)) => -EINTR,
            };
        }
        let passou = inicio.elapsed();
        if prazo.is_some_and(|p| passou >= p) {
            return if retira(&e) { -ETIMEDOUT } else { 0 };
        }
        let mut passo = prazo.map_or(Duration::from_secs(60), |p| p - passou);
        if entre_processos {
            // SAFETY: validado por quem chama.
            let mudou = unsafe { palavra(addr) }.load(Ordering::SeqCst) != val;
            if mudou || passou >= Duration::from_millis(10) {
                retira(&e);
                return 0;
            }
            passo = passo.min(Duration::from_millis(1));
        }
        sinais::dorme(passo);
    }
}

fn acorda_com(f: &mut Vec<(u64, Arc<Espera>)>, addr: u64, quantos: u32, mascara: u32) -> i64 {
    let mut n = 0;
    f.retain(|(a, e)| {
        if n >= quantos || *a != addr || e.mascara & mascara == 0 {
            return true;
        }
        e.acordado.store(true, Ordering::SeqCst);
        threads::acorda(e.thread);
        n += 1;
        false
    });
    i64::from(n)
}

pub fn acorda(addr: u64, quantos: u32) -> i64 {
    acorda_com(&mut fila(), addr, quantos, TODOS)
}

/// FUTEX_WAKE_OP: altera `addr2`, acorda `addr` e, conforme o valor antigo, também `addr2`.
fn wake_op(addr: u64, n: u32, n2: u32, addr2: u64, op: u32) -> i64 {
    let (tipo, cmp) = (op >> 28, (op >> 24) & 0xf);
    // Os argumentos têm 12 bits com sinal.
    let estende = |v: u32| ((v << 20) as i32) >> 20;
    let mut arg = estende((op >> 12) & 0xfff);
    let comparado = estende(op & 0xfff);
    if tipo & 8 != 0 {
        arg = 1i32.wrapping_shl(arg as u32);
    }
    let mut f = fila();
    // SAFETY: validado por quem chama.
    let p = unsafe { palavra(addr2) };
    let arg = arg as u32;
    let antigo = match tipo & 7 {
        0 => p.swap(arg, Ordering::SeqCst),
        1 => p.fetch_add(arg, Ordering::SeqCst),
        2 => p.fetch_or(arg, Ordering::SeqCst),
        3 => p.fetch_and(!arg, Ordering::SeqCst),
        4 => p.fetch_xor(arg, Ordering::SeqCst),
        _ => return -ENOSYS,
    } as i32;
    let vale = match cmp {
        0 => antigo == comparado,
        1 => antigo != comparado,
        2 => antigo < comparado,
        3 => antigo <= comparado,
        4 => antigo > comparado,
        5 => antigo >= comparado,
        _ => return -ENOSYS,
    };
    let mut total = acorda_com(&mut f, addr, n, TODOS);
    if vale {
        total += acorda_com(&mut f, addr2, n2, TODOS);
    }
    total
}

/// Mutex com herança de prioridade: aqui só o bloqueio (o Windows não deixa herdar prioridade).
fn trava_pi(addr: u64, tentar: bool, prazo: Option<Duration>, entre: bool) -> i64 {
    // SAFETY: validado por quem chama.
    let p = unsafe { palavra(addr) };
    let eu = threads::gettid();
    let inicio = Instant::now();
    loop {
        let v = p.load(Ordering::SeqCst);
        if v & MASCARA_TID == 0 {
            let novo = eu | (v & (COM_ESPERA | DONO_MORREU));
            if p.compare_exchange(v, novo, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return 0;
            }
            continue;
        }
        if tentar {
            return -EAGAIN;
        }
        let marcado = v | COM_ESPERA;
        if v != marcado
            && p.compare_exchange(v, marcado, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
        {
            continue;
        }
        let resta = prazo.map(|t| t.saturating_sub(inicio.elapsed()));
        match espera(addr, marcado, TODOS, resta, entre) {
            r if r == -ETIMEDOUT || r == -ERESTART || r == -EINTR => return r,
            _ => {}
        }
    }
}

fn solta_pi(addr: u64) -> i64 {
    // SAFETY: validado por quem chama.
    let p = unsafe { palavra(addr) };
    if p.load(Ordering::SeqCst) & MASCARA_TID != threads::gettid() {
        return -EPERM;
    }
    p.store(0, Ordering::SeqCst);
    acorda(addr, 1);
    0
}

/// # Safety
/// `ts` é nulo ou aponta para struct timespec do convidado.
unsafe fn le_prazo(ts: u64) -> Result<Option<Duration>, i64> {
    if ts == 0 {
        return Ok(None);
    }
    // SAFETY: garantido por quem chama.
    let (s, n) = unsafe { (mem::read(ts, 8) as i64, mem::read(ts + 8, 8)) };
    if s < 0 || n >= 1_000_000_000 {
        return Err(-EINVAL);
    }
    Ok(Some(Duration::new(s as u64, n as u32)))
}

/// futex(uaddr, op, val, timeout | val2, uaddr2, val3).
pub fn futex(addr: u64, op: u64, val: u64, prazo: u64, addr2: u64, val3: u64) -> i64 {
    if let Err(e) = valida(addr) {
        return e;
    }
    let cmd = op & 0x7f;
    let entre = op & PRIVATE == 0 && processo::tem_parentes();
    let val = val as u32;
    // Prazo absoluto vira o que falta a partir de agora.
    let absoluto = |relogio_id: u64| {
        // SAFETY: timespec do convidado.
        unsafe { le_prazo(prazo) }.map(|p| {
            p.map(|fim| fim.saturating_sub(relogio(relogio_id).unwrap_or_default()))
        })
    };
    let relogio_id = if op & RELOGIO_REAL != 0 { 0 } else { 1 };
    let dois = || valida(addr2);
    let r = match cmd {
        // SAFETY: timespec do convidado, relativo.
        WAIT => unsafe { le_prazo(prazo) }.map(|p| espera(addr, val, TODOS, p, entre)),
        WAIT_BITSET if val3 as u32 == 0 => Err(-EINVAL),
        WAIT_BITSET => absoluto(relogio_id).map(|p| espera(addr, val, val3 as u32, p, entre)),
        WAKE => Ok(acorda(addr, val)),
        WAKE_BITSET if val3 as u32 == 0 => Err(-EINVAL),
        WAKE_BITSET => Ok(acorda_com(&mut fila(), addr, val, val3 as u32)),
        REQUEUE | CMP_REQUEUE => dois().and_then(|()| {
            let mut f = fila();
            // SAFETY: validado acima.
            if cmd == CMP_REQUEUE && unsafe { palavra(addr) }.load(Ordering::SeqCst) != val3 as u32
            {
                return Err(-EAGAIN);
            }
            let mut n = acorda_com(&mut f, addr, val, TODOS);
            let mut mudar = prazo as u32;
            for (a, _) in f.iter_mut() {
                if *a == addr && mudar > 0 {
                    *a = addr2;
                    mudar -= 1;
                    n += 1;
                }
            }
            Ok(n)
        }),
        WAKE_OP => dois().map(|()| wake_op(addr, val, prazo as u32, addr2, val3 as u32)),
        // O prazo do LOCK_PI é absoluto em CLOCK_REALTIME.
        LOCK_PI => absoluto(0).map(|p| trava_pi(addr, false, p, entre)),
        TRYLOCK_PI => Ok(trava_pi(addr, true, None, entre)),
        UNLOCK_PI => Ok(solta_pi(addr)),
        _ => Err(-ENOSYS),
    };
    r.unwrap_or_else(|e| e)
}

/// Thread que morre segurando travas robustas: marca o dono morto e acorda quem espera.
pub fn morreu(cabeca: u64, tid: u32) {
    if cabeca == 0 {
        return;
    }
    // SAFETY: struct robust_list_head registrada pelo convidado.
    let (mut no, desloc, pendente) = unsafe {
        (
            mem::read(cabeca, 8),
            mem::read(cabeca + 8, 8),
            mem::read(cabeca + 16, 8),
        )
    };
    let solta = |no: u64| {
        let addr = no.wrapping_add(desloc);
        if valida(addr).is_err() {
            return;
        }
        // SAFETY: palavra do mutex robusto, dentro da estrutura do convidado.
        let p = unsafe { palavra(addr) };
        let v = p.load(Ordering::SeqCst);
        if v & MASCARA_TID == tid {
            p.store((v & COM_ESPERA) | DONO_MORREU, Ordering::SeqCst);
            if v & COM_ESPERA != 0 {
                acorda(addr, 1);
            }
        }
    };
    // O kernel também limita o tamanho da lista, contra ciclos.
    for _ in 0..2048 {
        if no == 0 || no == cabeca {
            break;
        }
        // SAFETY: nó da lista do convidado.
        let proximo = unsafe { mem::read(no, 8) };
        if no != pendente {
            solta(no);
        }
        no = proximo;
    }
    if pendente != 0 {
        solta(pendente);
    }
}
