//! Sockets do Linux sobre o Winsock. O handle do host fica sempre sem bloqueio; a espera, o
//! prazo e a interrupção por sinal são feitos aqui, como o Linux faz.
//!
//! AF_UNIX: stream usa o AF_UNIX do Windows; o datagrama, que o Windows não tem, vai por UDP
//! no loopback; SEQPACKET é stream com o tamanho na frente de cada mensagem. O nome do
//! convidado é um nó de socket na raiz dele; o endereço do host sai da identidade desse nó.

use super::espera::{POLLERR, POLLHUP, POLLIN, POLLOUT};
use super::netlink::{self, AF_NETLINK};
use super::passa;
use super::{ops, with};
use crate::arvore;
use crate::sinais;
use crate::sys::errno::*;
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
const MAIOR_DATAGRAMA: usize = 65536;

/// Endereço no formato do Linux: sockaddr completo, com a família.
pub type Endereco = Vec<u8>;

/// Estado de um `connect` não bloqueante.
#[derive(Default)]
struct Conexao {
    estado: AtomicU8,
    erro: AtomicI64,
}

pub struct Soquete {
    s: ws::SOCKET,
    pub dominio: u16,
    pub tipo: u32,
    pub protocolo: u32,
    pub sem_espera: AtomicBool,
    /// `connect` não bloqueante: 0 nenhum, 1 em andamento (numa thread), 2 concluído com
    /// `conexao_erro` (0 ou errno negativo, entregue uma vez por SO_ERROR).
    conexao: Arc<Conexao>,
    /// SO_RCVTIMEO e SO_SNDTIMEO em microssegundos (0 = sem prazo).
    prazo_rx: AtomicU64,
    prazo_tx: AtomicU64,
    escutando: AtomicBool,
    /// AF_UNIX: nome do convidado (sun_path) deste lado e do outro.
    local: Mutex<Vec<u8>>,
    par: Mutex<Vec<u8>>,
    /// Opções que o Windows não tem; guardadas para o getsockopt.
    guardadas: Mutex<BTreeMap<(u32, u32), Vec<u8>>>,
    /// SEQPACKET: mensagem já tirada do host por um MSG_PEEK.
    retida: Mutex<Option<Vec<u8>>>,
    pub ino: u64,
    /// Nome abstrato: arquivo aberto sem compartilhamento enquanto o socket existir.
    posse: Mutex<Option<std::fs::File>>,
    /// AF_UNIX: o que liga esta ponta à outra para o `SCM_RIGHTS` (0 = nada).
    canal: AtomicU64,
    lado: AtomicU32,
    /// AF_NETLINK: pid do socket e as respostas que esperam leitura.
    pid_nl: AtomicU32,
    fila_nl: Mutex<VecDeque<Vec<u8>>>,
}

impl Drop for Soquete {
    fn drop(&mut self) {
        if let Some((c, lado)) = self.canal() {
            passa::larga(c, lado);
        }
        // SAFETY: o socket é só desta estrutura.
        unsafe { ws::closesocket(self.s) };
    }
}

fn trava<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().expect("mutex de socket envenenado")
}

static UMA: OnceLock<()> = OnceLock::new();

fn inicia() {
    UMA.get_or_init(|| {
        // SAFETY: struct de saída.
        let mut d: ws::WSADATA = unsafe { std::mem::zeroed() };
        // SAFETY: versão 2.2.
        unsafe { ws::WSAStartup(0x202, &mut d) };
    });
}

/// Último erro do Winsock, como errno negativo do Linux.
fn erro() -> i64 {
    // SAFETY: sem pré-condições.
    traduz(unsafe { ws::WSAGetLastError() })
}

