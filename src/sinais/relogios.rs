//! Temporizadores do processo: alarm, setitimer e timer_create. Uma thread do host dispara os
//! sinais; os de CPU (ITIMER_VIRTUAL/PROF) são conferidos de tempos em tempos.

use super::{Info, SIGALRM};
use crate::sys::errno::{EAGAIN, EINVAL};
use crate::sys::relogio;
use crate::{mem, threads};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use windows_sys::Win32::Foundation::{FILETIME, HANDLE};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, GetCurrentProcess,
    GetProcessTimes, INFINITE, SetEvent, SetWaitableTimer, TIMER_ALL_ACCESS,
    WaitForMultipleObjects,
};

const SIGVTALRM: u32 = 26;
const SIGPROF: u32 = 27;
const SI_KERNEL: i32 = 128;
const SI_TIMER: i32 = -2;
const SIGEV_SIGNAL: u64 = 0;
const SIGEV_NONE: u64 = 1;
const SIGEV_THREAD_ID: u64 = 4;
const TIMER_ABSTIME: u64 = 1;
/// Identificadores de itimer abaixo dos de timer_create.
const ITIMERS: usize = 3;
const MAXIMO: usize = 64;

#[derive(Clone, Copy)]
struct Alarme {
    /// Relógio do Linux (0 real, 1 monotônico, 2 CPU do processo).
    relogio: u64,
    /// Instante em que dispara; None = parado.
    quando: Option<Duration>,
    intervalo: Duration,
    sinal: u32,
    codigo: i32,
    valor: u64,
    thread: Option<u32>,
    atrasos: u64,
    usado: bool,
}

const VAZIO: Alarme = Alarme {
    relogio: 1,
    quando: None,
    intervalo: Duration::ZERO,
    sinal: 0,
    codigo: SI_TIMER,
    valor: 0,
    thread: None,
    atrasos: 0,
    usado: false,
};

static ALARMES: Mutex<Vec<Alarme>> = Mutex::new(Vec::new());
/// Evento que acorda a thread quando um alarme muda. Fica sinalizado até ela esperar, então
/// nenhuma mudança se perde.
static MUDOU: AtomicUsize = AtomicUsize::new(0);
static THREAD_VIVA: Mutex<u32> = Mutex::new(0);

fn alarmes() -> MutexGuard<'static, Vec<Alarme>> {
    let mut v = ALARMES.lock().expect("mutex de alarmes envenenado");
    if v.is_empty() {
        for (sinal, relogio) in [(SIGALRM, 1), (SIGVTALRM, 2), (SIGPROF, 2)] {
            v.push(Alarme {
                sinal,
                relogio,
                codigo: SI_KERNEL,
                usado: true,
                ..VAZIO
            });
        }
    }
    v
}

/// No filho do fork os temporizadores não são herdados, e a thread que os servia não existe.
pub fn no_filho() {
    alarmes().clear();
    *THREAD_VIVA.lock().expect("mutex de alarmes envenenado") = 0;
}

/// execve: os de timer_create somem; os itimers continuam.
pub fn no_exec() {
    alarmes().truncate(ITIMERS);
}

fn agora(id: u64) -> Duration {
    if id == 2 || id == 3 {
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut c, mut s, mut k, mut u) = (zero, zero, zero, zero);
        // SAFETY: ponteiros de saída válidos; pseudo-handle do processo.
        unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut s, &mut k, &mut u) };
        let t = |f: FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
        return Duration::from_nanos((t(k) + t(u)) * 100);
    }
    relogio(id).unwrap_or_default()
}

fn garante_thread() {
    let mut viva = THREAD_VIVA.lock().expect("mutex de alarmes envenenado");
    if *viva == std::process::id() {
        return;
    }
    // SAFETY: evento anônimo de reset automático. No filho do fork o do pai fica para trás.
    let e = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    MUDOU.store(e as usize, SeqCst);
    let r = std::thread::Builder::new()
        .stack_size(64 << 10)
        .spawn(serve);
    if r.is_ok() {
        *viva = std::process::id();
    }
}

