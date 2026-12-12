//! `SCM_RIGHTS`: descritores que vão dentro de um socket AF_UNIX. O AF_UNIX do Windows não leva
//! nada além dos bytes, então o que descreve cada descritor fica na memória comum, marcado com o
//! ponto do fluxo (ou o datagrama) a que pertence. Os handles são entregues a todos os processos
//! da árvore na hora do envio: quem envia pode fechar e sair, e quem receber fecha as sobras.

use super::socket::Socket;
use super::{Dev, Fd, RamNode, locks};
use crate::ram::{Cursor, common, common::Vector};
use crate::sys::errno::*;
use crate::tree;
use std::cell::RefCell;
use std::fs::File;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE};

/// Bit da chave de um datagrama (os 16 bits baixos são a porta de destino).
const DATAGRAM: u64 = 1 << 63;

/// Um par de pontas ligadas: contagem de bytes e quem tem cada ponta aberta.
#[repr(C)]
struct Channel {
    sent: [u64; 2],
    nread_total: [u64; 2],
    /// pids com a ponta aberta; 0 é uma ponta a caminho (accept ou `SCM_RIGHTS`).
    owners: [Vector; 2],
    /// Datagrama: a porta desta ponta.
    port: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Pending {
    /// Endereço do canal, ou `DATAGRAM | port`.
    key: u64,
    /// Ponta que vai receber.
    side: u64,
    /// Fluxo: posição do primeiro byte; datagrama: resumo do remetente e dos dados.
    mark: u64,
    /// Fluxo: posição logo depois do último byte do envio; datagrama: 0.
    end: u64,
    package: u64,
}

#[repr(C)]
struct Package {
    /// Os descritores, serializados.
    data: Vector,
    /// `(pid, k, handle)`: o handle `k` em cada processo.
    copies: Vector,
}

#[repr(C)]
struct Root {
    pending: Vector,
}

thread_local! {
    /// Pacote do `sendmsg` em andamento, à espera do primeiro byte que sair.
    static LEAVING: RefCell<u64> = const { RefCell::new(0) };
    /// Pacotes que as leituras desta chamada alcançaram.
    static ARRIVED: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

/// Pontas que este processo tem abertas: `(channel, side)`.
static ENDS: Mutex<Vec<(u64, usize)>> = Mutex::new(Vec::new());

fn root() -> &'static mut Root {
    let p = common::passage_root();
    // SAFETY: campo do cabeçalho; zero é "ainda não criado". Quem chama tem a trava.
    unsafe {
        if *p == 0 {
            *p = common::allocate(size_of::<Root>()).expect("memoria comum");
        }
        &mut *(*p as *mut Root)
    }
}

fn channel<'a>(c: u64) -> &'a mut Channel {
    // SAFETY: bloco de `new_channel`, vivo enquanto houver dono; acesso com a trava.
    unsafe { &mut *(c as *mut Channel) }
}

fn pending() -> &'static mut [Pending] {
    // SAFETY: o vetor é de `Pending`.
    unsafe { root().pending.slice::<Pending>() }
}

fn put(owners: &mut Vector, pid: u32) {
    owners.push(pid).expect("memoria comum");
}

fn remove(owners: &mut Vector, pid: u32) -> bool {
    // SAFETY: vetor de u32.
    let i = unsafe { owners.slice::<u32>() }
        .iter()
        .position(|&p| p == pid);
    i.inspect(|&i| owners.remove::<u32>(i)).is_some()
}

fn self_pid() -> u32 {
    std::process::id()
}

/// Canal novo, com este processo na ponta 0 e a ponta 1 a caminho.
pub fn new_channel() -> u64 {
    let _t = common::lock();
    let c = common::allocate(size_of::<Channel>()).expect("memoria comum");
    put(&mut channel(c).owners[0], self_pid());
    put(&mut channel(c).owners[1], 0);
    ENDS.lock().expect("pontas").push((c, 0));
    c
}

/// Uma ponta a mais a caminho (`SCM_RIGHTS`).
pub fn in_flight(c: u64, side: usize) {
    let _t = common::lock();
    put(&mut channel(c).owners[side], 0);
}

/// Há um pacote esperando o próximo envio?
pub fn attached() -> bool {
    LEAVING.with_borrow(|s| *s != 0)
}

/// Este processo passa a segurar uma ponta que estava a caminho.
pub fn assume(c: u64, side: usize) {
    let _t = common::lock();
    remove(&mut channel(c).owners[side], 0);
    put(&mut channel(c).owners[side], self_pid());
    ENDS.lock().expect("pontas").push((c, side));
}

