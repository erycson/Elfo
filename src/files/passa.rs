//! `SCM_RIGHTS`: descritores que vão dentro de um socket AF_UNIX. O AF_UNIX do Windows não leva
//! nada além dos bytes, então o que descreve cada descritor fica na memória comum, marcado com o
//! ponto do fluxo (ou o datagrama) a que pertence. Os handles são entregues a todos os processos
//! da árvore na hora do envio: quem envia pode fechar e sair, e quem receber fecha as sobras.

use super::soquete::Soquete;
use super::{Dev, Fd, RamNode, travas};
use crate::arvore;
use crate::ram::{Cursor, comum, comum::Vetor};
use crate::sys::errno::*;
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
const DATAGRAMA: u64 = 1 << 63;

/// Um par de pontas ligadas: contagem de bytes e quem tem cada ponta aberta.
#[repr(C)]
struct Canal {
    mandados: [u64; 2],
    lidos: [u64; 2],
    /// pids com a ponta aberta; 0 é uma ponta a caminho (accept ou `SCM_RIGHTS`).
    donos: [Vetor; 2],
    /// Datagrama: a porta desta ponta.
    porta: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Pendente {
    /// Endereço do canal, ou `DATAGRAMA | porta`.
    chave: u64,
    /// Ponta que vai receber.
    lado: u64,
    /// Fluxo: posição do primeiro byte; datagrama: resumo do remetente e dos dados.
    marca: u64,
    /// Fluxo: posição logo depois do último byte do envio; datagrama: 0.
    fim: u64,
    pacote: u64,
}

#[repr(C)]
struct Pacote {
    /// Os descritores, serializados.
    dados: Vetor,
    /// `(pid, k, handle)`: o handle `k` em cada processo.
    copias: Vetor,
}

#[repr(C)]
struct Raiz {
    pendentes: Vetor,
}

thread_local! {
    /// Pacote do `sendmsg` em andamento, à espera do primeiro byte que sair.
    static SAINDO: RefCell<u64> = const { RefCell::new(0) };
    /// Pacotes que as leituras desta chamada alcançaram.
    static CHEGOU: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

/// Pontas que este processo tem abertas: `(canal, lado)`.
static PONTAS: Mutex<Vec<(u64, usize)>> = Mutex::new(Vec::new());

fn raiz() -> &'static mut Raiz {
    let p = comum::raiz_da_passagem();
    // SAFETY: campo do cabeçalho; zero é "ainda não criado". Quem chama tem a trava.
    unsafe {
        if *p == 0 {
            *p = comum::aloca(size_of::<Raiz>()).expect("memoria comum");
        }
        &mut *(*p as *mut Raiz)
    }
}

fn canal<'a>(c: u64) -> &'a mut Canal {
    // SAFETY: bloco de `novo_canal`, vivo enquanto houver dono; acesso com a trava.
    unsafe { &mut *(c as *mut Canal) }
}

fn pendentes() -> &'static mut [Pendente] {
    // SAFETY: o vetor é de `Pendente`.
    unsafe { raiz().pendentes.fatia::<Pendente>() }
}

fn poe(donos: &mut Vetor, pid: u32) {
    donos.empurra(pid).expect("memoria comum");
}

fn tira(donos: &mut Vetor, pid: u32) -> bool {
    // SAFETY: vetor de u32.
    let i = unsafe { donos.fatia::<u32>() }
        .iter()
        .position(|&p| p == pid);
    i.inspect(|&i| donos.remove::<u32>(i)).is_some()
}

fn eu() -> u32 {
    std::process::id()
}

/// Canal novo, com este processo na ponta 0 e a ponta 1 a caminho.
pub fn novo_canal() -> u64 {
    let _t = comum::trava();
    let c = comum::aloca(size_of::<Canal>()).expect("memoria comum");
    poe(&mut canal(c).donos[0], eu());
    poe(&mut canal(c).donos[1], 0);
    PONTAS.lock().expect("pontas").push((c, 0));
    c
}

/// Uma ponta a mais a caminho (`SCM_RIGHTS`).
pub fn em_voo(c: u64, lado: usize) {
    let _t = comum::trava();
    poe(&mut canal(c).donos[lado], 0);
}

/// Há um pacote esperando o próximo envio?
pub fn anexado() -> bool {
    SAINDO.with_borrow(|s| *s != 0)
}

