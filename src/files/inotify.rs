//! inotify: quem muda arquivos neste loader (qualquer processo da árvore) avisa aqui, e o aviso
//! vai para a fila de cada instância que vigia o caminho. As vigias e as filas ficam na memória
//! comum, então valem entre processos. Um processo só paga por isso depois de o primeiro
//! `inotify_init` da árvore.

use crate::arvore;
use crate::ram::comum;
use crate::sys::errno::*;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

pub const IN_ACCESS: u32 = 0x1;
pub const IN_MODIFY: u32 = 0x2;
pub const IN_ATTRIB: u32 = 0x4;
pub const IN_CLOSE_WRITE: u32 = 0x8;
pub const IN_CLOSE_NOWRITE: u32 = 0x10;
pub const IN_OPEN: u32 = 0x20;
pub const IN_MOVED_FROM: u32 = 0x40;
pub const IN_MOVED_TO: u32 = 0x80;
pub const IN_CREATE: u32 = 0x100;
pub const IN_DELETE: u32 = 0x200;
pub const IN_DELETE_SELF: u32 = 0x400;
pub const IN_MOVE_SELF: u32 = 0x800;
const IN_Q_OVERFLOW: u32 = 0x4000;
const IN_IGNORED: u32 = 0x8000;
pub const IN_ONLYDIR: u32 = 0x0100_0000;
pub const IN_DONT_FOLLOW: u32 = 0x0200_0000;
const IN_MASK_ADD: u32 = 0x2000_0000;
pub const IN_ISDIR: u32 = 0x4000_0000;
const IN_ONESHOT: u32 = 0x8000_0000;
/// Os bits que escolhem eventos (o resto são opções).
const EVENTOS: u32 = 0xfff;
/// Eventos que também valem para o próprio objeto vigiado.
const PROPRIOS: u32 =
    IN_ACCESS | IN_MODIFY | IN_ATTRIB | IN_CLOSE_WRITE | IN_CLOSE_NOWRITE | IN_OPEN;

const FILA: usize = 65536;
const DONOS: usize = 32;
const CAMINHO: usize = 510;
const CABECA: usize = 16;

#[repr(C)]
struct Fila {
    escrito: u64,
    lido: u64,
    /// Início e tamanho do último evento ainda não lido (para juntar repetidos).
    ultimo: u64,
    ultimo_len: u64,
    proximo_wd: i32,
    transbordou: u32,
    /// (pid + 1, quantos descritores); o pid 0 guarda os a caminho por `SCM_RIGHTS`.
    donos: [(u64, u32); DONOS],
    dados: [u8; FILA],
}

#[derive(Clone, Copy)]
#[repr(C)]
struct Vigia {
    fila: u64,
    wd: i32,
    mask: u32,
    n: u16,
    caminho: [u8; CAMINHO],
}

impl Vigia {
    fn caminho(&self) -> &[u8] {
        &self.caminho[..self.n as usize]
    }
}

fn eu() -> u32 {
    std::process::id()
}

fn raiz() -> *mut u64 {
    comum::raiz_dos_vigias()
}

/// Há alguma instância na árvore? Leitura sem a trava: só decide se vale olhar.
pub fn ativo() -> bool {
    // SAFETY: campo do cabeçalho, lido de relance.
    unsafe { raiz().read_volatile() != 0 }
}

fn vigias() -> &'static mut comum::Vetor {
    let p = raiz();
    // SAFETY: campo do cabeçalho; zero é "ainda não criado". Com a trava tomada.
    unsafe {
        if *p == 0 {
            *p = comum::aloca(size_of::<comum::Vetor>()).expect("memoria comum");
        }
        &mut *(*p as *mut comum::Vetor)
    }
}

fn lista() -> &'static mut [Vigia] {
    // SAFETY: o vetor é de `Vigia`. Com a trava tomada.
    unsafe { vigias().fatia::<Vigia>() }
}

fn fila<'a>(f: u64) -> &'a mut Fila {
    // SAFETY: a fila vive enquanto algum descritor a segura; com a trava tomada.
    unsafe { &mut *(f as *mut Fila) }
}

fn vivo(chave: u64) -> bool {
    let pid = (chave - 1) as u32;
    pid == 0 || pid == eu() || arvore::pids().contains(&pid)
}