pub fn traduz(wsa: i32) -> i64 {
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

fn familia_host(dominio: u16, tipo: u32) -> i32 {
    match dominio {
        AF_UNIX if tipo == SOCK_DGRAM => i32::from(ws::AF_INET),
        AF_UNIX => i32::from(ws::AF_UNIX),
        AF_INET6 => i32::from(ws::AF_INET6),
        _ => i32::from(ws::AF_INET),
    }
}

fn cru(familia: i32, tipo: i32) -> Result<ws::SOCKET, i64> {
    inicia();
    // SAFETY: constantes do Winsock.
    let s = unsafe { ws::socket(familia, tipo, 0) };
    if s == ws::INVALID_SOCKET {
        return Err(erro());
    }
    let mut sim = 1u32;
    // SAFETY: socket aberto; argumento de 4 bytes.
    unsafe { ws::ioctlsocket(s, ws::FIONBIO, &mut sim) };
    Ok(s)
}

fn opcao_host(s: ws::SOCKET, nivel: i32, nome: i32, valor: &[u8]) -> i64 {
    // SAFETY: buffer do tamanho informado.
    let r = unsafe { ws::setsockopt(s, nivel, nome, valor.as_ptr(), valor.len() as i32) };
    if r == 0 { 0 } else { erro() }
}

/// O Windows entrega o ICMP de um datagrama como erro na leitura seguinte; o Linux só faz isso
/// em socket UDP conectado.
fn relata_icmp(s: ws::SOCKET, sim: bool) {
    let valor = u32::from(sim);
    let mut n = 0;
    // SAFETY: SIO_UDP_CONNRESET recebe um BOOL.
    unsafe {
        ws::WSAIoctl(
            s,
            ws::SIO_UDP_CONNRESET,
            (&raw const valor).cast(),
            4,
            std::ptr::null_mut(),
            0,
            &mut n,
            std::ptr::null_mut(),
            None,
        );
    }
}

fn familia(end: &[u8]) -> u16 {
    end.get(..2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
}

/// Endereço do Linux (AF_INET/AF_INET6) no formato do Windows.
fn para_host(end: &[u8], dominio: u16) -> Result<Vec<u8>, i64> {
    let minimo = if dominio == AF_INET6 { 24 } else { 16 };
    if end.len() < minimo {
        return Err(-EINVAL);
    }
    if familia(end) != dominio {
        return Err(-EAFNOSUPPORT);
    }
    let mut h = vec![0u8; if dominio == AF_INET6 { 28 } else { 16 }];
    let n = h.len().min(end.len());
    h[..n].copy_from_slice(&end[..n]);
    if dominio == AF_INET6 {
        h[..2].copy_from_slice(&ws::AF_INET6.to_le_bytes());
    }
    Ok(h)
}

fn do_host(mut h: Vec<u8>) -> Endereco {
    if familia(&h) == ws::AF_INET6 {
        h[..2].copy_from_slice(&AF_INET6.to_le_bytes());
    }
    if h.len() >= 4 && matches!(familia(&h), 2 | 10) {
        let p = u16::from_be_bytes([h[2], h[3]]);
        if p != 0 {
            h[2..4].copy_from_slice(&crate::portas::do_real(p).to_be_bytes());
        }
    }
    h
}

fn loopback(porta: u16) -> Vec<u8> {
    let mut h = vec![0u8; 16];
    h[..2].copy_from_slice(&ws::AF_INET.to_le_bytes());
    h[2..4].copy_from_slice(&porta.to_be_bytes());
    h[4..8].copy_from_slice(&[127, 0, 0, 1]);
    h
}

fn unix_host(caminho: &std::path::Path) -> Result<Vec<u8>, i64> {
    let texto = caminho.to_str().ok_or(-EINVAL)?.as_bytes();
    if texto.len() >= 108 {
        return Err(-ENAMETOOLONG);
    }
    let mut h = vec![0u8; 110];
    h[..2].copy_from_slice(&ws::AF_UNIX.to_le_bytes());
    h[2..2 + texto.len()].copy_from_slice(texto);
    Ok(h)
}

/// Pasta do host com os endereços AF_UNIX.
fn pasta() -> PathBuf {
    let p = std::env::temp_dir().join("elfo-un");
    let _ = std::fs::create_dir_all(&p);
    p
}

fn resumo(partes: &[&[u8]]) -> u64 {
    // FNV-1a.
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for p in partes {
        for &b in *p {
            h = (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
        }
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// Chave do host para um nome AF_UNIX. `cria`: bind (cria o nó); senão, o nó tem que existir.
/// Nome abstrato (começa com NUL) não tem nó.
fn chave(nome: &[u8], cria: bool) -> Result<u64, i64> {
    let raiz = with(|t| t.root.to_string_lossy().into_owned());
    if nome.first() == Some(&0) {
        return Ok(resumo(&[raiz.as_bytes(), b"abstrato", nome]));
    }
    let fim = nome.iter().position(|&b| b == 0).unwrap_or(nome.len());
    let caminho = std::str::from_utf8(&nome[..fim]).map_err(|_| -EINVAL)?;
    if caminho.is_empty() {
        return Err(-ENOENT);
    }
    if cria {
        ops::mknod(AT_FDCWD, caminho, S_IFSOCK | 0o777)
            .map_err(|e| if e == -EEXIST { -EADDRINUSE } else { e })?;
    }
    let s = ops::stat_at(AT_FDCWD, caminho, true)?;
    if s.mode & super::S_IFMT != S_IFSOCK {
        return Err(-ECONNREFUSED);
    }
    Ok(resumo(&[
        raiz.as_bytes(),
        &s.dev.to_le_bytes(),
        &s.ino.to_le_bytes(),
    ]))
}

fn unix_de(nome: &[u8]) -> Endereco {
    let mut e = AF_UNIX.to_le_bytes().to_vec();
    e.extend_from_slice(nome);
    e
}

impl Soquete {
    fn de(s: ws::SOCKET, dominio: u16, tipo: u32, protocolo: u32) -> Self {
        Soquete {
            s,
            dominio,
            tipo,
            protocolo,
            sem_espera: AtomicBool::new(false),
            conexao: Arc::new(Conexao::default()),
            prazo_rx: AtomicU64::new(0),
            prazo_tx: AtomicU64::new(0),
            escutando: AtomicBool::new(false),
            local: Mutex::new(Vec::new()),
            par: Mutex::new(Vec::new()),
            guardadas: Mutex::new(BTreeMap::new()),
            retida: Mutex::new(None),
            ino: super::pipe::novo_ino(),
            posse: Mutex::new(None),
            canal: AtomicU64::new(0),
            lado: AtomicU32::new(0),
            pid_nl: AtomicU32::new(0),
            fila_nl: Mutex::new(VecDeque::new()),
        }
    }

    fn canal(&self) -> Option<(u64, usize)> {
        let c = self.canal.load(Ordering::Relaxed);
        (c != 0).then(|| (c, self.lado.load(Ordering::Relaxed) as usize))
    }

    fn liga_canal(&self, c: u64, lado: usize) {
        self.lado.store(lado as u32, Ordering::Relaxed);
        self.canal.store(c, Ordering::Relaxed);
    }

    /// Porta do host deste socket.
    fn porta(&self) -> u16 {
        self.nome_host().map_or(0, |h| porta_de(&h))
    }

    /// Datagrama AF_UNIX que ganhou porta.
    fn registra_porta(&self) {
        if self.canal().is_none() {
            self.liga_canal(passa::canal_de_porta(self.porta()), 0);
        }
    }

    pub fn handle(&self) -> HANDLE {
        self.s as HANDLE
    }

    /// O que o `SCM_RIGHTS` leva além do handle.
    pub fn estado(&self) -> Vec<u8> {
        let (canal, lado) = self.canal().unwrap_or((0, 0));
        if canal != 0 {
            passa::em_voo(canal, lado);
        }
        let mut v = Vec::new();
        let mut n = |x: u64| v.extend_from_slice(&x.to_le_bytes());
        for x in [
            u64::from(self.dominio),
            u64::from(self.tipo),
            u64::from(self.protocolo),
            u64::from(self.sem_espera.load(Ordering::Relaxed)),
            self.prazo_rx.load(Ordering::Relaxed),
            self.prazo_tx.load(Ordering::Relaxed),
            u64::from(self.escutando.load(Ordering::Relaxed)),
            self.ino,
            canal,
            lado as u64,
        ] {
            n(x);
        }
        let (local, par) = (trava(&self.local), trava(&self.par));
        n(local.len() as u64);
        v.extend_from_slice(&local);
        v.extend_from_slice(&par);
        v
    }

    /// Socket que chegou por `SCM_RIGHTS`.
    pub fn importa(s: usize, estado: &[u8]) -> Self {
        inicia();
        let n =
            |i: usize| u64::from_le_bytes(estado[8 * i..8 * i + 8].try_into().expect("8 bytes"));
        let mut q = Self::de(s as ws::SOCKET, n(0) as u16, n(1) as u32, n(2) as u32);
        q.sem_espera.store(n(3) != 0, Ordering::Relaxed);
        q.prazo_rx.store(n(4), Ordering::Relaxed);
        q.prazo_tx.store(n(5), Ordering::Relaxed);
        q.escutando.store(n(6) != 0, Ordering::Relaxed);
        q.ino = n(7);
        if n(8) != 0 {
            passa::assume(n(8), n(9) as usize);
            q.liga_canal(n(8), n(9) as usize);
        }
        let nomes = &estado[88..];
        let (local, par) = nomes.split_at(n(10) as usize);
        *trava(&q.local) = local.to_vec();
        *trava(&q.par) = par.to_vec();
        q
    }

    /// socket(2), sem os bits SOCK_NONBLOCK e SOCK_CLOEXEC.
    pub fn novo(dominio: u16, tipo: u32, protocolo: u32) -> Result<Self, i64> {
        if dominio == AF_NETLINK {
            // Só o NETLINK_ROUTE (interfaces e endereços); o handle do host é só um suporte.
            if !matches!(tipo, SOCK_RAW | SOCK_DGRAM) {
                return Err(-ESOCKTNOSUPPORT);
            }
            if protocolo != 0 {
                return Err(-EPROTONOSUPPORT);
            }
            let s = cru(i32::from(ws::AF_INET), ws::SOCK_DGRAM)?;
            return Ok(Self::de(s, dominio, tipo, protocolo));
        }
        match (dominio, tipo, protocolo) {
            (AF_UNIX, SOCK_STREAM | SOCK_DGRAM | SOCK_SEQPACKET, 0) => {}
            (AF_INET | AF_INET6, SOCK_STREAM, 0 | 6) => {}
            (AF_INET | AF_INET6, SOCK_DGRAM, 0 | 17) => {}
            (AF_INET | AF_INET6, SOCK_DGRAM, _) => return Err(-EACCES),
            (AF_INET | AF_INET6, 3, _) => return Err(-EPERM),
            (AF_UNIX | AF_INET | AF_INET6, _, _) => return Err(-EPROTONOSUPPORT),
            _ => return Err(-EAFNOSUPPORT),
        }
        let tipo_host = if tipo == SOCK_DGRAM {
            ws::SOCK_DGRAM
        } else {
            ws::SOCK_STREAM
        };
        let s = cru(familia_host(dominio, tipo), tipo_host)?;
        if dominio == AF_INET6 {
            // No Linux, um socket IPv6 também atende IPv4.
            opcao_host(s, ws::IPPROTO_IPV6, ws::IPV6_V6ONLY, &0u32.to_le_bytes());
        }
        if tipo == SOCK_DGRAM {
            relata_icmp(s, false);
        }
        Ok(Self::de(s, dominio, tipo, protocolo))
    }

    /// socketpair(AF_UNIX).
    pub fn par(tipo: u32) -> Result<(Self, Self), i64> {
        let a = Self::novo(AF_UNIX, tipo, 0)?;
        if tipo == SOCK_DGRAM {
            let b = Self::novo(AF_UNIX, tipo, 0)?;
            for s in [&a, &b] {
                s.liga_host(&loopback(0))?;
            }
            a.conecta_host(&b.nome_host()?)?;
            b.conecta_host(&a.nome_host()?)?;
            a.registra_porta();
            b.registra_porta();
            return Ok((a, b));
        }
        let ouve = Self::novo(AF_UNIX, tipo, 0)?;
        static N: AtomicU64 = AtomicU64::new(0);
        let arquivo = pasta().join(format!(
            "p{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&arquivo);
        let end = unix_host(&arquivo)?;
        let feito = (|| {
            ouve.liga_host(&end)?;
            // SAFETY: socket ligado.
            if unsafe { ws::listen(ouve.s, 1) } != 0 {
                return Err(erro());
            }
            // Não bloqueante, o connect do Winsock derruba um filho de fork; com a fila de espera
            // do listen ele completa na hora.
            a.bloqueante(true);
            let r = a.conecta_host(&end);
            a.bloqueante(false);
            r?;
            // SAFETY: sem endereço de saída.
            let s = unsafe { ws::accept(ouve.s, std::ptr::null_mut(), std::ptr::null_mut()) };
            if s == ws::INVALID_SOCKET {
                return Err(erro());
            }
            Ok(Self::de(s, AF_UNIX, tipo, 0))
        })();
        let _ = std::fs::remove_file(&arquivo);
        let b = feito?;
        let c = passa::novo_canal();
        a.liga_canal(c, 0);
        passa::assume(c, 1);
        b.liga_canal(c, 1);
        Ok((a, b))
    }

    /// TCP e UDP em IPv4/IPv6 passam pela tabela de portas do contêiner.
    fn mapeia_portas(&self) -> bool {
        matches!(self.dominio, AF_INET | AF_INET6) && matches!(self.tipo, SOCK_STREAM | SOCK_DGRAM)
    }

    fn liga_host(&self, h: &[u8]) -> Result<(), i64> {
        // SAFETY: sockaddr do tamanho informado.
        let r = unsafe { ws::bind(self.s, h.as_ptr().cast(), h.len() as i32) };
        if r == 0 { Ok(()) } else { Err(erro()) }
    }

    /// connect do host em socket local (loopback ou AF_UNIX), esperando terminar.
    fn conecta_host(&self, h: &[u8]) -> Result<(), i64> {
        // SAFETY: sockaddr do tamanho informado.
        if unsafe { ws::connect(self.s, h.as_ptr().cast(), h.len() as i32) } == 0 {
            return Ok(());
        }
        let e = erro();
        if e != -EAGAIN {
            return Err(e);
        }
        self.aguarda(true, None)?;
        match self.erro_pendente() {
            0 => Ok(()),
            e => Err(e),
        }
    }

    fn nome_host(&self) -> Result<Vec<u8>, i64> {
        let mut h = vec![0u8; 128];
        let mut n = h.len() as i32;
        // SAFETY: buffer de `n` bytes.
        if unsafe { ws::getsockname(self.s, h.as_mut_ptr().cast(), &mut n) } != 0 {
            return Err(erro());
        }
        h.truncate(n as usize);
        Ok(h)
    }

    /// SO_ERROR traduzido (lê e limpa).
    pub fn erro_pendente(&self) -> i64 {
        let mut v = [0u8; 4];
        let mut n = 4;
        // SAFETY: int de saída.
        unsafe { ws::getsockopt(self.s, ws::SOL_SOCKET, ws::SO_ERROR, v.as_mut_ptr(), &mut n) };
        traduz(i32::from_le_bytes(v))
    }

    fn bloqueante(&self, sim: bool) {
        let mut nb = u32::from(!sim);
        // SAFETY: argumento de FIONBIO.
        unsafe { ws::ioctlsocket(self.s, ws::FIONBIO, &mut nb) };
    }
    fn sonda(&self, quer: i16, ms: i32) -> i16 {
        let mut p = ws::WSAPOLLFD {
            fd: self.s,
            events: quer,
            revents: 0,
        };
        // SAFETY: um descritor.
        if unsafe { ws::WSAPoll(&mut p, 1, ms) } < 0 {
            return ws::POLLERR;
        }
        p.revents
    }

    /// Espera ficar legível ou gravável. EINTR se um handler rodar, EAGAIN no prazo.
    fn aguarda(&self, escrita: bool, prazo: Option<Duration>) -> Result<(), i64> {
        let quer = if escrita {
            ws::POLLWRNORM
        } else {
            ws::POLLRDNORM
        };
        let inicio = Instant::now();
        loop {
            if self.sonda(quer, 10) != 0 {
                return Ok(());
            }
            if sinais::entrega() {
                // Com prazo no socket o Linux não recomeça.
                return Err(if prazo.is_some() { -EINTR } else { -ERESTART });
            }
            if prazo.is_some_and(|p| inicio.elapsed() >= p) {
                return Err(-EAGAIN);
            }
        }
    }

    /// Repete `op` enquanto ela daria EAGAIN e o socket puder bloquear.
    fn bloqueando<T>(
        &self,
        escrita: bool,
        flags: u32,
        mut op: impl FnMut() -> Result<T, i64>,
    ) -> Result<T, i64> {
        loop {
            match op() {
                Err(e) if e == -EAGAIN => {}
                r => return r,
            }
            if flags & MSG_DONTWAIT != 0 || self.sem_espera.load(Ordering::Relaxed) {
                return Err(-EAGAIN);
            }
            let prazo = if escrita {
                &self.prazo_tx
            } else {
                &self.prazo_rx
            }
            .load(Ordering::Relaxed);
            self.aguarda(escrita, (prazo != 0).then(|| Duration::from_micros(prazo)))?;
        }
    }

    /// Eventos prontos, nos bits do Linux.
    pub fn pronto(&self) -> u32 {
        if self.dominio == AF_NETLINK {
            let lendo = if trava(&self.fila_nl).is_empty() {
                0
            } else {
                POLLIN | 0x40
            };
            return lendo | POLLOUT | 0x100;
        }
        if trava(&self.retida).is_some() {
            return POLLIN | 0x40 | POLLOUT | 0x100;
        }
        match self.conexao.estado.load(Ordering::SeqCst) {
            // A conexão ainda corre na thread: nada está pronto.
            1 => return 0,
            2 if self.conexao.erro.load(Ordering::SeqCst) != 0 => {
                return POLLOUT | 0x100 | POLLERR | POLLHUP;
            }
            _ => {}
        }
        let r = self.sonda(ws::POLLRDNORM | ws::POLLWRNORM, 0);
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
        if e & POLLIN != 0 && self.tipo == SOCK_STREAM && !self.escutando.load(Ordering::Relaxed) {
            let mut b = 0u8;
            // SAFETY: um byte, sem consumir.
            if unsafe { ws::recv(self.s, &mut b, 1, ws::MSG_PEEK) } == 0 {
                e |= POLLRDHUP;
            }
        }
        e
    }

    /// Põe uma mensagem na fila de um soquete netlink (o aviso de `mq_notify` com `SIGEV_THREAD`).
    pub fn injeta_netlink(&self, dados: &[u8]) -> bool {
        if self.dominio != AF_NETLINK {
            return false;
        }
        trava(&self.fila_nl).push_back(dados.to_vec());
        true
    }

    pub fn bind(&self, end: &[u8]) -> Result<(), i64> {
        if self.dominio == AF_NETLINK {
            if familia(end) != AF_NETLINK || end.len() < 12 {
                return Err(-EINVAL);
            }
            let pid = u32::from_le_bytes(end[4..8].try_into().expect("4 bytes"));
            self.pid_nl.store(
                if pid == 0 { arvore::meu() } else { pid },
                Ordering::Relaxed,
            );
            return Ok(());
        }
        if self.dominio != AF_UNIX {
            let mut h = para_host(end, self.dominio)?;
            let guest = u16::from_be_bytes([h[2], h[3]]);
            let mapeia = self.mapeia_portas() && guest != 0;
            if mapeia {
                h[2..4].copy_from_slice(&crate::portas::para_bind(guest).to_be_bytes());
            }
            self.liga_host(&h)?;
            if mapeia {
                let n = self.nome_host()?;
                crate::portas::registra(guest, u16::from_be_bytes([n[2], n[3]]));
            }
            return Ok(());
        }
        if familia(end) != AF_UNIX {
            return Err(-EINVAL);
        }
        let mut local = trava(&self.local);
        if !local.is_empty() {
            return Err(-EINVAL);
        }
        // Só a família: nome abstrato escolhido pelo sistema (autobind).
        let nome = if end.len() == 2 {
            static N: AtomicU64 = AtomicU64::new(0);
            let n = u64::from(std::process::id()) << 20 | N.fetch_add(1, Ordering::Relaxed);
            format!("\0{n:05x}").into_bytes()
        } else {
            end[2..].to_vec()
        };
        let k = chave(&nome, true)?;
        let base = pasta();
        // Um nome abstrato é de quem o ligou até o socket fechar.
        if nome[0] == 0 {
            *trava(&self.posse) = Some(toma_posse(&base.join(format!("a{k:016x}")))?);
        }
        if self.tipo == SOCK_DGRAM {
            let arquivo = base.join(format!("d{k:016x}"));
            self.liga_host(&loopback(0))?;
            let h = self.nome_host()?;
            let porta = u16::from_be_bytes([h[2], h[3]]);
            std::fs::write(&arquivo, porta.to_string()).map_err(|_| -EIO)?;
            std::fs::write(base.join(format!("p{porta}.nome")), &nome).map_err(|_| -EIO)?;
            self.registra_porta();
        } else {
            let arquivo = base.join(format!("s{k:016x}"));
            let h = unix_host(&arquivo)?;
            // Sobra de uma execução anterior.
            let _ = std::fs::remove_file(&arquivo);
            self.liga_host(&h)?;
            std::fs::write(base.join(format!("s{k:016x}.nome")), &nome).map_err(|_| -EIO)?;
        }
        *local = nome;
        Ok(())
    }

    /// Endereço do host para onde mandar, a partir de um nome do convidado.
    fn destino(&self, end: &[u8]) -> Result<Vec<u8>, i64> {
        if self.dominio != AF_UNIX {
            let mut h = para_host(end, self.dominio)?;
            crate::portas::permite_destino(&h)?;
            if self.mapeia_portas() && crate::portas::eh_local(&h) {
                let p = u16::from_be_bytes([h[2], h[3]]);
                h[2..4].copy_from_slice(&crate::portas::para_conexao(p).to_be_bytes());
            }
            return Ok(h);
        }
        if familia(end) != AF_UNIX || end.len() <= 2 {
            return Err(-EINVAL);
        }
        let k = chave(&end[2..], false)?;
        if self.tipo == SOCK_DGRAM {
            let porta = std::fs::read_to_string(pasta().join(format!("d{k:016x}")))
                .ok()
                .and_then(|p| p.parse().ok())
                .ok_or(-ECONNREFUSED)?;
            Ok(loopback(porta))
        } else {
            unix_host(&pasta().join(format!("s{k:016x}")))
        }
    }

    /// Endereço de Linux de quem está em `h` (host).
    fn origem(&self, h: Vec<u8>) -> Endereco {
        if self.dominio != AF_UNIX {
            return do_host(h);
        }
        let arquivo = if self.tipo == SOCK_DGRAM && h.len() >= 4 {
            Some(pasta().join(format!("p{}.nome", u16::from_be_bytes([h[2], h[3]]))))
        } else {
            let caminho: Vec<u8> = h.iter().skip(2).copied().take_while(|&b| b != 0).collect();
            (!caminho.is_empty())
                .then(|| PathBuf::from(format!("{}.nome", String::from_utf8_lossy(&caminho))))
        };
        unix_de(
            &arquivo
                .and_then(|a| std::fs::read(a).ok())
                .unwrap_or_default(),
        )
    }

    pub fn listen(&self, fila: i32) -> Result<(), i64> {
        if self.tipo == SOCK_DGRAM {
            return Err(-EOPNOTSUPP);
        }
        // SAFETY: socket aberto.
        if unsafe { ws::listen(self.s, fila.max(1)) } != 0 {
            return Err(erro());
        }
        self.escutando.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// Conexão aceita e o endereço de quem chamou.
    pub fn accept(&self) -> Result<(Self, Endereco), i64> {
        if self.tipo == SOCK_DGRAM {
            return Err(-EOPNOTSUPP);
        }
        if !self.escutando.load(Ordering::Relaxed) {
            return Err(-EINVAL);
        }
        let (s, h) = self.bloqueando(false, 0, || {
            let mut h = vec![0u8; 128];
            let mut n = h.len() as i32;
            // SAFETY: buffer de `n` bytes.
            let s = unsafe { ws::accept(self.s, h.as_mut_ptr().cast(), &mut n) };
            if s == ws::INVALID_SOCKET {
                return Err(erro());
            }
            h.truncate(n as usize);
            Ok((s, h))
        })?;
        let novo = Self::de(s, self.dominio, self.tipo, self.protocolo);
        let de = self.origem(h);
        if self.dominio == AF_UNIX {
            // Apresentação de quem conectou (ver `connect`).
            let mut b = [0u8; 24];
            if novo.exato(&mut b, 0)? {
                let n =
                    |i: usize| u64::from_le_bytes(b[8 * i..8 * i + 8].try_into().expect("8 bytes"));
                // O canal é da memória comum: só vale dentro da mesma árvore.
                if n(1) == u64::from(arvore::raiz()) {
                    passa::assume(n(2), 1);
                    novo.liga_canal(n(2), 1);
                }
            }
        }
        *trava(&novo.local) = trava(&self.local).clone();
        *trava(&novo.par) = de.get(2..).unwrap_or_default().to_vec();
        Ok((novo, de))
    }

    pub fn connect(&self, end: &[u8]) -> Result<(), i64> {
        // AF_UNSPEC desfaz a associação de um datagrama.
        if self.tipo == SOCK_DGRAM && familia(end) == 0 {
            let zero = vec![0u8; if self.dominio == AF_INET6 { 28 } else { 16 }];
            // SAFETY: endereço zerado.
            unsafe { ws::connect(self.s, zero.as_ptr().cast(), zero.len() as i32) };
            trava(&self.par).clear();
            return Ok(());
        }
        let h = self.destino(end)?;
        if self.tipo == SOCK_DGRAM {
            if self.dominio == AF_UNIX {
                self.garante_porta()?;
            }
            relata_icmp(self.s, true);
        }
        let sem_espera = self.sem_espera.load(Ordering::Relaxed);
        if self.tipo != SOCK_DGRAM && (!sem_espera || self.dominio == AF_UNIX) {
            self.conecta_bloqueando(&h)?;
        } else if self.tipo != SOCK_DGRAM {
            return self.conecta_em_andamento(&h);
        } else {
            // SAFETY: sockaddr do tamanho informado.
            let r = unsafe { ws::connect(self.s, h.as_ptr().cast(), h.len() as i32) };
            if r != 0 {
                let mut e = erro();
                if e == -EAGAIN {
                    e = -EINPROGRESS;
                    // No AF_UNIX do Linux o connect não fica "em andamento".
                    if self.dominio == AF_UNIX {
                        e = self
                            .aguarda_conexao()
                            .map_or_else(|e| e, |()| self.erro_pendente());
                    }
                }
                if e != 0 {
                    return Err(e);
                }
            }
        }
        if self.dominio == AF_UNIX {
            *trava(&self.par) = end[2..].to_vec();
            if self.tipo != SOCK_DGRAM {
                let c = passa::novo_canal();
                let mut b = *b"elfoUNIX";
                let mut m = Vec::new();
                for x in [u64::from_le_bytes(b), u64::from(arvore::raiz()), c] {
                    b = x.to_le_bytes();
                    m.extend_from_slice(&b);
                }
                self.manda(&m, None)?;
                self.liga_canal(c, 0);
            }
        }
        Ok(())
    }

    /// `connect` não bloqueante: o Winsock não pode conectar sem bloquear num filho de fork, então
    /// a conexão corre numa thread e `poll`/`SO_ERROR` olham o resultado, como no Linux.
    fn conecta_em_andamento(&self, h: &[u8]) -> Result<(), i64> {
        match self.conexao.estado.load(Ordering::SeqCst) {
            1 => return Err(-EALREADY),
            2 if self.conexao.erro.load(Ordering::SeqCst) != 0 => {
                self.conexao.estado.store(0, Ordering::SeqCst);
                return Err(self.conexao.erro.swap(0, Ordering::SeqCst));
            }
            2 => return Err(-106),
            _ => {}
        }
        self.conexao.estado.store(1, Ordering::SeqCst);
        let (s, h) = (self.s, h.to_vec());
        let este = Arc::clone(&self.conexao);
        std::thread::spawn(move || {
            let mut nb = 0u32;
            // SAFETY: argumento de FIONBIO; o descritor vive enquanto o convidado o tiver.
            unsafe { ws::ioctlsocket(s, ws::FIONBIO, &mut nb) };
            // SAFETY: sockaddr do tamanho informado.
            let r = unsafe { ws::connect(s, h.as_ptr().cast(), h.len() as i32) };
            let e = if r == 0 { 0 } else { erro() };
            nb = 1;
            // SAFETY: idem.
            unsafe { ws::ioctlsocket(s, ws::FIONBIO, &mut nb) };
            este.erro.store(e, Ordering::SeqCst);
            este.estado.store(2, Ordering::SeqCst);
        });
        Err(-EINPROGRESS)
    }

    fn aguarda_conexao(&self) -> Result<(), i64> {
        let prazo = self.prazo_tx.load(Ordering::Relaxed);
        self.aguarda(true, (prazo != 0).then(|| Duration::from_micros(prazo)))
            // O connect em andamento não recomeça.
            .map_err(|e| if e == -ERESTART { -EINTR } else { e })
    }

    /// Connect de socket bloqueante do convidado. O connect não bloqueante do Winsock deixa o
    /// processo com um estado que derruba o primeiro connect de um filho de fork; por isso a
    /// conexão é feita bloqueando, numa thread, enquanto quem chamou segue atento a sinais.
    fn conecta_bloqueando(&self, h: &[u8]) -> Result<(), i64> {
        let (s, h) = (self.s, h.to_vec());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut nb = 0u32;
            // SAFETY: argumento de FIONBIO; o descritor vive enquanto o convidado o tiver.
            unsafe { ws::ioctlsocket(s, ws::FIONBIO, &mut nb) };
            // SAFETY: sockaddr do tamanho informado.
            let r = unsafe { ws::connect(s, h.as_ptr().cast(), h.len() as i32) };
            let e = if r == 0 { 0 } else { erro() };
            nb = 1;
            // SAFETY: idem.
            unsafe { ws::ioctlsocket(s, ws::FIONBIO, &mut nb) };
            let _ = tx.send(e);
        });
        let prazo = self.prazo_tx.load(Ordering::Relaxed);
        let inicio = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_millis(5)) {
                Ok(0) => return Ok(()),
                Ok(e) => return Err(e),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err(-ECONNABORTED),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
            if sinais::entrega() {
                return Err(-EINTR);
            }
            if prazo != 0 && inicio.elapsed() >= Duration::from_micros(prazo) {
                return Err(-EINPROGRESS);
            }
        }
    }

    /// Datagrama AF_UNIX sem bind precisa de uma porta para receber resposta.
    fn garante_porta(&self) -> Result<(), i64> {
        if self.nome_host().is_err() {
            self.liga_host(&loopback(0))?;
        }
        self.registra_porta();
        Ok(())
    }

    fn manda(&self, dados: &[u8], destino: Option<&[u8]>) -> Result<usize, i64> {
        let n = dados.len().min(i32::MAX as usize) as i32;
        let mut falha = 0;
        let mut host = || {
            // SAFETY: fatia e endereço válidos.
            let r = unsafe {
                match destino {
                    Some(h) => ws::sendto(
                        self.s,
                        dados.as_ptr(),
                        n,
                        0,
                        h.as_ptr().cast(),
                        h.len() as i32,
                    ),
                    None => ws::send(self.s, dados.as_ptr(), n, 0),
                }
            };
            if r < 0 {
                // SAFETY: sem pré-condições.
                falha = unsafe { ws::WSAGetLastError() };
            }
            r as isize
        };
        let r = match self.canal() {
            Some((c, lado)) if self.tipo != SOCK_DGRAM => passa::envia(c, lado, host),
            _ if self.tipo == SOCK_DGRAM && self.dominio == AF_UNIX && passa::anexado() => {
                let para = match destino {
                    Some(h) => porta_de(h),
                    None => self.nome_par_host().map_or(0, |h| porta_de(&h)),
                };
                passa::envia_datagrama(self.porta(), para, dados, host)
            }
            _ => host(),
        };
        if r >= 0 {
            // O AF_UNIX do Windows aceita o primeiro envio a um par que já fechou; um envio
            // vazio logo depois acusa a conexão desfeita. O Linux responde EPIPE já no primeiro.
            if self.dominio == AF_UNIX && self.tipo != SOCK_DGRAM {
                // SAFETY: envio de zero bytes.
                if unsafe { ws::send(self.s, dados.as_ptr(), 0, 0) } < 0 {
                    return Err(-EPIPE);
                }
            }
            return Ok(r as usize);
        }
        // Escrever para um par que já fechou é EPIPE no Linux; no TCP, o RST ainda aparece uma
        // vez como ECONNRESET.
        Err(match traduz(falha) {
            e if e == -ECONNABORTED => -EPIPE,
            e if e == -ECONNRESET && self.dominio == AF_UNIX => -EPIPE,
            // O AF_UNIX do Windows pode responder "tente de novo" a um par que já fechou.
            e if e == -EAGAIN
                && self.tipo != SOCK_DGRAM
                && self.sonda(ws::POLLWRNORM, 0) & ws::POLLHUP != 0 =>
            {
                -EPIPE
            }
            e => e,
        })
    }

    /// Stream: manda tudo (ou o que couber, sem bloqueio).
    fn manda_tudo(&self, dados: &[u8], flags: u32) -> Result<usize, i64> {
        let mut feito = 0;
        loop {
            match self.bloqueando(true, flags, || self.manda(&dados[feito..], None)) {
                Ok(n) => feito += n,
                Err(e) if feito == 0 => return Err(e),
                Err(_) => return Ok(feito),
            }
            if feito >= dados.len() {
                return Ok(feito);
            }
        }
    }

    pub fn send(&self, dados: &[u8], flags: u32, destino: Option<&[u8]>) -> Result<usize, i64> {
        if self.dominio == AF_NETLINK {
            let mut pid = self.pid_nl.load(Ordering::Relaxed);
            if pid == 0 {
                pid = arvore::meu();
                self.pid_nl.store(pid, Ordering::Relaxed);
            }
            trava(&self.fila_nl).extend(netlink::responde(dados, pid));
            return Ok(dados.len());
        }
        match self.tipo {
            SOCK_STREAM => self.manda_tudo(dados, flags),
            SOCK_SEQPACKET => {
                if dados.len() >= MAIOR_DATAGRAMA * 16 {
                    return Err(-EMSGSIZE);
                }
                let mut m = (dados.len() as u32).to_le_bytes().to_vec();
                m.extend_from_slice(dados);
                self.manda_tudo(&m, flags)?;
                Ok(dados.len())
            }
            _ => {
                let h = destino.map(|d| self.destino(d)).transpose()?;
                if self.dominio == AF_UNIX {
                    self.garante_porta()?;
                }
                self.bloqueando(true, flags, || self.manda(dados, h.as_deref()))
            }
        }
    }

    /// Uma leitura do host: (bytes, endereço de origem).
    fn recebe(&self, buf: &mut [u8], flags: i32) -> Result<(usize, Vec<u8>), i64> {
        let mut h = vec![0u8; 128];
        let mut hn = h.len() as i32;
        let n = buf.len().min(i32::MAX as usize) as i32;
        let mut falha = 0;
        let mut host = |n: i32| {
            // SAFETY: buffers dos tamanhos informados.
            let r = unsafe {
                if self.tipo == SOCK_DGRAM {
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
                falha = unsafe { ws::WSAGetLastError() };
            }
            r as isize
        };
        let r = match self.canal() {
            Some((c, lado)) if self.tipo != SOCK_DGRAM => {
                let espiando = flags & ws::MSG_PEEK != 0;
                passa::recebe(c, lado, n as usize, espiando, |t| host(t as i32))
            }
            _ => host(n),
        };
        if r < 0 {
            return match traduz(falha) {
                // Depois de shutdown(SHUT_RD), o Linux devolve fim.
                e if e == -EPIPE => Ok((0, Vec::new())),
                e => Err(e),
            };
        }
        h.truncate(hn as usize);
        if self.tipo == SOCK_DGRAM && self.dominio == AF_UNIX && flags & ws::MSG_PEEK == 0 {
            passa::chegou_datagrama(
                self.porta(),
                porta_de(&h),
                &buf[..(r as usize).min(buf.len())],
            );
        }
        Ok((r as usize, h))
    }

    fn exato(&self, buf: &mut [u8], flags: u32) -> Result<bool, i64> {
        let mut feito = 0;
        while feito < buf.len() {
            // A mensagem já começou: o resto está a caminho.
            let flags = if feito == 0 { flags } else { 0 };
            let (n, _) = self.bloqueando(false, flags, || self.recebe(&mut buf[feito..], 0))?;
            if n == 0 {
                return Ok(false);
            }
            feito += n;
        }
        Ok(true)
    }

    /// Lê: (bytes copiados, tamanho real da mensagem, origem).
    pub fn recv(&self, buf: &mut [u8], flags: u32) -> Result<(usize, usize, Endereco), i64> {
        if self.dominio == AF_NETLINK {
            return self.recebe_netlink(buf, flags);
        }
        let espiar = if flags & MSG_PEEK != 0 {
            ws::MSG_PEEK
        } else {
            0
        };
        match self.tipo {
            SOCK_STREAM => {
                if buf.is_empty() {
                    return Ok((0, 0, Vec::new()));
                }
                let mut feito = 0;
                loop {
                    match self.bloqueando(false, flags, || self.recebe(&mut buf[feito..], espiar)) {
                        Ok((0, _)) => break,
                        Ok((n, _)) => feito += n,
                        Err(e) if feito == 0 => return Err(e),
                        Err(_) => break,
                    }
                    // A leitura não atravessa uma entrega de descritores.
                    if flags & MSG_WAITALL == 0
                        || espiar != 0
                        || feito == buf.len()
                        || passa::alcancou()
                    {
                        break;
                    }
                }
                Ok((feito, feito, Vec::new()))
            }
            SOCK_SEQPACKET => {
                let mut retida = trava(&self.retida);
                let msg = match retida.take() {
                    Some(m) => m,
                    None => {
                        let mut t = [0u8; 4];
                        if !self.exato(&mut t, flags)? {
                            return Ok((0, 0, Vec::new()));
                        }
                        let mut m = vec![0u8; u32::from_le_bytes(t) as usize];
                        self.exato(&mut m, 0)?;
                        m
                    }
                };
                let n = msg.len().min(buf.len());
                buf[..n].copy_from_slice(&msg[..n]);
                let total = msg.len();
                if espiar != 0 {
                    *retida = Some(msg);
                }
                Ok((n, total, Vec::new()))
            }
            _ => {
                let mut tudo = vec![0u8; MAIOR_DATAGRAMA];
                let (total, h) =
                    self.bloqueando(false, flags, || self.recebe(&mut tudo, espiar))?;
                let n = total.min(buf.len());
                buf[..n].copy_from_slice(&tudo[..n]);
                Ok((n, total, self.origem(h)))
            }
        }
    }

    fn recebe_netlink(&self, buf: &mut [u8], flags: u32) -> Result<(usize, usize, Endereco), i64> {
        loop {
            {
                let mut fila = trava(&self.fila_nl);
                if let Some(m) = fila.front() {
                    let (n, total) = (m.len().min(buf.len()), m.len());
                    buf[..n].copy_from_slice(&m[..n]);
                    if flags & MSG_PEEK == 0 {
                        fila.pop_front();
                    }
                    return Ok((n, total, netlink::endereco(0)));
                }
            }
            if flags & MSG_DONTWAIT != 0 || self.sem_espera.load(Ordering::Relaxed) {
                return Err(-EAGAIN);
            }
            if sinais::entrega() {
                return Err(-ERESTART);
            }
            crate::threads::bloqueia(|| std::thread::sleep(Duration::from_millis(1)));
        }
    }

    pub fn shutdown(&self, como: u64) -> Result<(), i64> {
        if como > 2 {
            return Err(-EINVAL);
        }
        // SAFETY: SD_RECEIVE, SD_SEND e SD_BOTH têm os valores do Linux.
        if unsafe { ws::shutdown(self.s, como as i32) } != 0 {
            return Err(erro());
        }
        Ok(())
    }

    pub fn nome(&self) -> Result<Endereco, i64> {
        if self.dominio == AF_NETLINK {
            return Ok(netlink::endereco(self.pid_nl.load(Ordering::Relaxed)));
        }
        if self.dominio == AF_UNIX {
            return Ok(unix_de(&trava(&self.local)));
        }
        match self.nome_host() {
            Ok(h) => Ok(do_host(h)),
            // Sem bind: o Linux devolve o endereço zerado.
            Err(e) if e == -EINVAL => {
                let mut z = vec![0u8; if self.dominio == AF_INET6 { 28 } else { 16 }];
                z[..2].copy_from_slice(&self.dominio.to_le_bytes());
                Ok(z)
            }
            Err(e) => Err(e),
        }
    }

    fn nome_par_host(&self) -> Result<Vec<u8>, i64> {
        let mut h = vec![0u8; 128];
        let mut n = h.len() as i32;
        // SAFETY: buffer de `n` bytes.
        if unsafe { ws::getpeername(self.s, h.as_mut_ptr().cast(), &mut n) } != 0 {
            return Err(erro());
        }
        h.truncate(n as usize);
        Ok(h)
    }

    pub fn nome_par(&self) -> Result<Endereco, i64> {
        let h = self.nome_par_host()?;
        if self.dominio == AF_UNIX {
            return Ok(unix_de(&trava(&self.par)));
        }
        Ok(do_host(h))
    }

    /// `SO_PASSCRED` ligado.
    pub fn quer_credenciais(&self, nivel: u32, nome: u32) -> bool {
        self.dominio == AF_UNIX
            && trava(&self.guardadas)
                .get(&(nivel, nome))
                .is_some_and(|v| v.iter().any(|&b| b != 0))
    }

    /// Pid do outro lado de um AF_UNIX stream (SO_PEERCRED).
    pub fn pid_do_par(&self) -> u32 {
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
        if r == 0 {
            arvore::virt(pid)
        } else {
            arvore::meu()
        }
    }

    /// Bytes que uma leitura entrega sem esperar (FIONREAD).
    pub fn disponivel(&self) -> Result<u32, i64> {
        if self.dominio == AF_NETLINK {
            return Ok(trava(&self.fila_nl).front().map_or(0, |m| m.len() as u32));
        }
        if let Some(m) = trava(&self.retida).as_ref() {
            return Ok(m.len() as u32);
        }
        let mut n = 0u32;
        // SAFETY: u_long de saída.
        if unsafe { ws::ioctlsocket(self.s, ws::FIONREAD, &mut n) } != 0 {
            return Err(erro());
        }
        Ok(n)
    }

    pub fn setsockopt(&self, nivel: u32, nome: u32, valor: &[u8]) -> Result<(), i64> {
        // SOL_NETLINK (grupos, ACKs estendidos...): aceito, sem eventos para entregar.
        if self.dominio == AF_NETLINK && nivel == 270 {
            return Ok(());
        }
        let inteiro = || {
            valor
                .get(..4)
                .map(|b| i32::from_le_bytes(b.try_into().expect("4 bytes")))
                .ok_or(-EINVAL)
        };
        match (nivel, nome) {
            // SO_RCVTIMEO e SO_SNDTIMEO: struct timeval.
            (1, 20 | 21) => {
                let v = valor.get(..16).ok_or(-EINVAL)?;
                let s = u64::from_le_bytes(v[..8].try_into().expect("8 bytes"));
                let us = u64::from_le_bytes(v[8..].try_into().expect("8 bytes"));
                let alvo = if nome == 20 {
                    &self.prazo_rx
                } else {
                    &self.prazo_tx
                };
                alvo.store(
                    s.saturating_mul(1_000_000).saturating_add(us),
                    Ordering::Relaxed,
                );
                return Ok(());
            }
            // SO_LINGER: dois ints no Linux, dois shorts no Windows.
            (1, 13) => {
                let v = valor.get(..8).ok_or(-EINVAL)?;
                let l = [v[0], v[1], v[4], v[5]];
                return match opcao_host(self.s, ws::SOL_SOCKET, ws::SO_LINGER, &l) {
                    0 => Ok(()),
                    e => Err(e),
                };
            }
            _ => {}
        }
        if so_guardada(nivel, nome) {
            trava(&self.guardadas).insert((nivel, nome), valor.to_vec());
            return Ok(());
        }
        let (n, o) = opcao(nivel, nome).ok_or(-ENOPROTOOPT)?;
        // O tamanho do Linux é um int; opções de multicast levam a struct inteira.
        let direto = matches!((nivel, nome), (0, 35 | 36 | 32));
        let v = if direto {
            valor.to_vec()
        } else if valor.len() >= 4 {
            inteiro()?.to_le_bytes().to_vec()
        } else {
            u32::from(*valor.first().ok_or(-EINVAL)?)
                .to_le_bytes()
                .to_vec()
        };
        match opcao_host(self.s, n, o, &v) {
            0 => Ok(()),
            e => Err(e),
        }
    }

    pub fn getsockopt(&self, nivel: u32, nome: u32) -> Result<Vec<u8>, i64> {
        let int = |v: u32| Ok(v.to_le_bytes().to_vec());
        match (nivel, nome) {
            (1, 3) => return int(self.tipo),
            (1, 4) => {
                if self.conexao.estado.load(Ordering::SeqCst) == 2 {
                    let e = self.conexao.erro.swap(0, Ordering::SeqCst);
                    if e != 0 {
                        self.conexao.estado.store(0, Ordering::SeqCst);
                        return int((-e) as u32);
                    }
                }
                return int((-self.erro_pendente()) as u32);
            }
            (1, 30) => return int(u32::from(self.escutando.load(Ordering::Relaxed))),
            (1, 38) => return int(self.protocolo),
            (1, 39) => return int(u32::from(self.dominio)),
            // SO_PEERCRED: pid, uid, gid. O convidado é sempre root.
            (1, 17) if self.dominio == AF_UNIX => {
                let mut v = self.pid_do_par().to_le_bytes().to_vec();
                v.extend(crate::cred::euid().to_le_bytes());
                v.extend(crate::cred::egid().to_le_bytes());
                return Ok(v);
            }
            (1, 20 | 21) => {
                let us = if nome == 20 {
                    &self.prazo_rx
                } else {
                    &self.prazo_tx
                }
                .load(Ordering::Relaxed);
                let mut v = (us / 1_000_000).to_le_bytes().to_vec();
                v.extend_from_slice(&(us % 1_000_000).to_le_bytes());
                return Ok(v);
            }
            _ => {}
        }
        if so_guardada(nivel, nome) {
            return Ok(trava(&self.guardadas)
                .get(&(nivel, nome))
                .cloned()
                .unwrap_or_else(|| vec![0; 4]));
        }
        let (n, o) = opcao(nivel, nome).ok_or(-ENOPROTOOPT)?;
        let mut v = [0u8; 16];
        let mut len = 16;
        // SAFETY: buffer de `len` bytes.
        if unsafe { ws::getsockopt(self.s, n, o, v.as_mut_ptr(), &mut len) } != 0 {
            return Err(erro());
        }
        let mut v = v[..len as usize].to_vec();
        // Opções booleanas do Windows vêm com um byte.
        v.resize(v.len().max(4), 0);
        Ok(v)
    }
}

/// Porta de um sockaddr_in do host.
fn porta_de(h: &[u8]) -> u16 {
    h.get(2..4).map_or(0, |p| u16::from_be_bytes([p[0], p[1]]))
}

/// Arquivo exclusivo que some quando o último handle fecha, mesmo se o processo morrer.
fn toma_posse(caminho: &std::path::Path) -> Result<std::fs::File, i64> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(caminho)
        .map_err(|_| -EADDRINUSE)
}

/// Opções do Linux sem efeito no Windows (reuso de porta, cork, prioridade...).
fn so_guardada(nivel: u32, nome: u32) -> bool {
    matches!(
        (nivel, nome),
        (1, 2 | 12 | 15 | 16 | 18 | 25 | 36) | (6, 3 | 9 | 12 | 18) | (0, 8 | 11) | (41, 49 | 67)
    )
}

/// (nível, opção) do Linux para o Winsock.
fn opcao(nivel: u32, nome: u32) -> Option<(i32, i32)> {
    let (n, o) = match (nivel, nome) {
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
