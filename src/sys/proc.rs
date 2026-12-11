//! Syscalls de processo/thread e o mínimo de terminal exigido pelo musl.

use super::errno::{EAGAIN, EFAULT, EINVAL, ENOSYS, EPERM, ETIMEDOUT};
use crate::fsemu;
use crate::mem;
use crate::processo;
use crate::procfs;
use std::time::Duration;
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::Performance::{
    QueryPerformanceCounter, QueryPerformanceFrequency,
};
const RLIMIT_NOFILE: u64 = 7;
const RLIMIT_STACK: u64 = 3;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThread, GetCurrentThreadId, GetProcessTimes,
    GetThreadTimes,
};

const ARCH_SET_FS: u64 = 0x1002;
const ARCH_GET_FS: u64 = 0x1003;

/// getuid/getgid/geteuid/getegid: o convidado roda como root (sem modelo de usuários ainda).
pub fn zero_id() -> i64 {
    0
}

/// prctl(option): só PR_SET_VMA (nomes de regiões, sem equivalente no Windows) é aceito, como no-op.
pub fn prctl(option: u64) -> i64 {
    const PR_SET_VMA: u64 = 0x5356_4d41;
    if option == PR_SET_VMA { 0 } else { -EINVAL }
}

/// Limites de recurso simulados: pilha de 8 MB, nofile de 1024 e o resto ilimitado.
fn limite_de(resource: u64) -> (u64, u64) {
    const RLIM_INFINITY: u64 = u64::MAX;
    match resource {
        RLIMIT_STACK => (8 << 20, RLIM_INFINITY),
        RLIMIT_NOFILE => (1024, 1024),
        _ => (RLIM_INFINITY, RLIM_INFINITY),
    }
}

/// getrlimit(resource, rlim): escreve {cur, max} no convidado.
pub fn getrlimit(resource: u64, buf: u64) -> i64 {
    if buf == 0 {
        return -EFAULT;
    }
    let (cur, max) = limite_de(resource);
    // SAFETY: buf aponta para um struct rlimit de 16 bytes no convidado.
    let dst = unsafe { mem::slice_mut(buf, 16) };
    dst[0..8].copy_from_slice(&cur.to_le_bytes());
    dst[8..16].copy_from_slice(&max.to_le_bytes());
    0
}

/// prlimit64(resource, new, old): consulta funciona; alterar limites não é suportado.
pub fn prlimit64(resource: u64, new: u64, old: u64) -> i64 {
    if new != 0 {
        return -EPERM;
    }
    if old == 0 {
        return 0;
    }
    getrlimit(resource, old)
}

/// gettid: o convidado roda numa thread só, que é a principal, então tid == pid, como no Linux.
/// (O id de thread do Windows não serve: programas como o PHP comparam getpid() com gettid()
/// para saber se estão na thread principal.)
pub fn gettid() -> i64 {
    getpid()
}

pub fn getpid() -> i64 {
    // SAFETY: GetCurrentProcessId não tem pré-condições.
    i64::from(unsafe { GetCurrentProcessId() })
}

/// Pai real (ver `procfs::ppid`): o pai do processo no Windows, ou 1 se já terminou.
pub fn getppid() -> i64 {
    i64::from(procfs::ppid())
}

/// uname(buf): struct utsname de 6 campos de 65 bytes. Identidade fixa do convidado.
pub fn uname(buf: u64) -> i64 {
    const FIELD: usize = 65;
    if buf == 0 {
        return -EFAULT;
    }
    let fields = ["Linux", "elfo", "6.1.0-elfo", "#1 elfo", "x86_64", "(none)"];
    // SAFETY: buf aponta para struct utsname de 6 * 65 bytes no convidado.
    let dst = unsafe { mem::slice_mut(buf, FIELD * fields.len()) };
    dst.fill(0);
    for (i, f) in fields.iter().enumerate() {
        dst[i * FIELD..i * FIELD + f.len()].copy_from_slice(f.as_bytes());
    }
    0
}

/// Tempo de parede.
fn now() -> Duration {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
}

fn dos_tempos(partes: [FILETIME; 2]) -> Duration {
    let cem_ns = partes
        .iter()
        .map(|f| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime))
        .sum::<u64>();
    Duration::from_nanos(cem_ns * 100)
}

/// Valor do relógio `clk`; `None` se ele não existe.
pub fn relogio(clk: u64) -> Option<Duration> {
    match clk {
        // REALTIME e REALTIME_COARSE, REALTIME_ALARM, TAI.
        0 | 5 | 8 | 11 => Some(now()),
        // MONOTONIC, RAW, COARSE, BOOTTIME e BOOTTIME_ALARM: contador desde o boot, que não
        // volta quando a hora é acertada.
        1 | 4 | 6 | 7 | 9 => {
            let (mut v, mut f) = (0i64, 0i64);
            // SAFETY: ponteiros de saída válidos.
            unsafe {
                QueryPerformanceCounter(&mut v);
                QueryPerformanceFrequency(&mut f);
            }
            let (v, f) = (v as u64, f.max(1) as u64);
            Some(Duration::new(v / f, ((v % f) * 1_000_000_000 / f) as u32))
        }
        // CPU do processo e da thread.
        2 | 3 => {
            let mut t = [FILETIME::default(); 4];
            let [a, b, c, d] = &mut t;
            // SAFETY: pseudo-handle do próprio processo ou thread; ponteiros válidos.
            unsafe {
                if clk == 2 {
                    GetProcessTimes(GetCurrentProcess(), a, b, c, d);
                } else {
                    GetThreadTimes(GetCurrentThread(), a, b, c, d);
                }
            }
            Some(dos_tempos([t[2], t[3]]))
        }
        _ => None,
    }
}