/// Fecha a ponta deste processo; sem ninguém, o que ia para ela é descartado.
pub fn release(c: u64, side: usize) {
    let _t = common::lock();
    let mut ends = ENDS.lock().expect("pontas");
    let Some(i) = ends.iter().position(|&x| x == (c, side)) else {
        return;
    };
    ends.swap_remove(i);
    drop(ends);
    remove(&mut channel(c).owners[side], self_pid());
    clear(c);
}

fn clear(c: u64) {
    let k = channel(c);
    let port = k.port;
    for side in 0..2 {
        // Canal de porta só tem a ponta 0; o que chega à porta some quando ela fecha.
        if k.owners[side].len() == 0 && (port == 0 || side == 0) {
            discard_where(|p| {
                p.key == c && p.side == side as u64 || port != 0 && p.key == DATAGRAM | port
            });
        }
    }
    if k.owners[0].len() == 0 && k.owners[1].len() == 0 {
        k.owners[0].release::<u32>();
        k.owners[1].release::<u32>();
        common::release(c, size_of::<Channel>());
    }
}

/// Canal de um socket de datagrama que passou a ter porta.
pub fn port_channel(port: u16) -> u64 {
    let c = new_channel();
    let _t = common::lock();
    remove(&mut channel(c).owners[1], 0);
    channel(c).port = u64::from(port);
    c
}

/// Na saída do processo.
pub fn end() {
    let all = ENDS.lock().expect("pontas").clone();
    for (c, side) in all {
        release(c, side);
    }
}

/// No pai, logo depois do fork e ainda na trava.
pub fn to_child(child: u32) {
    let _t = common::lock();
    for &(c, side) in ENDS.lock().expect("pontas").iter() {
        put(&mut channel(c).owners[side], child);
    }
    for p in pending().iter() {
        // SAFETY: pacote pendente; o vetor é de (pid, k, handle).
        let pkt = unsafe { &mut *(p.package as *mut Package) };
        // O filho herdou os handles deste processo, com os mesmos valores.
        // SAFETY: idem.
        let my: Vec<(u32, u32, u64)> = unsafe { pkt.copies.slice::<(u32, u32, u64)>() }
            .iter()
            .filter(|c| c.0 == self_pid())
            .copied()
            .collect();
        for (_, k, h) in my {
            pkt.copies.push((child, k, h)).expect("memoria comum");
        }
    }
}

// ----------------------------------------------------------------------------------------------
// Handles

fn with_process(pid: u32, f: impl FnOnce(HANDLE)) {
    if pid == self_pid() {
        // SAFETY: pseudo-handle.
        return f(unsafe { GetCurrentProcess() });
    }
    // SAFETY: handle fechado abaixo.
    unsafe {
        let p = OpenProcess(PROCESS_DUP_HANDLE, 0, pid);
        if !p.is_null() {
            f(p);
            CloseHandle(p);
        }
    }
}

fn delivery(h: HANDLE, k: u32, copies: &mut Vector) {
    let mut pids = tree::pids();
    if !pids.contains(&self_pid()) {
        pids.push(self_pid());
    }
    for pid in pids {
        with_process(pid, |p| {
            let mut new: HANDLE = std::ptr::null_mut();
            // SAFETY: handles válidos; o destino recebe um handle herdável.
            let ok = unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    h,
                    p,
                    &mut new,
                    0,
                    1,
                    DUPLICATE_SAME_ACCESS,
                )
            };
            if ok != 0 {
                copies.push((pid, k, new as u64)).expect("memoria comum");
            }
        });
    }
}

fn close(pid: u32, h: u64) {
    with_process(pid, |p| {
        // SAFETY: handle entregue a `p` e fechado só aqui.
        unsafe {
            DuplicateHandle(
                p,
                h as usize as HANDLE,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
                0,
                DUPLICATE_CLOSE_SOURCE,
            )
        };
    });
}

// ----------------------------------------------------------------------------------------------
// Serialização

#[derive(Default)]
struct Output {
    b: Vec<u8>,
}

impl Output {
    fn n(&mut self, v: u64) {
        self.b.extend_from_slice(&v.to_le_bytes());
    }
    fn s(&mut self, v: &[u8]) {
        self.n(v.len() as u64);
        self.b.extend_from_slice(v);
    }
}

struct Input<'a> {
    b: &'a [u8],
}