/// Este processo passa a segurar uma ponta que estava a caminho.
pub fn assume(c: u64, lado: usize) {
    let _t = comum::trava();
    tira(&mut canal(c).donos[lado], 0);
    poe(&mut canal(c).donos[lado], eu());
    PONTAS.lock().expect("pontas").push((c, lado));
}

/// Fecha a ponta deste processo; sem ninguém, o que ia para ela é descartado.
pub fn larga(c: u64, lado: usize) {
    let _t = comum::trava();
    let mut pontas = PONTAS.lock().expect("pontas");
    let Some(i) = pontas.iter().position(|&x| x == (c, lado)) else {
        return;
    };
    pontas.swap_remove(i);
    drop(pontas);
    tira(&mut canal(c).donos[lado], eu());
    limpa(c);
}

fn limpa(c: u64) {
    let k = canal(c);
    let porta = k.porta;
    for lado in 0..2 {
        // Canal de porta só tem a ponta 0; o que chega à porta some quando ela fecha.
        if k.donos[lado].len() == 0 && (porta == 0 || lado == 0) {
            descarta_onde(|p| {
                p.chave == c && p.lado == lado as u64 || porta != 0 && p.chave == DATAGRAMA | porta
            });
        }
    }
    if k.donos[0].len() == 0 && k.donos[1].len() == 0 {
        k.donos[0].solta::<u32>();
        k.donos[1].solta::<u32>();
        comum::solta(c, size_of::<Canal>());
    }
}

/// Canal de um socket de datagrama que passou a ter porta.
pub fn canal_de_porta(porta: u16) -> u64 {
    let c = novo_canal();
    let _t = comum::trava();
    tira(&mut canal(c).donos[1], 0);
    canal(c).porta = u64::from(porta);
    c
}

/// Na saída do processo.
pub fn encerra() {
    let todas = PONTAS.lock().expect("pontas").clone();
    for (c, lado) in todas {
        larga(c, lado);
    }
}

/// No pai, logo depois do fork e ainda na trava.
pub fn pro_filho(filho: u32) {
    let _t = comum::trava();
    for &(c, lado) in PONTAS.lock().expect("pontas").iter() {
        poe(&mut canal(c).donos[lado], filho);
    }
    for p in pendentes().iter() {
        // SAFETY: pacote pendente; o vetor é de (pid, k, handle).
        let pac = unsafe { &mut *(p.pacote as *mut Pacote) };
        // O filho herdou os handles deste processo, com os mesmos valores.
        // SAFETY: idem.
        let meus: Vec<(u32, u32, u64)> = unsafe { pac.copias.fatia::<(u32, u32, u64)>() }
            .iter()
            .filter(|c| c.0 == eu())
            .copied()
            .collect();
        for (_, k, h) in meus {
            pac.copias.empurra((filho, k, h)).expect("memoria comum");
        }
    }
}

// ----------------------------------------------------------------------------------------------
// Handles

fn com_processo(pid: u32, f: impl FnOnce(HANDLE)) {
    if pid == eu() {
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

fn entrega(h: HANDLE, k: u32, copias: &mut Vetor) {
    let mut pids = arvore::pids();
    if !pids.contains(&eu()) {
        pids.push(eu());
    }
    for pid in pids {
        com_processo(pid, |p| {
            let mut novo: HANDLE = std::ptr::null_mut();
            // SAFETY: handles válidos; o destino recebe um handle herdável.
            let ok = unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    h,
                    p,
                    &mut novo,
                    0,
                    1,
                    DUPLICATE_SAME_ACCESS,
                )
            };
            if ok != 0 {
                copias
                    .empurra((pid, k, novo as u64))
                    .expect("memoria comum");
            }
        });
    }
}