/// # Safety
/// `ts` aponta para um struct timespec de 16 bytes no convidado.
unsafe fn grava_tempo(ts: u64, d: Duration) {
    // SAFETY: garantido por quem chama.
    unsafe {
        mem::write(ts, 8, d.as_secs());
        mem::write(ts + 8, 8, u64::from(d.subsec_nanos()));
    }
}

/// clock_gettime(clk, timespec): grava { tv_sec, tv_nsec } em 16 bytes.
pub fn clock_gettime(clk: u64, ts: u64) -> i64 {
    let Some(d) = relogio(clk) else {
        return -EINVAL;
    };
    if ts == 0 {
        return -EFAULT;
    }
    // SAFETY: timespec do convidado.
    unsafe { grava_tempo(ts, d) };
    0
}

/// clock_getres(clk, timespec): os relógios de tempo têm 100 ns; os de CPU, o tique do agendador.
pub fn clock_getres(clk: u64, ts: u64) -> i64 {
    if relogio(clk).is_none() {
        return -EINVAL;
    }
    if ts != 0 {
        let res = if matches!(clk, 2 | 3 | 5 | 6) {
            Duration::from_micros(15_625)
        } else {
            Duration::from_nanos(100)
        };
        // SAFETY: timespec do convidado.
        unsafe { grava_tempo(ts, res) };
    }
    0
}

/// gettimeofday(tv, tz): grava { tv_sec, tv_usec }; tz é ignorado.
pub fn gettimeofday(tv: u64) -> i64 {
    if tv == 0 {
        return 0;
    }
    let d = now();
    // SAFETY: tv aponta para struct timeval de 16 bytes no convidado.
    unsafe {
        mem::write(tv, 8, d.as_secs());
        mem::write(tv + 8, 8, u64::from(d.subsec_micros()));
    }
    0
}

pub fn set_tid_address() -> i64 {
    // SAFETY: GetCurrentThreadId não tem pré-condições.
    i64::from(unsafe { GetCurrentThreadId() })
}

pub fn arch_prctl(code: u64, addr: u64) -> i64 {
    match code {
        ARCH_SET_FS => {
            fsemu::set_base(addr);
            0
        }
        ARCH_GET_FS => {
            // SAFETY: addr é um out-pointer do convidado para u64.
            unsafe { mem::write(addr, 8, fsemu::base()) };
            0
        }
        _ => -EINVAL,
    }
}

/// getrandom(buf, len, flags): bytes aleatórios do sistema (BCryptGenRandom). As flags são ignoradas.
pub fn getrandom(buf: u64, len: u64) -> i64 {
    if len == 0 {
        return 0;
    }
    if buf == 0 {
        return -EFAULT;
    }
    // SAFETY: buf/len vêm do convidado, que deve passar um intervalo gravável.
    let dst = unsafe { mem::slice_mut(buf, len as usize) };
    super::aleatorio(dst);
    len as i64
}

const FUTEX_WAIT: u64 = 0;
const FUTEX_WAKE: u64 = 1;

/// futex. O convidado tem um único thread, então ninguém pode acordar um WAIT:
/// - WAIT com valor diferente: -EAGAIN, como no Linux.
/// - WAIT com prazo: dorme o prazo e devolve -ETIMEDOUT.
/// - WAIT sem prazo e valor igual: travaria para sempre; o loader encerra com erro.
/// - WAKE: não há ninguém esperando, então devolve 0.
pub fn futex(uaddr: u64, op: u64, val: u64, timeout: u64) -> i64 {
    if uaddr == 0 {
        return -EFAULT;
    }
    // Remove FUTEX_PRIVATE_FLAG (128) e FUTEX_CLOCK_REALTIME (256).
    match op & 0x7f {
        FUTEX_WAIT => {
            // SAFETY: uaddr é o endereço de um u32 do convidado (alinhado por contrato do futex).
            let atual = unsafe { mem::read(uaddr, 4) } as u32;
            if atual != val as u32 {
                return -EAGAIN;
            }
            if timeout == 0 {
                eprintln!("[loader] futex WAIT sem prazo: o unico thread travaria para sempre");
                processo::sair(134);
            }
            // SAFETY: timeout aponta para struct timespec de 16 bytes no convidado.
            let (seg, nseg) = unsafe { (mem::read(timeout, 8), mem::read(timeout + 8, 8)) };
            std::thread::sleep(Duration::new(seg, nseg as u32));
            -ETIMEDOUT
        }
        FUTEX_WAKE => 0,
        _ => -ENOSYS,
    }
}