fn serve() {
    // SAFETY: temporizador anônimo de alta resolução.
    let relogio = unsafe {
        CreateWaitableTimerExW(
            std::ptr::null(),
            std::ptr::null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS,
        )
    };
    let alvos = [MUDOU.load(SeqCst) as HANDLE, relogio];
    loop {
        let porta = threads::porta_host();
        let mut v = alarmes();
        let mut dormir = Duration::from_secs(60);
        let mut disparos = Vec::new();
        for (id, a) in v.iter_mut().enumerate() {
            let Some(quando) = a.quando else { continue };
            let t = agora(a.relogio);
            if t >= quando {
                a.quando = (!a.intervalo.is_zero()).then(|| {
                    let perdidos = (t - quando).as_nanos() / a.intervalo.as_nanos().max(1);
                    a.atrasos = perdidos as u64;
                    quando + a.intervalo * (perdidos as u32 + 1)
                });
                if a.sinal != 0 {
                    let info = Info {
                        sinal: a.sinal,
                        codigo: a.codigo,
                        pid: id.saturating_sub(ITIMERS) as u32,
                        valor: a.valor,
                    };
                    disparos.push((info, a.thread));
                }
            }
            if let Some(q) = a.quando {
                let falta = q.saturating_sub(agora(a.relogio));
                // O tempo de CPU anda no ritmo do programa: confere a cada 10 ms.
                let falta = if a.relogio >= 2 {
                    falta.min(Duration::from_millis(10))
                } else {
                    falta
                };
                dormir = dormir.min(falta);
            }
        }
        drop(v);
        for (info, thread) in disparos {
            match thread.and_then(threads::procura) {
                Some(i) => super::envia_thread(i, info),
                None => super::envia(info),
            }
        }
        drop(porta);
        // Espera sem o portão do fork. Intervalos de 100 ns, negativos = relativo.
        let prazo = -((dormir.max(Duration::from_micros(100)).as_nanos() / 100) as i64);
        // SAFETY: handles desta thread.
        unsafe {
            SetWaitableTimer(relogio, &prazo, 0, None, std::ptr::null(), 0);
            WaitForMultipleObjects(2, alvos.as_ptr(), 0, INFINITE);
        }
    }
}

/// Troca o alarme `id` e devolve (tempo que faltava, intervalo).
fn arma(id: usize, valor: Option<(Duration, Duration, bool)>) -> (Duration, Duration) {
    let mut v = alarmes();
    let a = &mut v[id];
    let t = agora(a.relogio);
    let antes = (
        a.quando.map_or(Duration::ZERO, |q| {
            q.saturating_sub(t).max(Duration::from_micros(1))
        }),
        a.intervalo,
    );
    if let Some((quando, intervalo, absoluto)) = valor {
        a.intervalo = intervalo;
        a.quando = (!quando.is_zero()).then(|| if absoluto { quando } else { t + quando });
        a.atrasos = 0;
        drop(v);
        garante_thread();
        // SAFETY: evento criado por `garante_thread`.
        unsafe { SetEvent(MUDOU.load(SeqCst) as HANDLE) };
    }
    antes
}

/// alarm(segundos): devolve os segundos que faltavam do anterior.
pub fn alarm(segundos: u64) -> i64 {
    let novo = Duration::from_secs(segundos & 0xFFFF_FFFF);
    let (falta, _) = arma(0, Some((novo, Duration::ZERO, false)));
    // Como no Linux: arredonda para o segundo mais próximo, sem zerar um alarme armado.
    let sobe = falta.subsec_micros() >= 500_000 || (falta.as_secs() == 0 && !falta.is_zero());
    (falta.as_secs() + u64::from(sobe)) as i64
}

/// # Safety
/// `p` aponta para dois pares (segundos, fração) do convidado; `fracao` é a unidade em ns.
unsafe fn le_par(p: u64, fracao: u64) -> Result<Duration, i64> {
    // SAFETY: garantido por quem chama.
    let (s, f) = unsafe { (mem::read(p, 8) as i64, mem::read(p + 8, 8)) };
    if s < 0 || f >= 1_000_000_000 / fracao {
        return Err(-EINVAL);
    }
    Ok(Duration::new(s as u64, (f * fracao) as u32))
}

/// # Safety
/// `p` aponta para um par (segundos, fração) gravável do convidado.
unsafe fn grava_par(p: u64, d: Duration, fracao: u64) {
    // SAFETY: garantido por quem chama.
    unsafe {
        mem::write(p, 8, d.as_secs());
        mem::write(p + 8, 8, u64::from(d.subsec_nanos()) / fracao);
    }
}