fn fecha(pid: u32, h: u64) {
    com_processo(pid, |p| {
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
struct Saida {
    b: Vec<u8>,
}

impl Saida {
    fn n(&mut self, v: u64) {
        self.b.extend_from_slice(&v.to_le_bytes());
    }
    fn s(&mut self, v: &[u8]) {
        self.n(v.len() as u64);
        self.b.extend_from_slice(v);
    }
}

struct Entrada<'a> {
    b: &'a [u8],
}

impl Entrada<'_> {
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
    fn texto(&mut self) -> String {
        String::from_utf8_lossy(&self.s()).into_owned()
    }
}

const PIPE: u64 = 1;
const SOQUETE: u64 = 2;
const SINAIS: u64 = 3;
const OBJETO: u64 = 4;
const STDIN: u64 = 5;
const STDOUT: u64 = 6;
const STDERR: u64 = 7;
const ARQUIVO: u64 = 8;
const DIR: u64 = 9;
const RAM: u64 = 10;
const MEM: u64 = 11;
const DEV: u64 = 12;

const DEVS: [Dev; 4] = [Dev::Null, Dev::Zero, Dev::Full, Dev::Random];

fn grava(e: &Fd, s: &mut Saida, copias: &mut Vetor, k: &mut u32) -> Result<(), i64> {
    let mut handle = |s: &mut Saida, copias: &mut Vetor, h: HANDLE| {
        entrega(h, *k, copias);
        s.n(u64::from(*k));
        *k += 1;
    };
    match e {
        Fd::Pipe {
            f,
            escrita,
            sem_espera,
            ino,
        } => {
            s.n(PIPE);
            handle(s, copias, f.as_raw_handle());
            s.n(u64::from(*escrita));
            s.n(u64::from(sem_espera.load(Relaxed)));
            s.n(*ino);
        }
        Fd::Soquete(q) => {
            s.n(SOQUETE);
            handle(s, copias, q.handle());
            s.s(&q.estado());
        }
        Fd::Sinais(m, n) => {
            s.n(SINAIS);
            s.n(m.load(Relaxed));
            s.n(u64::from(n.load(Relaxed)));
        }
        Fd::Objeto(o) => {
            s.n(OBJETO);
            let (v, h) = o.exporta();
            for x in v {
                s.n(x);
            }
            if let Some(h) = h {
                handle(s, copias, h);
            }
        }
        Fd::Stdin => s.n(STDIN),
        Fd::Stdout => s.n(STDOUT),
        Fd::Stderr => s.n(STDERR),
        Fd::File {
            marca,
            f,
            name,
            append,
            readable,
            writable,
        } => {
            s.n(ARQUIVO);
            // O outro processo veria o arquivo sem o que o cache de volume não gravou.
            super::cache::desliga_global("descritor enviado a outro processo");
            handle(s, copias, f.as_raw_handle());
            s.s(name.as_bytes());
            for b in [*append, *readable, *writable] {
                s.n(u64::from(b));
            }
            s.n(marca.id());
        }
        Fd::Dir {
            entries, pos, name, ..
        } => {
            s.n(DIR);
            s.s(name.as_bytes());
            s.n(*pos as u64);
            s.n(entries.len() as u64);
            for (nome, tipo) in entries {
                s.s(nome.as_bytes());
                s.n(u64::from(*tipo));
            }
        }
        Fd::Ram {
            node,
            pos,
            marca,
            readable,
            writable,
            append,
            name,
        } => {
            s.n(RAM);
            s.n(node.em_voo());
            s.n(pos.em_voo());
            s.n(marca.id());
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

fn le(e: &mut Entrada, h: &mut impl FnMut(u64) -> HANDLE) -> Fd {
    let sim = |v: u64| v != 0;
    // SAFETY: cada handle foi entregue a este processo e passa a ter este dono só.
    let arquivo = |h: HANDLE| unsafe { File::from_raw_handle(h) };
    match e.n() {
        PIPE => {
            let f = Arc::new(arquivo(h(e.n())));
            Fd::Pipe {
                f,
                escrita: sim(e.n()),
                sem_espera: Arc::new(AtomicBool::new(sim(e.n()))),
                ino: e.n(),
            }
        }
        SOQUETE => {
            let s = h(e.n());
            Fd::Soquete(Arc::new(Soquete::importa(s as usize, &e.s())))
        }
        SINAIS => Fd::Sinais(
            Arc::new(AtomicU64::new(e.n())),
            Arc::new(AtomicBool::new(sim(e.n()))),
        ),
        OBJETO => {
            let v = [e.n(), e.n(), e.n()];
            let p = (v[0] == super::objetos::PROCESSO).then(|| h(e.n()));
            Fd::Objeto(super::Objeto::importa(v, p))
        }
        STDIN => Fd::Stdin,
        STDOUT => Fd::Stdout,
        STDERR => Fd::Stderr,
        ARQUIVO => {
            let f = arquivo(h(e.n()));
            let name = e.texto();
            let (append, readable, writable) = (sim(e.n()), sim(e.n()), sim(e.n()));
            let marca = travas::Marca::disco(&f);
            marca.define_id(e.n());
            Fd::File {
                marca,
                f,
                name,
                append,
                readable,
                writable,
            }
        }
        DIR => {
            let name = e.texto();
            let pos = e.n() as usize;
            let entries = (0..e.n()).map(|_| (e.texto(), e.n() as u8)).collect();
            Fd::Dir {
                marca: travas::Marca::nome(&name),
                entries,
                pos,
                name,
            }
        }
        RAM => {
            let node = RamNode::recebe(e.n());
            let pos = Cursor::recebe(e.n());
            let marca = travas::Marca::ram(node.meta.ino);
            marca.define_id(e.n());
            Fd::Ram {
                node,
                pos,
                marca,
                readable: sim(e.n()),
                writable: sim(e.n()),
                append: sim(e.n()),
                name: e.texto(),
            }
        }
        MEM => Fd::Mem {
            data: e.s(),
            pos: e.n() as usize,
            name: e.texto(),
        },
        _ => Fd::Dev {
            dev: DEVS[e.n() as usize % DEVS.len()],
            name: e.texto(),
        },
    }
}

// ----------------------------------------------------------------------------------------------
// Pacotes

/// Monta o pacote com os descritores de `fds`.
pub(super) fn empacota(fds: &[&Fd]) -> Result<u64, i64> {
    let _t = comum::trava();
    let bloco = comum::aloca(size_of::<Pacote>()).ok_or(-ENOMEM)?;
    // SAFETY: bloco novo e zerado.
    let pac = unsafe { &mut *(bloco as *mut Pacote) };
    let mut s = Saida::default();
    let mut k = 0;
    s.n(fds.len() as u64);
    for e in fds {
        let antes = s.b.len();
        if let Err(r) = grava(e, &mut s, &mut pac.copias, &mut k) {
            s.b.truncate(antes);
            s.b[..8].copy_from_slice(&0u64.to_le_bytes());
            // SAFETY: vetor de bytes.
            for &b in &s.b {
                pac.dados.empurra(b);
            }
            descarta(bloco);
            return Err(r);
        }
    }
    for &b in &s.b {
        pac.dados.empurra(b).ok_or(-ENOMEM)?;
    }
    Ok(bloco)
}

/// Os descritores do pacote, agora deste processo.
fn abre(bloco: u64) -> Vec<Fd> {
    let _t = comum::trava();
    // SAFETY: pacote que saiu da lista de pendentes; só esta chamada o tem.
    let pac = unsafe { &mut *(bloco as *mut Pacote) };
    // SAFETY: vetor de bytes e vetor de (pid, k, handle).
    let (dados, copias) = unsafe {
        (
            pac.dados.fatia::<u8>().to_vec(),
            pac.copias.fatia::<(u32, u32, u64)>().to_vec(),
        )
    };
    let mut meu = |k: u64| {
        copias
            .iter()
            .find(|c| c.0 == eu() && u64::from(c.1) == k)
            .map_or(std::ptr::null_mut(), |c| c.2 as usize as HANDLE)
    };
    let mut e = Entrada { b: &dados };
    let fds = (0..e.n()).map(|_| le(&mut e, &mut meu)).collect();
    for &(pid, _, h) in &copias {
        if pid != eu() {
            fecha(pid, h);
        }
    }
    pac.dados.solta::<u8>();
    pac.copias.solta::<(u32, u32, u64)>();
    comum::solta(bloco, size_of::<Pacote>());
    fds
}

/// Joga fora um pacote que ninguém vai receber: recebe e fecha.
pub fn descarta(bloco: u64) {
    drop(abre(bloco));
}

fn descarta_onde(f: impl Fn(&Pendente) -> bool) {
    let mut i = pendentes().len();
    while i > 0 {
        // Descartar um socket pode descartar outros pacotes: o vetor encolhe.
        i = (i - 1).min(pendentes().len().saturating_sub(1));
        match pendentes().get(i).copied() {
            Some(p) if f(&p) => {
                raiz().pendentes.remove::<Pendente>(i);
                descarta(p.pacote);
            }
            _ => {}
        }
    }
}

// ----------------------------------------------------------------------------------------------
// Envio e recebimento

/// O próximo envio desta thread leva o pacote `bloco`.
pub fn anexa(bloco: u64) {
    SAINDO.with_borrow_mut(|s| *s = bloco);
}

/// Depois do envio: um pacote que não saiu é descartado.
pub fn sobra() {
    let b = SAINDO.take();
    if b != 0 {
        descarta(b);
    }
}

fn registra(chave: u64, lado: u64, marca: u64, fim: u64) {
    let b = SAINDO.take();
    if b != 0 {
        raiz()
            .pendentes
            .empurra(Pendente {
                chave,
                lado,
                marca,
                fim,
                pacote: b,
            })
            .expect("memoria comum");
    }
}

/// Envio num fluxo: `manda` roda na trava, para a posição e o pacote casarem.
pub fn envia(c: u64, lado: usize, manda: impl FnOnce() -> isize) -> isize {
    let _t = comum::trava();
    let r = manda();
    if r > 0 {
        let para = 1 - lado;
        let ini = canal(c).mandados[para];
        registra(c, para as u64, ini, ini + r as u64);
        canal(c).mandados[para] += r as u64;
    }
    r
}

/// Leitura num fluxo: não passa do começo do próximo pacote.
pub fn recebe(
    c: u64,
    lado: usize,
    len: usize,
    espiando: bool,
    le: impl FnOnce(usize) -> isize,
) -> isize {
    let _t = comum::trava();
    let meu = |p: &Pendente| p.chave == c && p.lado == lado as u64;
    let lidos = canal(c).lidos[lado];
    // A leitura não junta bytes de envios com descritores aos de outros envios.
    let teto = pendentes()
        .iter()
        .filter(|p| meu(p) && p.fim > lidos)
        .map(|p| if p.marca > lidos { p.marca } else { p.fim } - lidos)
        .min()
        .map_or(len, |t| len.min(t as usize));
    let r = le(teto);
    if r > 0 && !espiando {
        let agora = lidos + r as u64;
        canal(c).lidos[lado] = agora;
        let mut i = 0;
        while i < pendentes().len() {
            let p = pendentes()[i];
            if meu(&p) && p.marca < agora {
                raiz().pendentes.remove::<Pendente>(i);
                CHEGOU.with_borrow_mut(|v| v.push(p.pacote));
            } else {
                i += 1;
            }
        }
    }
    r
}

fn resumo(porta: u16, dados: &[u8]) -> u64 {
    // FNV-1a.
    porta
        .to_le_bytes()
        .iter()
        .chain(dados)
        .fold(0xcbf2_9ce4_8422_2325, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        })
}

/// Datagrama da porta `de` para a porta `para`.
pub fn envia_datagrama(de: u16, para: u16, dados: &[u8], manda: impl FnOnce() -> isize) -> isize {
    let _t = comum::trava();
    let marca = resumo(de, dados);
    // Antes de sair: o outro lado pode ler logo em seguida.
    let chave = DATAGRAMA | u64::from(para);
    registra(chave, 0, marca, 0);
    let r = manda();
    if r < 0 {
        descarta_onde(|p| p.chave == chave && p.marca == marca);
    }
    r
}

/// Um datagrama chegou a `porta`, vindo de `de`.
pub fn chegou_datagrama(porta: u16, de: u16, dados: &[u8]) {
    let _t = comum::trava();
    if raiz().pendentes.len() == 0 {
        return;
    }
    let (chave, marca) = (DATAGRAMA | u64::from(porta), resumo(de, dados));
    if let Some(i) = pendentes()
        .iter()
        .position(|p| p.chave == chave && p.marca == marca)
    {
        let p = pendentes()[i];
        raiz().pendentes.remove::<Pendente>(i);
        CHEGOU.with_borrow_mut(|v| v.push(p.pacote));
    }
}

/// Há descritores alcançados pela leitura em andamento?
pub fn alcancou() -> bool {
    CHEGOU.with_borrow(|v| !v.is_empty())
}

/// Os descritores alcançados pelas leituras desta thread.
pub(super) fn colhe() -> Vec<Fd> {
    CHEGOU.take().into_iter().flat_map(abre).collect()
}