fn conta(f: &mut Fila, pid: u32, mais: bool) {
    let chave = u64::from(pid) + 1;
    let i = f
        .donos
        .iter()
        .position(|d| d.0 == chave)
        .or_else(|| f.donos.iter().position(|d| d.0 == 0));
    let Some(i) = i else { return };
    let d = &mut f.donos[i];
    d.0 = chave;
    d.1 = if mais { d.1 + 1 } else { d.1.saturating_sub(1) };
    if d.1 == 0 {
        d.0 = 0;
    }
}

fn tem_donos(f: &Fila) -> bool {
    f.donos.iter().any(|d| d.0 != 0 && d.1 > 0 && vivo(d.0))
}

/// As instâncias que este processo tem abertas, uma por descritor.
static LOCAIS: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// No pai, logo depois do fork e ainda na trava: o filho herda os descritores.
pub fn pro_filho(filho: u32) {
    if !ativo() {
        return;
    }
    let _t = comum::trava();
    let locais = LOCAIS.lock().expect("inotify locais").clone();
    for &f in &locais {
        let q = fila(f);
        for d in q.donos.iter_mut().filter(|d| d.0 == u64::from(filho) + 1) {
            d.0 = 0;
        }
    }
    for &f in &locais {
        conta(fila(f), filho, true);
    }
}

/// Uma instância (`inotify_init`) vista por este processo.
pub struct Inotify {
    f: u64,
}

impl Inotify {
    pub fn novo() -> Result<Inotify, i64> {
        let _t = comum::trava();
        let f = comum::aloca(size_of::<Fila>()).ok_or(-ENOMEM)?;
        let q = fila(f);
        q.proximo_wd = 1;
        conta(q, eu(), true);
        vigias();
        LOCAIS.lock().expect("inotify locais").push(f);
        Ok(Inotify { f })
    }

    /// Para `SCM_RIGHTS`: o descritor fica a caminho (pid 0) até alguém recebê-lo.
    pub fn em_voo(&self) -> u64 {
        let _t = comum::trava();
        conta(fila(self.f), 0, true);
        self.f
    }

    pub fn recebe(f: u64) -> Inotify {
        let _t = comum::trava();
        let q = fila(f);
        conta(q, eu(), true);
        conta(q, 0, false);
        LOCAIS.lock().expect("inotify locais").push(f);
        Inotify { f }
    }

    pub fn add(&self, caminho: &str, mask: u32) -> Result<i32, i64> {
        if mask & EVENTOS == 0 {
            return Err(-EINVAL);
        }
        if caminho.len() > CAMINHO {
            return Err(-ENAMETOOLONG);
        }
        let _t = comum::trava();
        let q = fila(self.f);
        if let Some(v) = lista()
            .iter_mut()
            .find(|v| v.fila == self.f && v.caminho() == caminho.as_bytes())
        {
            v.mask = if mask & IN_MASK_ADD != 0 {
                v.mask | mask & !IN_MASK_ADD
            } else {
                mask & !IN_MASK_ADD
            };
            return Ok(v.wd);
        }
        let mut v = Vigia {
            fila: self.f,
            wd: q.proximo_wd,
            mask: mask & !IN_MASK_ADD,
            n: caminho.len() as u16,
            caminho: [0; CAMINHO],
        };
        v.caminho[..caminho.len()].copy_from_slice(caminho.as_bytes());
        vigias().empurra(v).ok_or(-ENOMEM)?;
        q.proximo_wd += 1;
        Ok(v.wd)
    }

    pub fn remove(&self, wd: i32) -> Result<(), i64> {
        let _t = comum::trava();
        let i = lista()
            .iter()
            .position(|v| v.fila == self.f && v.wd == wd)
            .ok_or(-EINVAL)?;
        vigias().remove::<Vigia>(i);
        poe(fila(self.f), wd, IN_IGNORED, 0, b"");
        Ok(())
    }