/// struct itimerval/itimerspec: (intervalo, valor).
fn grava(p: u64, (falta, intervalo): (Duration, Duration), fracao: u64) {
    if p != 0 {
        // SAFETY: struct de 32 bytes do convidado.
        unsafe {
            grava_par(p, intervalo, fracao);
            grava_par(p + 16, falta, fracao);
        }
    }
}

pub fn setitimer(qual: u64, novo: u64, antigo: u64) -> i64 {
    if qual >= ITIMERS as u64 {
        return -EINVAL;
    }
    let valor = if novo == 0 {
        None
    } else {
        // SAFETY: struct itimerval do convidado.
        match unsafe { (le_par(novo + 16, 1000), le_par(novo, 1000)) } {
            (Ok(v), Ok(i)) => Some((v, i, false)),
            _ => return -EINVAL,
        }
    };
    let antes = arma(qual as usize, valor);
    grava(antigo, antes, 1000);
    0
}

pub fn getitimer(qual: u64, saida: u64) -> i64 {
    if qual >= ITIMERS as u64 {
        return -EINVAL;
    }
    grava(saida, arma(qual as usize, None), 1000);
    0
}

pub fn timer_create(relogio_id: u64, evento: u64, saida: u64) -> i64 {
    let relogio_id = match relogio_id {
        0 | 8 => 0,
        1 | 4 | 5 | 6 | 7 | 9 => 1,
        2 | 3 => 2,
        _ => return -EINVAL,
    };
    // struct sigevent: sigev_value, sigev_signo, sigev_notify, tid.
    let (valor, sinal, tipo, tid) = if evento == 0 {
        (None, SIGALRM, SIGEV_SIGNAL, 0)
    } else {
        // SAFETY: struct sigevent do convidado.
        unsafe {
            (
                Some(mem::read(evento, 8)),
                mem::read(evento + 8, 4) as u32,
                mem::read(evento + 12, 4),
                mem::read(evento + 16, 4) as u32,
            )
        }
    };
    if tipo != SIGEV_NONE && !(1..=64).contains(&sinal) {
        return -EINVAL;
    }
    let mut v = alarmes();
    let id = match (ITIMERS..v.len()).find(|&i| !v[i].usado) {
        Some(i) => i,
        None if v.len() < MAXIMO => {
            v.push(VAZIO);
            v.len() - 1
        }
        None => return -EAGAIN,
    };
    v[id] = Alarme {
        relogio: relogio_id,
        sinal: if tipo == SIGEV_NONE { 0 } else { sinal },
        valor: valor.unwrap_or((id - ITIMERS) as u64),
        thread: (tipo == SIGEV_THREAD_ID).then_some(tid),
        usado: true,
        ..VAZIO
    };
    // SAFETY: timer_t do kernel é um int.
    unsafe { mem::write(saida, 4, (id - ITIMERS) as u64) };
    0
}

fn indice(id: u64) -> Result<usize, i64> {
    let i = ITIMERS + (id as u32) as usize;
    match alarmes().get(i) {
        Some(a) if a.usado => Ok(i),
        _ => Err(-EINVAL),
    }
}

pub fn timer_settime(id: u64, flags: u64, novo: u64, antigo: u64) -> i64 {
    let i = match indice(id) {
        Ok(i) => i,
        Err(e) => return e,
    };
    // SAFETY: struct itimerspec do convidado.
    let valor = match unsafe { (le_par(novo + 16, 1), le_par(novo, 1)) } {
        (Ok(v), Ok(n)) => (v, n, flags & TIMER_ABSTIME != 0),
        _ => return -EINVAL,
    };
    let antes = arma(i, Some(valor));
    grava(antigo, antes, 1);
    0
}

pub fn timer_gettime(id: u64, saida: u64) -> i64 {
    match indice(id) {
        Ok(i) => {
            grava(saida, arma(i, None), 1);
            0
        }
        Err(e) => e,
    }
}

pub fn timer_getoverrun(id: u64) -> i64 {
    indice(id).map_or_else(|e| e, |i| alarmes()[i].atrasos as i64)
}

pub fn timer_delete(id: u64) -> i64 {
    match indice(id) {
        Ok(i) => {
            alarmes()[i] = VAZIO;
            0
        }
        Err(e) => e,
    }
}