impl Input<'_> {
    fn n(&mut self) -> u64 {
        let (v, r) = self.b.split_first_chunk::<8>().expect("pacote");
        self.b = r;
        u64::from_le_bytes(*v)
    }
    fn s(&mut self) -> Vec<u8> {
        let n = self.n() as usize;
        let (v, r) = self.b.split_at(n);
        self.b = r;
        v.to_vec()
    }
    fn text(&mut self) -> String {
        String::from_utf8_lossy(&self.s()).into_owned()
    }
}

const PIPE: u64 = 1;
const SOCKET: u64 = 2;
const SIGNALS: u64 = 3;
const OBJECT: u64 = 4;
const STDIN: u64 = 5;
const STDOUT: u64 = 6;
const STDERR: u64 = 7;
const FILE: u64 = 8;
const DIR: u64 = 9;
const RAM: u64 = 10;
const MEM: u64 = 11;
const DEV: u64 = 12;

const DEVS: [Dev; 4] = [Dev::Null, Dev::Zero, Dev::Full, Dev::Random];

fn write(e: &Fd, s: &mut Output, copies: &mut Vector, k: &mut u32) -> Result<(), i64> {
    let mut handle = |s: &mut Output, copies: &mut Vector, h: HANDLE| {
        delivery(h, *k, copies);
        s.n(u64::from(*k));
        *k += 1;
    };
    match e {
        Fd::Pipe {
            f,
            write,
            without_wait,
            ino,
        } => {
            s.n(PIPE);
            handle(s, copies, f.as_raw_handle());
            s.n(u64::from(*write));
            s.n(u64::from(without_wait.load(Relaxed)));
            s.n(*ino);
        }
        Fd::Socket(q) => {
            s.n(SOCKET);
            handle(s, copies, q.handle());
            s.s(&q.state());
        }
        Fd::Signals(m, n) => {
            s.n(SIGNALS);
            s.n(m.load(Relaxed));
            s.n(u64::from(n.load(Relaxed)));
        }
        Fd::Object(o) => {
            s.n(OBJECT);
            let (v, h) = o.export();
            for x in v {
                s.n(x);
            }
            if let Some(h) = h {
                handle(s, copies, h);
            }
        }
        Fd::Stdin => s.n(STDIN),
        Fd::Stdout => s.n(STDOUT),
        Fd::Stderr => s.n(STDERR),
        Fd::File {
            mark,
            f,
            name,
            append,
            readable,
            writable,
        } => {
            s.n(FILE);
            // O outro processo veria o arquivo sem o que o cache de volume não gravou.
            super::cache::turn_off_global("descritor enviado a outro processo");
            handle(s, copies, f.as_raw_handle());
            s.s(name.as_bytes());
            for b in [*append, *readable, *writable] {
                s.n(u64::from(b));
            }
            s.n(mark.id());
        }
        Fd::Dir {
            entries, pos, name, ..
        } => {
            s.n(DIR);
            s.s(name.as_bytes());
            s.n(*pos as u64);
            s.n(entries.len() as u64);
            for (name, kind) in entries {
                s.s(name.as_bytes());
                s.n(u64::from(*kind));
            }
        }
        Fd::Ram {
            node,
            pos,
            mark,
            readable,
            writable,
            append,
            name,
        } => {
            s.n(RAM);
            s.n(node.in_flight());
            s.n(pos.in_flight());
            s.n(mark.id());
            for b in [*readable, *writable, *append] {
                s.n(u64::from(b));
            }
            s.s(name.as_bytes());
        }
        Fd::Mem { data, pos, name } => {
            s.n(MEM);
            s.s(data);
            s.n(*pos as u64);
            s.s(name.as_bytes());
        }
        Fd::Dev { dev, name } => {
            s.n(DEV);
            let i = DEVS
                .iter()
                .position(|d| std::mem::discriminant(d) == std::mem::discriminant(dev));
            s.n(i.unwrap_or(0) as u64);
            s.s(name.as_bytes());
        }
        // Um epoll fala dos números de descritor de quem o criou.
        Fd::Epoll(_) => return Err(-EOPNOTSUPP),
    }
    Ok(())
}