    /// Entrega os eventos inteiros que cabem em `buf`; 0 se não há nenhum.
    pub fn tenta_le(&self, buf: &mut [u8]) -> Option<i64> {
        let q = fila(self.f);
        if q.escrito == q.lido {
            return None;
        }
        let mut n = 0;
        while q.escrito > q.lido {
            let mut cab = [0u8; CABECA];
            copia_de(q, q.lido, &mut cab);
            let len = u32::from_le_bytes(cab[12..16].try_into().expect("4 bytes")) as usize;
            if n + CABECA + len > buf.len() {
                break;
            }
            copia_de(q, q.lido, &mut buf[n..n + CABECA + len]);
            q.lido += (CABECA + len) as u64;
            n += CABECA + len;
        }
        if n == 0 {
            return Some(-EINVAL);
        }
        if q.escrito == q.lido {
            q.transbordou = 0;
        }
        Some(n as i64)
    }

    pub fn pronto(&self) -> bool {
        let _t = comum::trava();
        let q = fila(self.f);
        q.escrito > q.lido
    }

    pub fn usado(&self) -> usize {
        let _t = comum::trava();
        let q = fila(self.f);
        (q.escrito - q.lido) as usize
    }
}

impl Drop for Inotify {
    fn drop(&mut self) {
        let _t = comum::trava();
        {
            let mut l = LOCAIS.lock().expect("inotify locais");
            if let Some(i) = l.iter().position(|&f| f == self.f) {
                l.remove(i);
            }
        }
        let q = fila(self.f);
        conta(q, eu(), false);
        if tem_donos(q) {
            return;
        }
        let v = vigias();
        let mut i = v.len();
        while i > 0 {
            i -= 1;
            // SAFETY: o vetor é de `Vigia`.
            if unsafe { v.fatia::<Vigia>() }[i].fila == self.f {
                v.remove::<Vigia>(i);
            }
        }
        comum::solta(self.f, size_of::<Fila>());
    }
}

fn copia_de(q: &Fila, de: u64, dest: &mut [u8]) {
    let ini = (de % FILA as u64) as usize;
    let a = dest.len().min(FILA - ini);
    dest[..a].copy_from_slice(&q.dados[ini..ini + a]);
    let resto = dest.len() - a;
    dest[a..].copy_from_slice(&q.dados[..resto]);
}

fn copia_para(q: &mut Fila, para: u64, src: &[u8]) {
    let ini = (para % FILA as u64) as usize;
    let a = src.len().min(FILA - ini);
    q.dados[ini..ini + a].copy_from_slice(&src[..a]);
    q.dados[..src.len() - a].copy_from_slice(&src[a..]);
}

/// Põe um evento na fila: repetidos seguidos se juntam e a fila cheia vira `IN_Q_OVERFLOW`.
fn poe(q: &mut Fila, wd: i32, mask: u32, cookie: u32, nome: &[u8]) {
    let len = if nome.is_empty() {
        0
    } else {
        (nome.len() + 1).next_multiple_of(16)
    };
    let mut bytes = vec![0u8; CABECA + len];
    bytes[0..4].copy_from_slice(&wd.to_le_bytes());
    bytes[4..8].copy_from_slice(&mask.to_le_bytes());
    bytes[8..12].copy_from_slice(&cookie.to_le_bytes());
    bytes[12..16].copy_from_slice(&(len as u32).to_le_bytes());
    bytes[CABECA..CABECA + nome.len()].copy_from_slice(nome);
    if q.escrito > q.lido && q.ultimo >= q.lido && q.ultimo_len == bytes.len() as u64 {
        let mut antes = vec![0u8; bytes.len()];
        copia_de(q, q.ultimo, &mut antes);
        if antes == bytes {
            return;
        }
    }
    let livre = FILA - (q.escrito - q.lido) as usize;
    if livre < bytes.len() + CABECA {
        if q.transbordou == 0 && livre >= CABECA {
            q.transbordou = 1;
            let mut o = [0u8; CABECA];
            o[0..4].copy_from_slice(&(-1i32).to_le_bytes());
            o[4..8].copy_from_slice(&IN_Q_OVERFLOW.to_le_bytes());
            copia_para(q, q.escrito, &o);
            q.escrito += CABECA as u64;
        }
        return;
    }
    q.ultimo = q.escrito;
    q.ultimo_len = bytes.len() as u64;
    copia_para(q, q.escrito, &bytes);
    q.escrito += bytes.len() as u64;
}

