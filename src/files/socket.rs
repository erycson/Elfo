//! Sockets do Linux sobre o Winsock. O handle do host fica sempre sem bloqueio; a espera, o
//! prazo e a interrupção por sinal são feitos aqui, como o Linux faz.
//!
//! AF_UNIX: stream usa o AF_UNIX do Windows; o datagrama, que o Windows não tem, vai por UDP
//! no loopback; SEQPACKET é stream com o tamanho na frente de cada mensagem. O nome do
//! convidado é um nó de socket na raiz dele; o endereço do host sai da identidade desse nó.

use super::netlink::{self, AF_NETLINK};
use super::scm_rights;
use super::wait::{POLLERR, POLLHUP, POLLIN, POLLOUT};
use super::{ops, with};
use crate::signals;
use crate::sys::errno::*;
use crate::tree;
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering},
};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Networking::WinSock as ws;

pub const AF_UNIX: u16 = 1;
pub const AF_INET: u16 = 2;
pub const AF_INET6: u16 = 10;
pub const SOCK_STREAM: u32 = 1;
pub const SOCK_DGRAM: u32 = 2;
pub const SOCK_SEQPACKET: u32 = 5;
const SOCK_RAW: u32 = 3;

pub const MSG_PEEK: u32 = 0x2;
pub const MSG_TRUNC: u32 = 0x20;
pub const MSG_DONTWAIT: u32 = 0x40;
pub const MSG_WAITALL: u32 = 0x100;

const S_IFSOCK: u32 = 0o140000;
const POLLRDHUP: u32 = 0x2000;
const AT_FDCWD: u64 = -100i64 as u64;
/// Maior datagrama que o UDP leva.
const MAX_DATAGRAM: usize = 65536;

/// Endereço no formato do Linux: sockaddr completo, com a família.
pub type Address = Vec<u8>;

/// Estado de um `connect` não bloqueante.
#[derive(Default)]
struct Connection {
    state: AtomicU8,
    error: AtomicI64,
}

pub struct Socket {
    s: ws::SOCKET,
    pub domain: u16,
    pub kind: u32,
    pub protocol: u32,
    pub without_wait: AtomicBool,
    /// `connect` não bloqueante: 0 nenhum, 1 em andamento (numa thread), 2 concluído com
    /// `conexao_erro` (0 ou errno negativo, entregue uma vez por SO_ERROR).
    connection: Arc<Connection>,
    /// SO_RCVTIMEO e SO_SNDTIMEO em microssegundos (0 = sem prazo).
    deadline_rx: AtomicU64,
    deadline_tx: AtomicU64,
    listening: AtomicBool,
    /// AF_UNIX: nome do convidado (sun_path) deste lado e do outro.
    local: Mutex<Vec<u8>>,
    pair: Mutex<Vec<u8>>,
    /// Opções que o Windows não tem; guardadas para o getsockopt.
    stored: Mutex<BTreeMap<(u32, u32), Vec<u8>>>,
    /// SEQPACKET: mensagem já tirada do host por um MSG_PEEK.
    retained: Mutex<Option<Vec<u8>>>,
    pub ino: u64,
    /// Nome abstrato: arquivo aberto sem compartilhamento enquanto o socket existir.
    ownership: Mutex<Option<std::fs::File>>,
    /// AF_UNIX: o que liga esta ponta à outra para o `SCM_RIGHTS` (0 = nada).
    channel: AtomicU64,
    side: AtomicU32,
    /// AF_NETLINK: pid do socket e as respostas que esperam leitura.
    pid_nl: AtomicU32,
    queue_nl: Mutex<VecDeque<Vec<u8>>>,
}