fn read(e: &mut Input, h: &mut impl FnMut(u64) -> HANDLE) -> Fd {
    let yes = |v: u64| v != 0;
    // SAFETY: cada handle foi entregue a este processo e passa a ter este dono só.
    let file = |h: HANDLE| unsafe { File::from_raw_handle(h) };
    match e.n() {
        PIPE => {
            let f = Arc::new(file(h(e.n())));
            Fd::Pipe {
                f,
                write: yes(e.n()),
                without_wait: Arc::new(AtomicBool::new(yes(e.n()))),
                ino: e.n(),
            }
        }
        SOCKET => {
            let s = h(e.n());
            Fd::Socket(Arc::new(Socket::import(s as usize, &e.s())))
        }
        SIGNALS => Fd::Signals(
            Arc::new(AtomicU64::new(e.n())),
            Arc::new(AtomicBool::new(yes(e.n()))),
        ),
        OBJECT => {
            let v = [e.n(), e.n(), e.n()];
            let p = (v[0] == super::objects::PROCESS).then(|| h(e.n()));
            Fd::Object(super::Object::import(v, p))
        }
        STDIN => Fd::Stdin,
        STDOUT => Fd::Stdout,
        STDERR => Fd::Stderr,
        FILE => {
            let f = file(h(e.n()));
            let name = e.text();
            let (append, readable, writable) = (yes(e.n()), yes(e.n()), yes(e.n()));
            let mark = locks::Mark::disk(&f);
            mark.define_id(e.n());
            Fd::File {
                mark,
                f,
                name,
                append,
                readable,
                writable,
            }
        }
        DIR => {
            let name = e.text();
            let pos = e.n() as usize;
            let entries = (0..e.n()).map(|_| (e.text(), e.n() as u8)).collect();
            Fd::Dir {
                mark: locks::Mark::name(&name),
                entries,
                pos,
                name,
            }
        }
        RAM => {
            let node = RamNode::receive(e.n());
            let pos = Cursor::receive(e.n());
            let mark = locks::Mark::ram(node.meta.ino);
            mark.define_id(e.n());
            Fd::Ram {
                node,
                pos,
                mark,
                readable: yes(e.n()),
                writable: yes(e.n()),
                append: yes(e.n()),
                name: e.text(),
            }
        }
        MEM => Fd::Mem {
            data: e.s(),
            pos: e.n() as usize,
            name: e.text(),
        },
        _ => Fd::Dev {
            dev: DEVS[e.n() as usize % DEVS.len()],
            name: e.text(),
        },
    }
}

// ----------------------------------------------------------------------------------------------
// Pacotes

/// Monta o pacote com os descritores de `fds`.
pub(super) fn pack(fds: &[&Fd]) -> Result<u64, i64> {
    let _t = common::lock();
    let block = common::allocate(size_of::<Package>()).ok_or(-ENOMEM)?;
    // SAFETY: bloco novo e zerado.
    let pkt = unsafe { &mut *(block as *mut Package) };
    let mut s = Output::default();
    let mut k = 0;
    s.n(fds.len() as u64);
    for e in fds {
        let before = s.b.len();
        if let Err(r) = write(e, &mut s, &mut pkt.copies, &mut k) {
            s.b.truncate(before);
            s.b[..8].copy_from_slice(&0u64.to_le_bytes());
            // SAFETY: vetor de bytes.
            for &b in &s.b {
                pkt.data.push(b);
            }
            discard(block);
            return Err(r);
        }
    }
    for &b in &s.b {
        pkt.data.push(b).ok_or(-ENOMEM)?;
    }
    Ok(block)
}

/// Os descritores do pacote, agora deste processo.
fn open(block: u64) -> Vec<Fd> {
    let _t = common::lock();
    // SAFETY: pacote que saiu da lista de pendentes; só esta chamada o tem.
    let pkt = unsafe { &mut *(block as *mut Package) };
    // SAFETY: vetor de bytes e vetor de (pid, k, handle).
    let (data, copies) = unsafe {
        (
            pkt.data.slice::<u8>().to_vec(),
            pkt.copies.slice::<(u32, u32, u64)>().to_vec(),
        )
    };
    let mut my = |k: u64| {
        copies
            .iter()
            .find(|c| c.0 == self_pid() && u64::from(c.1) == k)
            .map_or(std::ptr::null_mut(), |c| c.2 as usize as HANDLE)
    };
    let mut e = Input { b: &data };
    let fds = (0..e.n()).map(|_| read(&mut e, &mut my)).collect();
    for &(pid, _, h) in &copies {
        if pid != self_pid() {
            close(pid, h);
        }
    }
    pkt.data.release::<u8>();
    pkt.copies.release::<(u32, u32, u64)>();
    common::release(block, size_of::<Package>());
    fds
}