fn pai_e_nome(caminho: &str) -> (&str, &str) {
    match caminho.rfind('/') {
        Some(0) => ("/", &caminho[1..]),
        Some(i) => (&caminho[..i], &caminho[i + 1..]),
        None => ("", caminho),
    }
}

static COOKIE: AtomicU32 = AtomicU32::new(1);

/// Entrega `bits` do objeto em `caminho` (`dir`: é um diretório) às vigias que o veem: as do
/// próprio caminho, para os eventos que valem para ele, e as do diretório que o contém.
pub fn evento(bits: u32, caminho: &str, dir: bool) {
    if !ativo() {
        return;
    }
    let _t = comum::trava();
    let (pai, nome) = pai_e_nome(caminho);
    let extra = if dir { IN_ISDIR } else { 0 };
    let mut i = 0;
    while i < lista().len() {
        let v = lista()[i];
        let mut gasta = false;
        if v.mask & bits != 0 {
            if v.caminho() == caminho.as_bytes() && bits & PROPRIOS != 0 {
                poe(fila(v.fila), v.wd, bits | extra, 0, b"");
                gasta = true;
            } else if v.caminho() == pai.as_bytes() && !nome.is_empty() {
                poe(fila(v.fila), v.wd, bits | extra, 0, nome.as_bytes());
                gasta = true;
            }
        }
        if gasta && v.mask & IN_ONESHOT != 0 {
            vigias().remove::<Vigia>(i);
            poe(fila(v.fila), v.wd, IN_IGNORED, 0, b"");
            continue;
        }
        i += 1;
    }
}

/// O objeto em `caminho` foi apagado: `IN_DELETE` para o diretório, `IN_DELETE_SELF` e
/// `IN_IGNORED` para quem o vigiava (que deixa de vigiar).
pub fn apagado(caminho: &str, dir: bool) {
    if !ativo() {
        return;
    }
    evento(IN_DELETE, caminho, dir);
    let _t = comum::trava();
    let mut i = 0;
    while i < lista().len() {
        let v = lista()[i];
        if v.caminho() == caminho.as_bytes() {
            if v.mask & IN_DELETE_SELF != 0 {
                poe(fila(v.fila), v.wd, IN_DELETE_SELF, 0, b"");
            }
            vigias().remove::<Vigia>(i);
            poe(fila(v.fila), v.wd, IN_IGNORED, 0, b"");
        } else {
            i += 1;
        }
    }
}

/// `de` passou a se chamar `para`: `IN_MOVED_FROM` e `IN_MOVED_TO` com o mesmo cookie, e as
/// vigias do objeto (e do que há dentro dele) o seguem.
pub fn renomeado(de: &str, para: &str, dir: bool) {
    if !ativo() {
        return;
    }
    let _t = comum::trava();
    let cookie = (eu() << 16) ^ COOKIE.fetch_add(1, Ordering::Relaxed);
    let extra = if dir { IN_ISDIR } else { 0 };
    for (caminho, bit) in [(de, IN_MOVED_FROM), (para, IN_MOVED_TO)] {
        let (pai, nome) = pai_e_nome(caminho);
        for v in lista().iter() {
            if v.mask & bit != 0 && v.caminho() == pai.as_bytes() {
                poe(fila(v.fila), v.wd, bit | extra, cookie, nome.as_bytes());
            }
        }
    }
    for v in lista().iter_mut() {
        let atual = v.caminho().to_vec();
        let resto = match atual.strip_prefix(de.as_bytes()) {
            Some([]) => Some(Vec::new()),
            Some(r) if r.first() == Some(&b'/') => Some(r.to_vec()),
            _ => None,
        };
        let Some(resto) = resto else { continue };
        if resto.is_empty() && v.mask & IN_MOVE_SELF != 0 {
            poe(fila(v.fila), v.wd, IN_MOVE_SELF | extra, 0, b"");
        }
        let novo = [para.as_bytes(), &resto].concat();
        if novo.len() <= CAMINHO {
            v.caminho = [0; CAMINHO];
            v.caminho[..novo.len()].copy_from_slice(&novo);
            v.n = novo.len() as u16;
        }
    }
}