impl Drop for Socket {
    fn drop(&mut self) {
        if let Some((c, side)) = self.channel() {
            scm_rights::release(c, side);
        }
        // SAFETY: o socket é só desta estrutura.
        unsafe { ws::closesocket(self.s) };
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().expect("mutex de socket envenenado")
}

static UMA: OnceLock<()> = OnceLock::new();

fn start() {
    UMA.get_or_init(|| {
        // SAFETY: struct de saída.
        let mut d: ws::WSADATA = unsafe { std::mem::zeroed() };
        // SAFETY: versão 2.2.
        unsafe { ws::WSAStartup(0x202, &mut d) };
    });
}

/// Último erro do Winsock, como errno negativo do Linux.
fn error() -> i64 {
    // SAFETY: sem pré-condições.
    translate(unsafe { ws::WSAGetLastError() })
}

pub fn translate(wsa: i32) -> i64 {
    -match wsa {
        0 => 0,
        10004 => EINTR,
        10009 => EBADF,
        10013 => EACCES,
        10014 => EFAULT,
        10022 => EINVAL,
        10024 => EMFILE,
        10035 => EAGAIN,
        10036 => EINPROGRESS,
        10037 => EALREADY,
        10038..=10045 => i64::from(wsa - 10038) + ENOTSOCK,
        10047..=10057 => i64::from(wsa - 10047) + EAFNOSUPPORT,
        10058 => EPIPE,
        10060 => ETIMEDOUT,
        10061 => ECONNREFUSED,
        10065 => EHOSTUNREACH,
        _ => EIO,
    }
}

fn family_host(domain: u16, kind: u32) -> i32 {
    match domain {
        AF_UNIX if kind == SOCK_DGRAM => i32::from(ws::AF_INET),
        AF_UNIX => i32::from(ws::AF_UNIX),
        AF_INET6 => i32::from(ws::AF_INET6),
        _ => i32::from(ws::AF_INET),
    }
}

fn raw(family: i32, kind: i32) -> Result<ws::SOCKET, i64> {
    start();
    // SAFETY: constantes do Winsock.
    let s = unsafe { ws::socket(family, kind, 0) };
    if s == ws::INVALID_SOCKET {
        return Err(error());
    }
    let mut yes = 1u32;
    // SAFETY: socket aberto; argumento de 4 bytes.
    unsafe { ws::ioctlsocket(s, ws::FIONBIO, &mut yes) };
    Ok(s)
}

fn option_host(s: ws::SOCKET, level: i32, name: i32, value: &[u8]) -> i64 {
    // SAFETY: buffer do tamanho informado.
    let r = unsafe { ws::setsockopt(s, level, name, value.as_ptr(), value.len() as i32) };
    if r == 0 { 0 } else { error() }
}

/// O Windows entrega o ICMP de um datagrama como erro na leitura seguinte; o Linux só faz isso
/// em socket UDP conectado.
fn report_icmp(s: ws::SOCKET, yes: bool) {
    let value = u32::from(yes);
    let mut n = 0;
    // SAFETY: SIO_UDP_CONNRESET recebe um BOOL.
    unsafe {
        ws::WSAIoctl(
            s,
            ws::SIO_UDP_CONNRESET,
            (&raw const value).cast(),
            4,
            std::ptr::null_mut(),
            0,
            &mut n,
            std::ptr::null_mut(),
            None,
        );
    }
}

fn family(end: &[u8]) -> u16 {
    end.get(..2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
}

/// Endereço do Linux (AF_INET/AF_INET6) no formato do Windows.
fn para_host(end: &[u8], domain: u16) -> Result<Vec<u8>, i64> {
    let min = if domain == AF_INET6 { 24 } else { 16 };
    if end.len() < min {
        return Err(-EINVAL);
    }
    if family(end) != domain {
        return Err(-EAFNOSUPPORT);
    }
    let mut h = vec![0u8; if domain == AF_INET6 { 28 } else { 16 }];
    let n = h.len().min(end.len());
    h[..n].copy_from_slice(&end[..n]);
    if domain == AF_INET6 {
        h[..2].copy_from_slice(&ws::AF_INET6.to_le_bytes());
    }
    Ok(h)
}

fn from_host(mut h: Vec<u8>) -> Address {
    if family(&h) == ws::AF_INET6 {
        h[..2].copy_from_slice(&AF_INET6.to_le_bytes());
    }
    if h.len() >= 4 && matches!(family(&h), 2 | 10) {
        let p = u16::from_be_bytes([h[2], h[3]]);
        if p != 0 {
            h[2..4].copy_from_slice(&crate::ports::from_real(p).to_be_bytes());
        }
    }
    h
}

fn loopback(port: u16) -> Vec<u8> {
    let mut h = vec![0u8; 16];
    h[..2].copy_from_slice(&ws::AF_INET.to_le_bytes());
    h[2..4].copy_from_slice(&port.to_be_bytes());
    h[4..8].copy_from_slice(&[127, 0, 0, 1]);
    h
}

fn unix_host(path: &std::path::Path) -> Result<Vec<u8>, i64> {
    let text = path.to_str().ok_or(-EINVAL)?.as_bytes();
    if text.len() >= 108 {
        return Err(-ENAMETOOLONG);
    }
    let mut h = vec![0u8; 110];
    h[..2].copy_from_slice(&ws::AF_UNIX.to_le_bytes());
    h[2..2 + text.len()].copy_from_slice(text);
    Ok(h)
}

/// Pasta do host com os endereços AF_UNIX.
fn folder() -> PathBuf {
    let p = std::env::temp_dir().join("elfo-un");
    let _ = std::fs::create_dir_all(&p);
    p
}

fn summary(parts: &[&[u8]]) -> u64 {
    // FNV-1a.
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for p in parts {
        for &b in *p {
            h = (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
        }
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// Chave do host para um nome AF_UNIX. `create`: bind (cria o nó); senão, o nó tem que existir.
/// Nome abstrato (começa com NUL) não tem nó.
fn key(name: &[u8], create: bool) -> Result<u64, i64> {
    let root = with(|t| t.root.to_string_lossy().into_owned());
    if name.first() == Some(&0) {
        return Ok(summary(&[root.as_bytes(), b"abstrato", name]));
    }
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    let path = std::str::from_utf8(&name[..end]).map_err(|_| -EINVAL)?;
    if path.is_empty() {
        return Err(-ENOENT);
    }
    if create {
        ops::mknod(AT_FDCWD, path, S_IFSOCK | 0o777)
            .map_err(|e| if e == -EEXIST { -EADDRINUSE } else { e })?;
    }
    let s = ops::stat_at(AT_FDCWD, path, true)?;
    if s.mode & super::S_IFMT != S_IFSOCK {
        return Err(-ECONNREFUSED);
    }
    Ok(summary(&[
        root.as_bytes(),
        &s.dev.to_le_bytes(),
        &s.ino.to_le_bytes(),
    ]))
}

fn unix_of(name: &[u8]) -> Address {
    let mut e = AF_UNIX.to_le_bytes().to_vec();
    e.extend_from_slice(name);
    e
}

impl Socket {
    fn from(s: ws::SOCKET, domain: u16, kind: u32, protocol: u32) -> Self {
        Socket {
            s,
            domain,
            kind,
            protocol,
            without_wait: AtomicBool::new(false),
            connection: Arc::new(Connection::default()),
            deadline_rx: AtomicU64::new(0),
            deadline_tx: AtomicU64::new(0),
            listening: AtomicBool::new(false),
            local: Mutex::new(Vec::new()),
            pair: Mutex::new(Vec::new()),
            stored: Mutex::new(BTreeMap::new()),
            retained: Mutex::new(None),
            ino: super::pipe::new_ino(),
            ownership: Mutex::new(None),
            channel: AtomicU64::new(0),
            side: AtomicU32::new(0),
            pid_nl: AtomicU32::new(0),
            queue_nl: Mutex::new(VecDeque::new()),
        }
    }

    fn channel(&self) -> Option<(u64, usize)> {
        let c = self.channel.load(Ordering::Relaxed);
        (c != 0).then(|| (c, self.side.load(Ordering::Relaxed) as usize))
    }

    fn link_channel(&self, c: u64, side: usize) {
        self.side.store(side as u32, Ordering::Relaxed);
        self.channel.store(c, Ordering::Relaxed);
    }

    /// Porta do host deste socket.
    fn port(&self) -> u16 {
        self.name_host().map_or(0, |h| port_of(&h))
    }

    /// Datagrama AF_UNIX que ganhou porta.
    fn register_port(&self) {
        if self.channel().is_none() {
            self.link_channel(scm_rights::port_channel(self.port()), 0);
        }
    }

    pub fn handle(&self) -> HANDLE {
        self.s as HANDLE
    }

    /// O que o `SCM_RIGHTS` leva além do handle.
    pub fn state(&self) -> Vec<u8> {
        let (channel, side) = self.channel().unwrap_or((0, 0));
        if channel != 0 {
            scm_rights::in_flight(channel, side);
        }
        let mut v = Vec::new();
        let mut n = |x: u64| v.extend_from_slice(&x.to_le_bytes());
        for x in [
            u64::from(self.domain),
            u64::from(self.kind),
            u64::from(self.protocol),
            u64::from(self.without_wait.load(Ordering::Relaxed)),
            self.deadline_rx.load(Ordering::Relaxed),
            self.deadline_tx.load(Ordering::Relaxed),
            u64::from(self.listening.load(Ordering::Relaxed)),
            self.ino,
            channel,
            side as u64,
        ] {
            n(x);
        }
        let (local, pair) = (lock(&self.local), lock(&self.pair));
        n(local.len() as u64);
        v.extend_from_slice(&local);
        v.extend_from_slice(&pair);
        v
    }

    /// Socket que chegou por `SCM_RIGHTS`.
    pub fn import(s: usize, state: &[u8]) -> Self {
        start();
        let n = |i: usize| u64::from_le_bytes(state[8 * i..8 * i + 8].try_into().expect("8 bytes"));
        let mut q = Self::from(s as ws::SOCKET, n(0) as u16, n(1) as u32, n(2) as u32);
        q.without_wait.store(n(3) != 0, Ordering::Relaxed);
        q.deadline_rx.store(n(4), Ordering::Relaxed);
        q.deadline_tx.store(n(5), Ordering::Relaxed);
        q.listening.store(n(6) != 0, Ordering::Relaxed);
        q.ino = n(7);
        if n(8) != 0 {
            scm_rights::assume(n(8), n(9) as usize);
            q.link_channel(n(8), n(9) as usize);
        }
        let names = &state[88..];
        let (local, pair) = names.split_at(n(10) as usize);
        *lock(&q.local) = local.to_vec();
        *lock(&q.pair) = pair.to_vec();
        q
    }

    /// socket(2), sem os bits SOCK_NONBLOCK e SOCK_CLOEXEC.
    pub fn new(domain: u16, kind: u32, protocol: u32) -> Result<Self, i64> {
        if domain == AF_NETLINK {
            // Só o NETLINK_ROUTE (interfaces e endereços); o handle do host é só um suporte.
            if !matches!(kind, SOCK_RAW | SOCK_DGRAM) {
                return Err(-ESOCKTNOSUPPORT);
            }
            if protocol != 0 {
                return Err(-EPROTONOSUPPORT);
            }
            let s = raw(i32::from(ws::AF_INET), ws::SOCK_DGRAM)?;
            return Ok(Self::from(s, domain, kind, protocol));
        }
        match (domain, kind, protocol) {
            (AF_UNIX, SOCK_STREAM | SOCK_DGRAM | SOCK_SEQPACKET, 0) => {}
            (AF_INET | AF_INET6, SOCK_STREAM, 0 | 6) => {}
            (AF_INET | AF_INET6, SOCK_DGRAM, 0 | 17) => {}
            (AF_INET | AF_INET6, SOCK_DGRAM, _) => return Err(-EACCES),
            (AF_INET | AF_INET6, 3, _) => return Err(-EPERM),
            (AF_UNIX | AF_INET | AF_INET6, _, _) => return Err(-EPROTONOSUPPORT),
            _ => return Err(-EAFNOSUPPORT),
        }
        let type_host = if kind == SOCK_DGRAM {
            ws::SOCK_DGRAM
        } else {
            ws::SOCK_STREAM
        };
        let s = raw(family_host(domain, kind), type_host)?;
        if domain == AF_INET6 {
            // No Linux, um socket IPv6 também atende IPv4.
            option_host(s, ws::IPPROTO_IPV6, ws::IPV6_V6ONLY, &0u32.to_le_bytes());
        }
        if kind == SOCK_DGRAM {
            report_icmp(s, false);
        }
        Ok(Self::from(s, domain, kind, protocol))
    }

    /// socketpair(AF_UNIX).
    pub fn pair(kind: u32) -> Result<(Self, Self), i64> {
        let a = Self::new(AF_UNIX, kind, 0)?;
        if kind == SOCK_DGRAM {
            let b = Self::new(AF_UNIX, kind, 0)?;
            for s in [&a, &b] {
                s.link_host(&loopback(0))?;
            }
            a.connect_host(&b.name_host()?)?;
            b.connect_host(&a.name_host()?)?;
            a.register_port();
            b.register_port();
            return Ok((a, b));
        }
        let listen = Self::new(AF_UNIX, kind, 0)?;
        static N: AtomicU64 = AtomicU64::new(0);
        let file = folder().join(format!(
            "p{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&file);
        let end = unix_host(&file)?;
        let done = (|| {
            listen.link_host(&end)?;
            // SAFETY: socket ligado.
            if unsafe { ws::listen(listen.s, 1) } != 0 {
                return Err(error());
            }
            // Não bloqueante, o connect do Winsock derruba um filho de fork; com a fila de espera
            // do listen ele completa na hora.
            a.set_blocking(true);
            let r = a.connect_host(&end);
            a.set_blocking(false);
            r?;
            // SAFETY: sem endereço de saída.
            let s = unsafe { ws::accept(listen.s, std::ptr::null_mut(), std::ptr::null_mut()) };
            if s == ws::INVALID_SOCKET {
                return Err(error());
            }
            Ok(Self::from(s, AF_UNIX, kind, 0))
        })();
        let _ = std::fs::remove_file(&file);
        let b = done?;
        let c = scm_rights::new_channel();
        a.link_channel(c, 0);
        scm_rights::assume(c, 1);
        b.link_channel(c, 1);
        Ok((a, b))
    }

    /// TCP e UDP em IPv4/IPv6 passam pela tabela de portas do contêiner.
    fn map_ports(&self) -> bool {
        matches!(self.domain, AF_INET | AF_INET6) && matches!(self.kind, SOCK_STREAM | SOCK_DGRAM)
    }

    fn link_host(&self, h: &[u8]) -> Result<(), i64> {
        // SAFETY: sockaddr do tamanho informado.
        let r = unsafe { ws::bind(self.s, h.as_ptr().cast(), h.len() as i32) };
        if r == 0 { Ok(()) } else { Err(error()) }
    }

    /// connect do host em socket local (loopback ou AF_UNIX), esperando terminar.
    fn connect_host(&self, h: &[u8]) -> Result<(), i64> {
        // SAFETY: sockaddr do tamanho informado.
        if unsafe { ws::connect(self.s, h.as_ptr().cast(), h.len() as i32) } == 0 {
            return Ok(());
        }
        let e = error();
        if e != -EAGAIN {
            return Err(e);
        }
        self.wait(true, None)?;
        match self.error_pending() {
            0 => Ok(()),
            e => Err(e),
        }
    }

    fn name_host(&self) -> Result<Vec<u8>, i64> {
        let mut h = vec![0u8; 128];
        let mut n = h.len() as i32;
        // SAFETY: buffer de `n` bytes.
        if unsafe { ws::getsockname(self.s, h.as_mut_ptr().cast(), &mut n) } != 0 {
            return Err(error());
        }
        h.truncate(n as usize);
        Ok(h)
    }

    /// SO_ERROR traduzido (lê e limpa).
    pub fn error_pending(&self) -> i64 {
        let mut v = [0u8; 4];
        let mut n = 4;
        // SAFETY: int de saída.
        unsafe { ws::getsockopt(self.s, ws::SOL_SOCKET, ws::SO_ERROR, v.as_mut_ptr(), &mut n) };
        translate(i32::from_le_bytes(v))
    }

    fn set_blocking(&self, yes: bool) {
        let mut nb = u32::from(!yes);
        // SAFETY: argumento de FIONBIO.
        unsafe { ws::ioctlsocket(self.s, ws::FIONBIO, &mut nb) };
    }
    fn probe(&self, wants: i16, ms: i32) -> i16 {
        let mut p = ws::WSAPOLLFD {
            fd: self.s,
            events: wants,
            revents: 0,
        };
        // SAFETY: um descritor.
        if unsafe { ws::WSAPoll(&mut p, 1, ms) } < 0 {
            return ws::POLLERR;
        }
        p.revents
    }

    /// Espera ficar legível ou gravável. EINTR se um handler rodar, EAGAIN no prazo.
    fn wait(&self, write: bool, deadline: Option<Duration>) -> Result<(), i64> {
        let wants = if write {
            ws::POLLWRNORM
        } else {
            ws::POLLRDNORM
        };
        let start = Instant::now();
        loop {
            if self.probe(wants, 10) != 0 {
                return Ok(());
            }
            if signals::delivery() {
                // Com prazo no socket o Linux não recomeça.
                return Err(if deadline.is_some() {
                    -EINTR
                } else {
                    -ERESTART
                });
            }
            if deadline.is_some_and(|p| start.elapsed() >= p) {
                return Err(-EAGAIN);
            }
        }
    }

    /// Repete `op` enquanto ela daria EAGAIN e o socket puder bloquear.
    fn blocking<T>(
        &self,
        write: bool,
        flags: u32,
        mut op: impl FnMut() -> Result<T, i64>,
    ) -> Result<T, i64> {
        loop {
            match op() {
                Err(e) if e == -EAGAIN => {}
                r => return r,
            }
            if flags & MSG_DONTWAIT != 0 || self.without_wait.load(Ordering::Relaxed) {
                return Err(-EAGAIN);
            }
            let deadline = if write {
                &self.deadline_tx
            } else {
                &self.deadline_rx
            }
            .load(Ordering::Relaxed);
            self.wait(
                write,
                (deadline != 0).then(|| Duration::from_micros(deadline)),
            )?;
        }
    }

    /// Eventos prontos, nos bits do Linux.
    pub fn ready(&self) -> u32 {
        if self.domain == AF_NETLINK {
            let reading = if lock(&self.queue_nl).is_empty() {
                0
            } else {
                POLLIN | 0x40
            };
            return reading | POLLOUT | 0x100;
        }
        if lock(&self.retained).is_some() {
            return POLLIN | 0x40 | POLLOUT | 0x100;
        }
        match self.connection.state.load(Ordering::SeqCst) {
            // A conexão ainda corre na thread: nada está pronto.
            1 => return 0,
            2 if self.connection.error.load(Ordering::SeqCst) != 0 => {
                return POLLOUT | 0x100 | POLLERR | POLLHUP;
            }
            _ => {}
        }
        let r = self.probe(ws::POLLRDNORM | ws::POLLWRNORM, 0);
        let mut e = 0;
        if r & ws::POLLRDNORM != 0 {
            e |= POLLIN | 0x40;
        }
        if r & ws::POLLWRNORM != 0 {
            e |= POLLOUT | 0x100;
        }
        if r & ws::POLLERR != 0 {
            e |= POLLERR;
        }
        if r & ws::POLLHUP != 0 {
            e |= POLLHUP | POLLIN;
        }
        // O outro lado encerrou a escrita: há leitura pronta que devolve zero.
        if e & POLLIN != 0 && self.kind == SOCK_STREAM && !self.listening.load(Ordering::Relaxed) {
            let mut b = 0u8;
            // SAFETY: um byte, sem consumir.
            if unsafe { ws::recv(self.s, &mut b, 1, ws::MSG_PEEK) } == 0 {
                e |= POLLRDHUP;
            }
        }
        e
    }

    /// Põe uma mensagem na fila de um soquete netlink (o aviso de `mq_notify` com `SIGEV_THREAD`).
    pub fn inject_netlink(&self, data: &[u8]) -> bool {
        if self.domain != AF_NETLINK {
            return false;
        }
        lock(&self.queue_nl).push_back(data.to_vec());
        true
    }

    pub fn bind(&self, end: &[u8]) -> Result<(), i64> {
        if self.domain == AF_NETLINK {
            if family(end) != AF_NETLINK || end.len() < 12 {
                return Err(-EINVAL);
            }
            let pid = u32::from_le_bytes(end[4..8].try_into().expect("4 bytes"));
            self.pid_nl
                .store(if pid == 0 { tree::my() } else { pid }, Ordering::Relaxed);
            return Ok(());
        }
        if self.domain != AF_UNIX {
            let mut h = para_host(end, self.domain)?;
            let guest = u16::from_be_bytes([h[2], h[3]]);
            let map = self.map_ports() && guest != 0;
            if map {
                h[2..4].copy_from_slice(&crate::ports::para_bind(guest).to_be_bytes());
            }
            self.link_host(&h)?;
            if map {
                let n = self.name_host()?;
                crate::ports::register(guest, u16::from_be_bytes([n[2], n[3]]));
            }
            return Ok(());
        }
        if family(end) != AF_UNIX {
            return Err(-EINVAL);
        }
        let mut local = lock(&self.local);
        if !local.is_empty() {
            return Err(-EINVAL);
        }
        // Só a família: nome abstrato escolhido pelo sistema (autobind).
        let name = if end.len() == 2 {
            static N: AtomicU64 = AtomicU64::new(0);
            let n = u64::from(std::process::id()) << 20 | N.fetch_add(1, Ordering::Relaxed);
            format!("\0{n:05x}").into_bytes()
        } else {
            end[2..].to_vec()
        };
        let k = key(&name, true)?;
        let base = folder();
        // Um nome abstrato é de quem o ligou até o socket fechar.
        if name[0] == 0 {
            *lock(&self.ownership) = Some(take_ownership(&base.join(format!("a{k:016x}")))?);
        }
        if self.kind == SOCK_DGRAM {
            let file = base.join(format!("d{k:016x}"));
            self.link_host(&loopback(0))?;
            let h = self.name_host()?;
            let port = u16::from_be_bytes([h[2], h[3]]);
            std::fs::write(&file, port.to_string()).map_err(|_| -EIO)?;
            std::fs::write(base.join(format!("p{port}.nome")), &name).map_err(|_| -EIO)?;
            self.register_port();
        } else {
            let file = base.join(format!("s{k:016x}"));
            let h = unix_host(&file)?;
            // Sobra de uma execução anterior.
            let _ = std::fs::remove_file(&file);
            self.link_host(&h)?;
            std::fs::write(base.join(format!("s{k:016x}.nome")), &name).map_err(|_| -EIO)?;
        }
        *local = name;
        Ok(())
    }

    /// Endereço do host para onde mandar, a partir de um nome do convidado.
    fn destination(&self, end: &[u8]) -> Result<Vec<u8>, i64> {
        if self.domain != AF_UNIX {
            let mut h = para_host(end, self.domain)?;
            crate::ports::allow_destination(&h)?;
            if self.map_ports() && crate::ports::is_local(&h) {
                let p = u16::from_be_bytes([h[2], h[3]]);
                h[2..4].copy_from_slice(&crate::ports::for_connection(p).to_be_bytes());
            }
            return Ok(h);
        }
        if family(end) != AF_UNIX || end.len() <= 2 {
            return Err(-EINVAL);
        }
        let k = key(&end[2..], false)?;
        if self.kind == SOCK_DGRAM {
            let port = std::fs::read_to_string(folder().join(format!("d{k:016x}")))
                .ok()
                .and_then(|p| p.parse().ok())
                .ok_or(-ECONNREFUSED)?;
            Ok(loopback(port))
        } else {
            unix_host(&folder().join(format!("s{k:016x}")))
        }
    }

    /// Endereço de Linux de quem está em `h` (host).
    fn origin(&self, h: Vec<u8>) -> Address {
        if self.domain != AF_UNIX {
            return from_host(h);
        }
        let file = if self.kind == SOCK_DGRAM && h.len() >= 4 {
            Some(folder().join(format!("p{}.nome", u16::from_be_bytes([h[2], h[3]]))))
        } else {
            let path: Vec<u8> = h.iter().skip(2).copied().take_while(|&b| b != 0).collect();
            (!path.is_empty())
                .then(|| PathBuf::from(format!("{}.nome", String::from_utf8_lossy(&path))))
        };
        unix_of(&file.and_then(|a| std::fs::read(a).ok()).unwrap_or_default())
    }

    pub fn listen(&self, queue: i32) -> Result<(), i64> {
        if self.kind == SOCK_DGRAM {
            return Err(-EOPNOTSUPP);
        }
        // SAFETY: socket aberto.
        if unsafe { ws::listen(self.s, queue.max(1)) } != 0 {
            return Err(error());
        }
        self.listening.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// Conexão aceita e o endereço de quem chamou.
    pub fn accept(&self) -> Result<(Self, Address), i64> {
        if self.kind == SOCK_DGRAM {
            return Err(-EOPNOTSUPP);
        }
        if !self.listening.load(Ordering::Relaxed) {
            return Err(-EINVAL);
        }
        let (s, h) = self.blocking(false, 0, || {
            let mut h = vec![0u8; 128];
            let mut n = h.len() as i32;
            // SAFETY: buffer de `n` bytes.
            let s = unsafe { ws::accept(self.s, h.as_mut_ptr().cast(), &mut n) };
            if s == ws::INVALID_SOCKET {
                return Err(error());
            }
            h.truncate(n as usize);
            Ok((s, h))
        })?;
        let new = Self::from(s, self.domain, self.kind, self.protocol);
        let from = self.origin(h);
        if self.domain == AF_UNIX {
            // Apresentação de quem conectou (ver `connect`).
            let mut b = [0u8; 24];
            if new.exact(&mut b, 0)? {
                let n =
                    |i: usize| u64::from_le_bytes(b[8 * i..8 * i + 8].try_into().expect("8 bytes"));
                // O canal é da memória comum: só vale dentro da mesma árvore.
                if n(1) == u64::from(tree::root()) {
                    scm_rights::assume(n(2), 1);
                    new.link_channel(n(2), 1);
                }
            }
        }
        *lock(&new.local) = lock(&self.local).clone();
        *lock(&new.pair) = from.get(2..).unwrap_or_default().to_vec();
        Ok((new, from))
    }

    pub fn connect(&self, end: &[u8]) -> Result<(), i64> {
        // AF_UNSPEC desfaz a associação de um datagrama.
        if self.kind == SOCK_DGRAM && family(end) == 0 {
            let zero = vec![0u8; if self.domain == AF_INET6 { 28 } else { 16 }];
            // SAFETY: endereço zerado.
            unsafe { ws::connect(self.s, zero.as_ptr().cast(), zero.len() as i32) };
            lock(&self.pair).clear();
            return Ok(());
        }
        let h = self.destination(end)?;
        if self.kind == SOCK_DGRAM {
            if self.domain == AF_UNIX {
                self.ensure_port()?;
            }
            report_icmp(self.s, true);
        }
        let without_wait = self.without_wait.load(Ordering::Relaxed);
        if self.kind != SOCK_DGRAM && (!without_wait || self.domain == AF_UNIX) {
            self.connect_blocking(&h)?;
        } else if self.kind != SOCK_DGRAM {
            return self.connect_in_progress(&h);
        } else {
            // SAFETY: sockaddr do tamanho informado.
            let r = unsafe { ws::connect(self.s, h.as_ptr().cast(), h.len() as i32) };
            if r != 0 {
                let mut e = error();
                if e == -EAGAIN {
                    e = -EINPROGRESS;
                    // No AF_UNIX do Linux o connect não fica "em andamento".
                    if self.domain == AF_UNIX {
                        e = self
                            .wait_connection()
                            .map_or_else(|e| e, |()| self.error_pending());
                    }
                }
                if e != 0 {
                    return Err(e);
                }
            }
        }
        if self.domain == AF_UNIX {
            *lock(&self.pair) = end[2..].to_vec();
            if self.kind != SOCK_DGRAM {
                let c = scm_rights::new_channel();
                let mut b = *b"elfoUNIX";
                let mut m = Vec::new();
                for x in [u64::from_le_bytes(b), u64::from(tree::root()), c] {
                    b = x.to_le_bytes();
                    m.extend_from_slice(&b);
                }
                self.send_to(&m, None)?;
                self.link_channel(c, 0);
            }
        }
        Ok(())
    }

    /// `connect` não bloqueante: o Winsock não pode conectar sem bloquear num filho de fork, então
    /// a conexão corre numa thread e `poll`/`SO_ERROR` olham o resultado, como no Linux.
    fn connect_in_progress(&self, h: &[u8]) -> Result<(), i64> {
        match self.connection.state.load(Ordering::SeqCst) {
            1 => return Err(-EALREADY),
            2 if self.connection.error.load(Ordering::SeqCst) != 0 => {
                self.connection.state.store(0, Ordering::SeqCst);
                return Err(self.connection.error.swap(0, Ordering::SeqCst));
            }
            2 => return Err(-106),
            _ => {}
        }
        self.connection.state.store(1, Ordering::SeqCst);
        let (s, h) = (self.s, h.to_vec());
        let this = Arc::clone(&self.connection);
        std::thread::spawn(move || {
            let mut nb = 0u32;
            // SAFETY: argumento de FIONBIO; o descritor vive enquanto o convidado o tiver.
            unsafe { ws::ioctlsocket(s, ws::FIONBIO, &mut nb) };
            // SAFETY: sockaddr do tamanho informado.
            let r = unsafe { ws::connect(s, h.as_ptr().cast(), h.len() as i32) };
            let e = if r == 0 { 0 } else { error() };
            nb = 1;
            // SAFETY: idem.
            unsafe { ws::ioctlsocket(s, ws::FIONBIO, &mut nb) };
            this.error.store(e, Ordering::SeqCst);
            this.state.store(2, Ordering::SeqCst);
        });
        Err(-EINPROGRESS)
    }

    fn wait_connection(&self) -> Result<(), i64> {
        let deadline = self.deadline_tx.load(Ordering::Relaxed);
        self.wait(
            true,
            (deadline != 0).then(|| Duration::from_micros(deadline)),
        )
        // O connect em andamento não recomeça.
        .map_err(|e| if e == -ERESTART { -EINTR } else { e })
    }

    /// Connect de socket bloqueante do convidado. O connect não bloqueante do Winsock deixa o
    /// processo com um estado que derruba o primeiro connect de um filho de fork; por isso a
    /// conexão é feita bloqueando, numa thread, enquanto quem chamou segue atento a sinais.
    fn connect_blocking(&self, h: &[u8]) -> Result<(), i64> {
        let (s, h) = (self.s, h.to_vec());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut nb = 0u32;
            // SAFETY: argumento de FIONBIO; o descritor vive enquanto o convidado o tiver.
            unsafe { ws::ioctlsocket(s, ws::FIONBIO, &mut nb) };
            // SAFETY: sockaddr do tamanho informado.
            let r = unsafe { ws::connect(s, h.as_ptr().cast(), h.len() as i32) };
            let e = if r == 0 { 0 } else { error() };
            nb = 1;
            // SAFETY: idem.
            unsafe { ws::ioctlsocket(s, ws::FIONBIO, &mut nb) };
            let _ = tx.send(e);
        });
        let deadline = self.deadline_tx.load(Ordering::Relaxed);
        let start = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_millis(5)) {
                Ok(0) => return Ok(()),
                Ok(e) => return Err(e),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err(-ECONNABORTED),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
            if signals::delivery() {
                return Err(-EINTR);
            }
            if deadline != 0 && start.elapsed() >= Duration::from_micros(deadline) {
                return Err(-EINPROGRESS);
            }
        }
    }

    /// Datagrama AF_UNIX sem bind precisa de uma porta para receber resposta.
    fn ensure_port(&self) -> Result<(), i64> {
        if self.name_host().is_err() {
            self.link_host(&loopback(0))?;
        }
        self.register_port();
        Ok(())
    }

    fn send_to(&self, data: &[u8], destination: Option<&[u8]>) -> Result<usize, i64> {
        let n = data.len().min(i32::MAX as usize) as i32;
        let mut fail = 0;
        let mut host = || {
            // SAFETY: fatia e endereço válidos.
            let r = unsafe {
                match destination {
                    Some(h) => ws::sendto(
                        self.s,
                        data.as_ptr(),
                        n,
                        0,
                        h.as_ptr().cast(),
                        h.len() as i32,
                    ),
                    None => ws::send(self.s, data.as_ptr(), n, 0),
                }
            };
            if r < 0 {
                // SAFETY: sem pré-condições.
                fail = unsafe { ws::WSAGetLastError() };
            }
            r as isize
        };
        let r = match self.channel() {
            Some((c, side)) if self.kind != SOCK_DGRAM => scm_rights::send(c, side, host),
            _ if self.kind == SOCK_DGRAM && self.domain == AF_UNIX && scm_rights::attached() => {
                let para = match destination {
                    Some(h) => port_of(h),
                    None => self.name_pair_host().map_or(0, |h| port_of(&h)),
                };
                scm_rights::send_datagram(self.port(), para, data, host)
            }
            _ => host(),
        };
        if r >= 0 {
            // O AF_UNIX do Windows aceita o primeiro envio a um par que já fechou; um envio
            // vazio logo depois acusa a conexão desfeita. O Linux responde EPIPE já no primeiro.
            if self.domain == AF_UNIX && self.kind != SOCK_DGRAM {
                // SAFETY: envio de zero bytes.
                if unsafe { ws::send(self.s, data.as_ptr(), 0, 0) } < 0 {
                    return Err(-EPIPE);
                }
            }
            return Ok(r as usize);
        }
        // Escrever para um par que já fechou é EPIPE no Linux; no TCP, o RST ainda aparece uma
        // vez como ECONNRESET.
        Err(match translate(fail) {
            e if e == -ECONNABORTED => -EPIPE,
            e if e == -ECONNRESET && self.domain == AF_UNIX => -EPIPE,
            // O AF_UNIX do Windows pode responder "tente de novo" a um par que já fechou.
            e if e == -EAGAIN
                && self.kind != SOCK_DGRAM
                && self.probe(ws::POLLWRNORM, 0) & ws::POLLHUP != 0 =>
            {
                -EPIPE
            }
            e => e,
        })
    }

    /// Stream: manda tudo (ou o que couber, sem bloqueio).
    fn send_everything(&self, data: &[u8], flags: u32) -> Result<usize, i64> {
        let mut done = 0;
        loop {
            match self.blocking(true, flags, || self.send_to(&data[done..], None)) {
                Ok(n) => done += n,
                Err(e) if done == 0 => return Err(e),
                Err(_) => return Ok(done),
            }
            if done >= data.len() {
                return Ok(done);
            }
        }
    }

    pub fn send(&self, data: &[u8], flags: u32, destination: Option<&[u8]>) -> Result<usize, i64> {
        if self.domain == AF_NETLINK {
            let mut pid = self.pid_nl.load(Ordering::Relaxed);
            if pid == 0 {
                pid = tree::my();
                self.pid_nl.store(pid, Ordering::Relaxed);
            }
            lock(&self.queue_nl).extend(netlink::reply(data, pid));
            return Ok(data.len());
        }
        match self.kind {
            SOCK_STREAM => self.send_everything(data, flags),
            SOCK_SEQPACKET => {
                if data.len() >= MAX_DATAGRAM * 16 {
                    return Err(-EMSGSIZE);
                }
                let mut m = (data.len() as u32).to_le_bytes().to_vec();
                m.extend_from_slice(data);
                self.send_everything(&m, flags)?;
                Ok(data.len())
            }
            _ => {
                let h = destination.map(|d| self.destination(d)).transpose()?;
                if self.domain == AF_UNIX {
                    self.ensure_port()?;
                }
                self.blocking(true, flags, || self.send_to(data, h.as_deref()))
            }
        }
    }

    /// Uma leitura do host: (bytes, endereço de origem).
    fn receive(&self, buf: &mut [u8], flags: i32) -> Result<(usize, Vec<u8>), i64> {
        let mut h = vec![0u8; 128];
        let mut hn = h.len() as i32;
        let n = buf.len().min(i32::MAX as usize) as i32;
        let mut fail = 0;
        let mut host = |n: i32| {
            // SAFETY: buffers dos tamanhos informados.
            let r = unsafe {
                if self.kind == SOCK_DGRAM {
                    ws::recvfrom(
                        self.s,
                        buf.as_mut_ptr(),
                        n,
                        flags,
                        h.as_mut_ptr().cast(),
                        &mut hn,
                    )
                } else {
                    hn = 0;
                    ws::recv(self.s, buf.as_mut_ptr(), n, flags)
                }
            };
            if r < 0 {
                // SAFETY: sem pré-condições.
                fail = unsafe { ws::WSAGetLastError() };
            }
            r as isize
        };
        let r = match self.channel() {
            Some((c, side)) if self.kind != SOCK_DGRAM => {
                let peeking = flags & ws::MSG_PEEK != 0;
                scm_rights::receive(c, side, n as usize, peeking, |t| host(t as i32))
            }
            _ => host(n),
        };
        if r < 0 {
            return match translate(fail) {
                // Depois de shutdown(SHUT_RD), o Linux devolve fim.
                e if e == -EPIPE => Ok((0, Vec::new())),
                e => Err(e),
            };
        }
        h.truncate(hn as usize);
        if self.kind == SOCK_DGRAM && self.domain == AF_UNIX && flags & ws::MSG_PEEK == 0 {
            scm_rights::arrived_datagram(
                self.port(),
                port_of(&h),
                &buf[..(r as usize).min(buf.len())],
            );
        }
        Ok((r as usize, h))
    }

    fn exact(&self, buf: &mut [u8], flags: u32) -> Result<bool, i64> {
        let mut done = 0;
        while done < buf.len() {
            // A mensagem já começou: o resto está a caminho.
            let flags = if done == 0 { flags } else { 0 };
            let (n, _) = self.blocking(false, flags, || self.receive(&mut buf[done..], 0))?;
            if n == 0 {
                return Ok(false);
            }
            done += n;
        }
        Ok(true)
    }

    /// Lê: (bytes copiados, tamanho real da mensagem, origem).
    pub fn recv(&self, buf: &mut [u8], flags: u32) -> Result<(usize, usize, Address), i64> {
        if self.domain == AF_NETLINK {
            return self.receive_netlink(buf, flags);
        }
        let peek = if flags & MSG_PEEK != 0 {
            ws::MSG_PEEK
        } else {
            0
        };
        match self.kind {
            SOCK_STREAM => {
                if buf.is_empty() {
                    return Ok((0, 0, Vec::new()));
                }
                let mut done = 0;
                loop {
                    match self.blocking(false, flags, || self.receive(&mut buf[done..], peek)) {
                        Ok((0, _)) => break,
                        Ok((n, _)) => done += n,
                        Err(e) if done == 0 => return Err(e),
                        Err(_) => break,
                    }
                    // A leitura não atravessa uma entrega de descritores.
                    if flags & MSG_WAITALL == 0
                        || peek != 0
                        || done == buf.len()
                        || scm_rights::reached()
                    {
                        break;
                    }
                }
                Ok((done, done, Vec::new()))
            }
            SOCK_SEQPACKET => {
                let mut retained = lock(&self.retained);
                let msg = match retained.take() {
                    Some(m) => m,
                    None => {
                        let mut t = [0u8; 4];
                        if !self.exact(&mut t, flags)? {
                            return Ok((0, 0, Vec::new()));
                        }
                        let mut m = vec![0u8; u32::from_le_bytes(t) as usize];
                        self.exact(&mut m, 0)?;
                        m
                    }
                };
                let n = msg.len().min(buf.len());
                buf[..n].copy_from_slice(&msg[..n]);
                let total = msg.len();
                if peek != 0 {
                    *retained = Some(msg);
                }
                Ok((n, total, Vec::new()))
            }
            _ => {
                let mut everything = vec![0u8; MAX_DATAGRAM];
                let (total, h) =
                    self.blocking(false, flags, || self.receive(&mut everything, peek))?;
                let n = total.min(buf.len());
                buf[..n].copy_from_slice(&everything[..n]);
                Ok((n, total, self.origin(h)))
            }
        }
    }

    fn receive_netlink(&self, buf: &mut [u8], flags: u32) -> Result<(usize, usize, Address), i64> {
        loop {
            {
                let mut queue = lock(&self.queue_nl);
                if let Some(m) = queue.front() {
                    let (n, total) = (m.len().min(buf.len()), m.len());
                    buf[..n].copy_from_slice(&m[..n]);
                    if flags & MSG_PEEK == 0 {
                        queue.pop_front();
                    }
                    return Ok((n, total, netlink::address(0)));
                }
            }
            if flags & MSG_DONTWAIT != 0 || self.without_wait.load(Ordering::Relaxed) {
                return Err(-EAGAIN);
            }
            if signals::delivery() {
                return Err(-ERESTART);
            }
            crate::threads::run_blocking(|| std::thread::sleep(Duration::from_millis(1)));
        }
    }

    pub fn shutdown(&self, como: u64) -> Result<(), i64> {
        if como > 2 {
            return Err(-EINVAL);
        }
        // SAFETY: SD_RECEIVE, SD_SEND e SD_BOTH têm os valores do Linux.
        if unsafe { ws::shutdown(self.s, como as i32) } != 0 {
            return Err(error());
        }
        Ok(())
    }

    pub fn name(&self) -> Result<Address, i64> {
        if self.domain == AF_NETLINK {
            return Ok(netlink::address(self.pid_nl.load(Ordering::Relaxed)));
        }
        if self.domain == AF_UNIX {
            return Ok(unix_of(&lock(&self.local)));
        }
        match self.name_host() {
            Ok(h) => Ok(from_host(h)),
            // Sem bind: o Linux devolve o endereço zerado.
            Err(e) if e == -EINVAL => {
                let mut z = vec![0u8; if self.domain == AF_INET6 { 28 } else { 16 }];
                z[..2].copy_from_slice(&self.domain.to_le_bytes());
                Ok(z)
            }
            Err(e) => Err(e),
        }
    }

    fn name_pair_host(&self) -> Result<Vec<u8>, i64> {
        let mut h = vec![0u8; 128];
        let mut n = h.len() as i32;
        // SAFETY: buffer de `n` bytes.
        if unsafe { ws::getpeername(self.s, h.as_mut_ptr().cast(), &mut n) } != 0 {
            return Err(error());
        }
        h.truncate(n as usize);
        Ok(h)
    }

    pub fn name_pair(&self) -> Result<Address, i64> {
        let h = self.name_pair_host()?;
        if self.domain == AF_UNIX {
            return Ok(unix_of(&lock(&self.pair)));
        }
        Ok(from_host(h))
    }

    /// `SO_PASSCRED` ligado.
    pub fn wants_credentials(&self, level: u32, name: u32) -> bool {
        self.domain == AF_UNIX
            && lock(&self.stored)
                .get(&(level, name))
                .is_some_and(|v| v.iter().any(|&b| b != 0))
    }

    /// Pid do outro lado de um AF_UNIX stream (SO_PEERCRED).
    pub fn pair_pid(&self) -> u32 {
        let (mut pid, mut n) = (0u32, 0u32);
        // SAFETY: SIO_AF_UNIX_GETPEERPID devolve um ULONG.
        let r = unsafe {
            ws::WSAIoctl(
                self.s,
                ws::SIO_AF_UNIX_GETPEERPID,
                std::ptr::null(),
                0,
                (&raw mut pid).cast(),
                4,
                &mut n,
                std::ptr::null_mut(),
                None,
            )
        };
        if r == 0 { tree::virt(pid) } else { tree::my() }
    }

    /// Bytes que uma leitura entrega sem esperar (FIONREAD).
    pub fn available(&self) -> Result<u32, i64> {
        if self.domain == AF_NETLINK {
            return Ok(lock(&self.queue_nl).front().map_or(0, |m| m.len() as u32));
        }
        if let Some(m) = lock(&self.retained).as_ref() {
            return Ok(m.len() as u32);
        }
        let mut n = 0u32;
        // SAFETY: u_long de saída.
        if unsafe { ws::ioctlsocket(self.s, ws::FIONREAD, &mut n) } != 0 {
            return Err(error());
        }
        Ok(n)
    }

    pub fn setsockopt(&self, level: u32, name: u32, value: &[u8]) -> Result<(), i64> {
        // SOL_NETLINK (grupos, ACKs estendidos...): aceito, sem eventos para entregar.
        if self.domain == AF_NETLINK && level == 270 {
            return Ok(());
        }
        let whole = || {
            value
                .get(..4)
                .map(|b| i32::from_le_bytes(b.try_into().expect("4 bytes")))
                .ok_or(-EINVAL)
        };
        match (level, name) {
            // SO_RCVTIMEO e SO_SNDTIMEO: struct timeval.
            (1, 20 | 21) => {
                let v = value.get(..16).ok_or(-EINVAL)?;
                let s = u64::from_le_bytes(v[..8].try_into().expect("8 bytes"));
                let us = u64::from_le_bytes(v[8..].try_into().expect("8 bytes"));
                let target = if name == 20 {
                    &self.deadline_rx
                } else {
                    &self.deadline_tx
                };
                target.store(
                    s.saturating_mul(1_000_000).saturating_add(us),
                    Ordering::Relaxed,
                );
                return Ok(());
            }
            // SO_LINGER: dois ints no Linux, dois shorts no Windows.
            (1, 13) => {
                let v = value.get(..8).ok_or(-EINVAL)?;
                let l = [v[0], v[1], v[4], v[5]];
                return match option_host(self.s, ws::SOL_SOCKET, ws::SO_LINGER, &l) {
                    0 => Ok(()),
                    e => Err(e),
                };
            }
            _ => {}
        }
        if so_stored(level, name) {
            lock(&self.stored).insert((level, name), value.to_vec());
            return Ok(());
        }
        let (n, o) = option(level, name).ok_or(-ENOPROTOOPT)?;
        // O tamanho do Linux é um int; opções de multicast levam a struct inteira.
        let direct = matches!((level, name), (0, 35 | 36 | 32));
        let v = if direct {
            value.to_vec()
        } else if value.len() >= 4 {
            whole()?.to_le_bytes().to_vec()
        } else {
            u32::from(*value.first().ok_or(-EINVAL)?)
                .to_le_bytes()
                .to_vec()
        };
        match option_host(self.s, n, o, &v) {
            0 => Ok(()),
            e => Err(e),
        }
    }

    pub fn getsockopt(&self, level: u32, name: u32) -> Result<Vec<u8>, i64> {
        let int = |v: u32| Ok(v.to_le_bytes().to_vec());
        match (level, name) {
            (1, 3) => return int(self.kind),
            (1, 4) => {
                if self.connection.state.load(Ordering::SeqCst) == 2 {
                    let e = self.connection.error.swap(0, Ordering::SeqCst);
                    if e != 0 {
                        self.connection.state.store(0, Ordering::SeqCst);
                        return int((-e) as u32);
                    }
                }
                return int((-self.error_pending()) as u32);
            }
            (1, 30) => return int(u32::from(self.listening.load(Ordering::Relaxed))),
            (1, 38) => return int(self.protocol),
            (1, 39) => return int(u32::from(self.domain)),
            // SO_PEERCRED: pid, uid, gid. O convidado é sempre root.
            (1, 17) if self.domain == AF_UNIX => {
                let mut v = self.pair_pid().to_le_bytes().to_vec();
                v.extend(crate::cred::euid().to_le_bytes());
                v.extend(crate::cred::egid().to_le_bytes());
                return Ok(v);
            }
            (1, 20 | 21) => {
                let us = if name == 20 {
                    &self.deadline_rx
                } else {
                    &self.deadline_tx
                }
                .load(Ordering::Relaxed);
                let mut v = (us / 1_000_000).to_le_bytes().to_vec();
                v.extend_from_slice(&(us % 1_000_000).to_le_bytes());
                return Ok(v);
            }
            _ => {}
        }
        if so_stored(level, name) {
            return Ok(lock(&self.stored)
                .get(&(level, name))
                .cloned()
                .unwrap_or_else(|| vec![0; 4]));
        }
        let (n, o) = option(level, name).ok_or(-ENOPROTOOPT)?;
        let mut v = [0u8; 16];
        let mut len = 16;
        // SAFETY: buffer de `len` bytes.
        if unsafe { ws::getsockopt(self.s, n, o, v.as_mut_ptr(), &mut len) } != 0 {
            return Err(error());
        }
        let mut v = v[..len as usize].to_vec();
        // Opções booleanas do Windows vêm com um byte.
        v.resize(v.len().max(4), 0);
        Ok(v)
    }
}

/// Porta de um sockaddr_in do host.
fn port_of(h: &[u8]) -> u16 {
    h.get(2..4).map_or(0, |p| u16::from_be_bytes([p[0], p[1]]))
}

/// Arquivo exclusivo que some quando o último handle fecha, mesmo se o processo morrer.
fn take_ownership(path: &std::path::Path) -> Result<std::fs::File, i64> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(path)
        .map_err(|_| -EADDRINUSE)
}

/// Opções do Linux sem efeito no Windows (reuso de porta, cork, prioridade...).
fn so_stored(level: u32, name: u32) -> bool {
    matches!(
        (level, name),
        (1, 2 | 12 | 15 | 16 | 18 | 25 | 36) | (6, 3 | 9 | 12 | 18) | (0, 8 | 11) | (41, 49 | 67)
    )
}

/// (nível, opção) do Linux para o Winsock.
fn option(level: u32, name: u32) -> Option<(i32, i32)> {
    let (n, o) = match (level, name) {
        (1, 6) => (ws::SOL_SOCKET, ws::SO_BROADCAST),
        (1, 7) => (ws::SOL_SOCKET, ws::SO_SNDBUF),
        (1, 8) => (ws::SOL_SOCKET, ws::SO_RCVBUF),
        (1, 9) => (ws::SOL_SOCKET, ws::SO_KEEPALIVE),
        (1, 10) => (ws::SOL_SOCKET, ws::SO_OOBINLINE),
        (0, 1) => (ws::IPPROTO_IP, ws::IP_TOS),
        (0, 2) => (ws::IPPROTO_IP, ws::IP_TTL),
        (0, 32) => (ws::IPPROTO_IP, ws::IP_MULTICAST_IF),
        (0, 33) => (ws::IPPROTO_IP, ws::IP_MULTICAST_TTL),
        (0, 34) => (ws::IPPROTO_IP, ws::IP_MULTICAST_LOOP),
        (0, 35) => (ws::IPPROTO_IP, ws::IP_ADD_MEMBERSHIP),
        (0, 36) => (ws::IPPROTO_IP, ws::IP_DROP_MEMBERSHIP),
        (6, 1) => (ws::IPPROTO_TCP, ws::TCP_NODELAY),
        (6, 4) => (ws::IPPROTO_TCP, ws::TCP_KEEPIDLE),
        (6, 5) => (ws::IPPROTO_TCP, ws::TCP_KEEPINTVL),
        (6, 6) => (ws::IPPROTO_TCP, ws::TCP_KEEPCNT),
        (41, 16) => (ws::IPPROTO_IPV6, ws::IPV6_UNICAST_HOPS),
        (41, 26) => (ws::IPPROTO_IPV6, ws::IPV6_V6ONLY),
        _ => return None,
    };
    Some((n, o))
}