/// Joga fora um pacote que ninguém vai receber: recebe e fecha.
pub fn discard(block: u64) {
    drop(open(block));
}

fn discard_where(f: impl Fn(&Pending) -> bool) {
    let mut i = pending().len();
    while i > 0 {
        // Descartar um socket pode descartar outros pacotes: o vetor encolhe.
        i = (i - 1).min(pending().len().saturating_sub(1));
        match pending().get(i).copied() {
            Some(p) if f(&p) => {
                root().pending.remove::<Pending>(i);
                discard(p.package);
            }
            _ => {}
        }
    }
}

// ----------------------------------------------------------------------------------------------
// Envio e recebimento

/// O próximo envio desta thread leva o pacote `block`.
pub fn attach(block: u64) {
    LEAVING.with_borrow_mut(|s| *s = block);
}

/// Depois do envio: um pacote que não saiu é descartado.
pub fn leftover() {
    let b = LEAVING.take();
    if b != 0 {
        discard(b);
    }
}

fn register(key: u64, side: u64, mark: u64, end: u64) {
    let b = LEAVING.take();
    if b != 0 {
        root()
            .pending
            .push(Pending {
                key,
                side,
                mark,
                end,
                package: b,
            })
            .expect("memoria comum");
    }
}

/// Envio num fluxo: `send_to` roda na trava, para a posição e o pacote casarem.
pub fn send(c: u64, side: usize, send_to: impl FnOnce() -> isize) -> isize {
    let _t = common::lock();
    let r = send_to();
    if r > 0 {
        let para = 1 - side;
        let ini = channel(c).sent[para];
        register(c, para as u64, ini, ini + r as u64);
        channel(c).sent[para] += r as u64;
    }
    r
}

/// Leitura num fluxo: não passa do começo do próximo pacote.
pub fn receive(
    c: u64,
    side: usize,
    len: usize,
    peeking: bool,
    read: impl FnOnce(usize) -> isize,
) -> isize {
    let _t = common::lock();
    let my = |p: &Pending| p.key == c && p.side == side as u64;
    let nread_total = channel(c).nread_total[side];
    // A leitura não junta bytes de envios com descritores aos de outros envios.
    let ceiling = pending()
        .iter()
        .filter(|p| my(p) && p.end > nread_total)
        .map(|p| if p.mark > nread_total { p.mark } else { p.end } - nread_total)
        .min()
        .map_or(len, |t| len.min(t as usize));
    let r = read(ceiling);
    if r > 0 && !peeking {
        let now = nread_total + r as u64;
        channel(c).nread_total[side] = now;
        let mut i = 0;
        while i < pending().len() {
            let p = pending()[i];
            if my(&p) && p.mark < now {
                root().pending.remove::<Pending>(i);
                ARRIVED.with_borrow_mut(|v| v.push(p.package));
            } else {
                i += 1;
            }
        }
    }
    r
}

fn summary(port: u16, data: &[u8]) -> u64 {
    // FNV-1a.
    port.to_le_bytes()
        .iter()
        .chain(data)
        .fold(0xcbf2_9ce4_8422_2325, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        })
}

/// Datagrama da porta `from` para a porta `para`.
pub fn send_datagram(from: u16, para: u16, data: &[u8], send_to: impl FnOnce() -> isize) -> isize {
    let _t = common::lock();
    let mark = summary(from, data);
    // Antes de sair: o outro lado pode ler logo em seguida.
    let key = DATAGRAM | u64::from(para);
    register(key, 0, mark, 0);
    let r = send_to();
    if r < 0 {
        discard_where(|p| p.key == key && p.mark == mark);
    }
    r
}

/// Um datagrama chegou a `port`, vindo de `from`.
pub fn arrived_datagram(port: u16, from: u16, data: &[u8]) {
    let _t = common::lock();
    if root().pending.len() == 0 {
        return;
    }
    let (key, mark) = (DATAGRAM | u64::from(port), summary(from, data));
    if let Some(i) = pending()
        .iter()
        .position(|p| p.key == key && p.mark == mark)
    {
        let p = pending()[i];
        root().pending.remove::<Pending>(i);
        ARRIVED.with_borrow_mut(|v| v.push(p.package));
    }
}

/// Há descritores alcançados pela leitura em andamento?
pub fn reached() -> bool {
    ARRIVED.with_borrow(|v| !v.is_empty())
}

/// Os descritores alcançados pelas leituras desta thread.
pub(super) fn collect() -> Vec<Fd> {
    ARRIVED.take().into_iter().flat_map(open).collect()
}
