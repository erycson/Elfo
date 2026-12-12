//! Acesso do loader ao disco do host. Fora do AppContainer cada chamada vai direto ao Windows
//! (`std::fs`). Dentro dele o token do convidado não tem acesso a nenhuma pasta do usuário, e
//! quem abre é o broker, o processo pai do loader: o filho pede por um par de pipes herdados, o
//! pai confere se o caminho está dentro de um volume declarado, abre e entrega o handle por
//! `DuplicateHandle`. Dali em diante `ReadFile`/`WriteFile`/mapeamento são do filho, direto, sem
//! passar pelo pai. Nenhuma ACL é alterada.
//!
//! Cada processo do convidado tem o seu canal (as threads dele se revezam nele). No fork o pai
//! pede um canal novo ao broker antes do clone e o filho passa a usá-lo (`no_filho`).

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE,
    HANDLE_FLAG_INHERIT, SetHandleInformation,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateSymbolicLinkW, GetFinalPathNameByHandleW, SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE,
};
use windows_sys::Win32::System::JobObjects::IsProcessInJob;
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE, PROCESS_QUERY_LIMITED_INFORMATION,
};

const ERRO_ACESSO: i32 = 5;
const ERRO_INVALIDO: i32 = 87;

const OP_OI: u8 = 1;
const OP_ABRE: u8 = 2;
const OP_CRIA_DIR: u8 = 3;
const OP_CRIA_DIR_TODOS: u8 = 4;
const OP_REMOVE_ARQ: u8 = 5;
const OP_REMOVE_DIR: u8 = 6;
const OP_RENOMEIA: u8 = 7;
const OP_ELO: u8 = 8;
const OP_SIMBOLICO: u8 = 9;
const OP_LE_DIR: u8 = 10;
const OP_CANONICO: u8 = 11;
const OP_INFO: u8 = 12;
const OP_NOVO_CANAL: u8 = 13;

// ───────────────────────────── lado do convidado ─────────────────────────────

/// Canal de um processo do convidado com o broker.
struct Canal {
    req: File,
    rep: File,
}

static REMOTO: AtomicBool = AtomicBool::new(false);
static CANAL: Mutex<Option<Canal>> = Mutex::new(None);
/// Pasta do perfil do AppContainer: o próprio token tem acesso a ela, sem passar pelo broker.
static LOCAL: OnceLock<PathBuf> = OnceLock::new();

/// Liga o modo remoto no filho do AppContainer, com o canal herdado do broker.
pub fn liga_remoto(req: usize, rep: usize, local: PathBuf) {
    // SAFETY: os handles foram herdados do broker para este processo e são só nossos.
    let c = unsafe {
        Canal {
            req: File::from_raw_handle(req as _),
            rep: File::from_raw_handle(rep as _),
        }
    };
    // O próximo fork herda os handles por outra via (um canal novo): este não passa adiante.
    // SAFETY: handles válidos.
    unsafe {
        SetHandleInformation(req as HANDLE, HANDLE_FLAG_INHERIT, 0);
        SetHandleInformation(rep as HANDLE, HANDLE_FLAG_INHERIT, 0);
    }
    let _ = LOCAL.set(local);
    *CANAL.lock().expect("canal") = Some(c);
    REMOTO.store(true, Ordering::Release);
    let mut m = Msg::novo(OP_OI);
    m.u32(std::process::id());
    let _ = chama(&m);
}

pub fn remoto() -> bool {
    REMOTO.load(Ordering::Acquire)
}

fn local(p: &Path) -> bool {
    !remoto() || LOCAL.get().is_some_and(|d| p.starts_with(d))
}

/// Uma chamada ao broker: devolve o corpo da resposta ou o erro do Windows.
fn chama(m: &Msg) -> io::Result<Vec<u8>> {
    let mut g = CANAL.lock().expect("canal");
    let c = g
        .as_mut()
        .ok_or_else(|| io::Error::from_raw_os_error(ERRO_ACESSO))?;
    let r = (|| {
        quadro_escreve(&mut c.req, &m.0)?;
        quadro_le(&mut c.rep)
    })();
    let resp = r?;
    match resp.split_first() {
        Some((0, corpo)) => Ok(corpo.to_vec()),
        Some((_, e)) if e.len() >= 4 => Err(io::Error::from_raw_os_error(i32::from_le_bytes([
            e[0], e[1], e[2], e[3],
        ]))),
        _ => Err(io::Error::from_raw_os_error(ERRO_INVALIDO)),
    }
}

/// Antes do fork: pede ao broker um canal novo para o filho. Devolve os handles (já herdáveis).
pub fn canal_do_filho() -> Option<(usize, usize)> {
    if !remoto() {
        return None;
    }
    let r = chama(&Msg::novo(OP_NOVO_CANAL)).ok()?;
    let mut l = Le::novo(&r);
    Some((l.u64() as usize, l.u64() as usize))
}

/// No filho do fork: troca para o canal novo e solta o do pai.
pub fn no_filho(novo: Option<(usize, usize)>) {
    let Some((req, rep)) = novo else { return };
    // O mutex pode ter ficado travado por uma thread que não existe mais aqui.
    // SAFETY: só esta thread existe no filho; o conteúdo antigo é abandonado sem fechar o canal
    // do pai (o `forget` evita que o Drop feche handles que o pai ainda usa).
    unsafe {
        let p = (&raw const CANAL).cast_mut();
        std::ptr::write(p, Mutex::new(None));
    }
    // SAFETY: handles criados pelo broker neste processo (herdados pelo clone).
    let c = unsafe {
        Canal {
            req: File::from_raw_handle(req as _),
            rep: File::from_raw_handle(rep as _),
        }
    };
    // SAFETY: handles válidos.
    unsafe {
        SetHandleInformation(req as HANDLE, HANDLE_FLAG_INHERIT, 0);
        SetHandleInformation(rep as HANDLE, HANDLE_FLAG_INHERIT, 0);
    }
    *CANAL.lock().expect("canal") = Some(c);
    let mut m = Msg::novo(OP_OI);
    m.u32(std::process::id());
    let _ = chama(&m);
}

/// No pai, depois do clone: o canal novo já é do filho.
pub fn solta_canal_do_filho(novo: Option<(usize, usize)>) {
    if let Some((a, b)) = novo {
        // SAFETY: handles criados para o filho nesta chamada; o pai não os usa.
        unsafe {
            CloseHandle(a as HANDLE);
            CloseHandle(b as HANDLE);
        }
    }
}

/// Como `OpenOptions` (com a parte do Windows), mas aberto pelo broker quando preciso.
#[derive(Clone, Default)]
pub struct Abre {
    read: bool,
    write: bool,
    append: bool,
    truncate: bool,
    create: bool,
    create_new: bool,
    acesso: Option<u32>,
    flags: u32,
    share: Option<u32>,
}

impl Abre {
    pub fn novo() -> Abre {
        Abre::default()
    }
    /// Mesmo nome do `OpenOptions` da biblioteca padrão.
    pub fn new() -> Abre {
        Abre::default()
    }
    pub fn read(&mut self, v: bool) -> &mut Abre {
        self.read = v;
        self
    }
    pub fn write(&mut self, v: bool) -> &mut Abre {
        self.write = v;
        self
    }
    pub fn append(&mut self, v: bool) -> &mut Abre {
        self.append = v;
        self
    }
    pub fn truncate(&mut self, v: bool) -> &mut Abre {
        self.truncate = v;
        self
    }
    pub fn create(&mut self, v: bool) -> &mut Abre {
        self.create = v;
        self
    }
    pub fn create_new(&mut self, v: bool) -> &mut Abre {
        self.create_new = v;
        self
    }
    pub fn access_mode(&mut self, v: u32) -> &mut Abre {
        self.acesso = Some(v);
        self
    }
    pub fn custom_flags(&mut self, v: u32) -> &mut Abre {
        self.flags = v;
        self
    }
    pub fn share_mode(&mut self, v: u32) -> &mut Abre {
        self.share = Some(v);
        self
    }

    fn std(&self) -> OpenOptions {
        let mut o = OpenOptions::new();
        o.read(self.read)
            .write(self.write)
            .append(self.append)
            .truncate(self.truncate)
            .create(self.create)
            .create_new(self.create_new)
            .custom_flags(self.flags);
        if let Some(a) = self.acesso {
            o.access_mode(a);
        }
        if let Some(s) = self.share {
            o.share_mode(s);
        }
        o
    }

    pub fn open<P: AsRef<Path>>(&self, p: P) -> io::Result<File> {
        let p = p.as_ref();
        if local(p) {
            return self.std().open(p);
        }
        let mut m = Msg::novo(OP_ABRE);
        m.u8(u8::from(self.read)
            | u8::from(self.write) << 1
            | u8::from(self.append) << 2
            | u8::from(self.truncate) << 3
            | u8::from(self.create) << 4
            | u8::from(self.create_new) << 5
            | u8::from(self.acesso.is_some()) << 6
            | u8::from(self.share.is_some()) << 7);
        m.u32(self.acesso.unwrap_or(0));
        m.u32(self.flags);
        m.u32(self.share.unwrap_or(0));
        m.caminho(p);
        let r = chama(&m)?;
        let h = Le::novo(&r).u64();
        // SAFETY: o broker duplicou o handle para este processo; é só nosso.
        Ok(unsafe { File::from_raw_handle(h as usize as _) })
    }
}

fn simples(op: u8, p: &Path) -> io::Result<()> {
    let mut m = Msg::novo(op);
    m.caminho(p);
    chama(&m).map(|_| ())
}

pub fn create_dir(p: &Path) -> io::Result<()> {
    if local(p) {
        std::fs::create_dir(p)
    } else {
        simples(OP_CRIA_DIR, p)
    }
}

pub fn create_dir_all(p: &Path) -> io::Result<()> {
    if local(p) {
        std::fs::create_dir_all(p)
    } else {
        simples(OP_CRIA_DIR_TODOS, p)
    }
}

pub fn remove_file(p: &Path) -> io::Result<()> {
    if local(p) {
        std::fs::remove_file(p)
    } else {
        simples(OP_REMOVE_ARQ, p)
    }
}

pub fn remove_dir(p: &Path) -> io::Result<()> {
    if local(p) {
        std::fs::remove_dir(p)
    } else {
        simples(OP_REMOVE_DIR, p)
    }
}

fn dois(op: u8, a: &Path, b: &Path) -> io::Result<()> {
    let mut m = Msg::novo(op);
    m.caminho(a);
    m.caminho(b);
    chama(&m).map(|_| ())
}

pub fn rename(a: &Path, b: &Path) -> io::Result<()> {
    if local(a) && local(b) {
        std::fs::rename(a, b)
    } else {
        dois(OP_RENOMEIA, a, b)
    }
}

pub fn hard_link<A: AsRef<Path>, B: AsRef<Path>>(a: A, b: B) -> io::Result<()> {
    let (a, b) = (a.as_ref(), b.as_ref());
    if local(a) && local(b) {
        std::fs::hard_link(a, b)
    } else {
        dois(OP_ELO, a, b)
    }
}

/// Link simbólico nativo (o alvo é o texto do Windows, relativo ao link).
pub fn symlink_nativo(link: &Path, alvo: &str, dir: bool) -> io::Result<()> {
    if local(link) {
        return simbolico(link, alvo, dir);
    }
    let mut m = Msg::novo(OP_SIMBOLICO);
    m.u8(u8::from(dir));
    m.caminho(link);
    m.caminho(Path::new(alvo));
    chama(&m).map(|_| ())
}

fn simbolico(link: &Path, alvo: &str, dir: bool) -> io::Result<()> {
    let w = |s: &std::ffi::OsStr| -> Vec<u16> { s.encode_wide().chain(Some(0)).collect() };
    let (l, a) = (w(link.as_os_str()), w(std::ffi::OsStr::new(alvo)));
    let flags = SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE | if dir { 1 } else { 0 };
    // SAFETY: as duas cadeias são UTF-16 terminadas em zero.
    if unsafe { CreateSymbolicLinkW(l.as_ptr(), a.as_ptr(), flags) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Um item de diretório: nome e tipo.
pub struct Item {
    pub nome: OsString,
    pub dir: bool,
    pub link: bool,
}

pub fn read_dir(p: &Path) -> io::Result<Vec<Item>> {
    if local(p) {
        let mut v = Vec::new();
        for e in std::fs::read_dir(p)? {
            let e = e?;
            let t = e.file_type()?;
            v.push(Item {
                nome: e.file_name(),
                dir: t.is_dir(),
                link: t.is_symlink(),
            });
        }
        return Ok(v);
    }
    let mut m = Msg::novo(OP_LE_DIR);
    m.caminho(p);
    let r = chama(&m)?;
    let mut l = Le::novo(&r);
    let n = l.u32();
    Ok((0..n)
        .map(|_| {
            let t = l.u8();
            Item {
                nome: l.texto(),
                dir: t & 1 != 0,
                link: t & 2 != 0,
            }
        })
        .collect())
}

pub fn canonicalize(p: &Path) -> io::Result<PathBuf> {
    if local(p) {
        return std::fs::canonicalize(p);
    }
    let mut m = Msg::novo(OP_CANONICO);
    m.caminho(p);
    let r = chama(&m)?;
    Ok(PathBuf::from(Le::novo(&r).texto()))
}

/// `(existe, é diretório, tamanho)` seguindo links, como `std::fs::metadata`.
fn info(p: &Path) -> Option<(bool, u64)> {
    if local(p) {
        return std::fs::metadata(p).ok().map(|m| (m.is_dir(), m.len()));
    }
    let mut m = Msg::novo(OP_INFO);
    m.caminho(p);
    let r = chama(&m).ok()?;
    let mut l = Le::novo(&r);
    Some((l.u8() != 0, l.u64()))
}

pub fn eh_dir(p: &Path) -> bool {
    info(p).is_some_and(|(d, _)| d)
}

/// Tamanho do arquivo, ou `None` se não existe.
pub fn tamanho(p: &Path) -> Option<u64> {
    info(p).map(|(_, n)| n)
}

// ───────────────────────────── protocolo ─────────────────────────────

struct Msg(Vec<u8>);

impl Msg {
    fn novo(op: u8) -> Msg {
        Msg(vec![op])
    }
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn texto(&mut self, s: &std::ffi::OsStr) {
        let w: Vec<u16> = s.encode_wide().collect();
        self.u32(w.len() as u32);
        for u in w {
            self.0.extend_from_slice(&u.to_le_bytes());
        }
    }
    fn caminho(&mut self, p: &Path) {
        self.texto(p.as_os_str());
    }
}

struct Le<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Le<'a> {
    fn novo(b: &'a [u8]) -> Le<'a> {
        Le { b, i: 0 }
    }
    fn pega(&mut self, n: usize) -> &'a [u8] {
        let r = self.b.get(self.i..self.i + n).unwrap_or(&[]);
        self.i += n;
        r
    }
    fn u8(&mut self) -> u8 {
        self.pega(1).first().copied().unwrap_or(0)
    }
    fn u32(&mut self) -> u32 {
        let b = self.pega(4);
        u32::from_le_bytes(b.try_into().unwrap_or([0; 4]))
    }
    fn u64(&mut self) -> u64 {
        let b = self.pega(8);
        u64::from_le_bytes(b.try_into().unwrap_or([0; 8]))
    }
    fn texto(&mut self) -> OsString {
        let n = self.u32() as usize;
        let b = self.pega(n * 2);
        let w: Vec<u16> = b
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        OsString::from_wide(&w)
    }
    fn caminho(&mut self) -> PathBuf {
        PathBuf::from(self.texto())
    }
}

fn quadro_escreve(f: &mut File, corpo: &[u8]) -> io::Result<()> {
    let mut b = Vec::with_capacity(4 + corpo.len());
    b.extend_from_slice(&(corpo.len() as u32).to_le_bytes());
    b.extend_from_slice(corpo);
    f.write_all(&b)
}

fn quadro_le(f: &mut File) -> io::Result<Vec<u8>> {
    let mut n = [0u8; 4];
    f.read_exact(&mut n)?;
    let mut v = vec![0u8; u32::from_le_bytes(n) as usize];
    f.read_exact(&mut v)?;
    Ok(v)
}

// ───────────────────────────── broker (lado do pai) ─────────────────────────────

/// O que o broker deixa o convidado tocar e quem é o convidado.
pub struct Broker {
    raizes: Vec<String>,
    job: AtomicUsize,
}

/// `\\?\D:\a\b` em minúsculas, sem o prefixo, para comparar caminhos.
fn chave(p: &Path) -> String {
    let s = p.to_string_lossy().to_lowercase().replace('/', "\\");
    s.strip_prefix(r"\\?\")
        .unwrap_or(&s)
        .trim_end_matches('\\')
        .to_string()
}

/// `p` está em `raiz` (ou é ela); depois da raiz só vale `\` ou `:` (fluxo alternativo).
fn dentro(p: &str, raiz: &str) -> bool {
    p.strip_prefix(raiz)
        .is_some_and(|r| r.is_empty() || r.starts_with('\\') || r.starts_with(':'))
}

impl Broker {
    /// `raizes`: as pastas do host que o convidado pode tocar (volumes e a do cache).
    pub fn novo(raizes: &[PathBuf]) -> Arc<Broker> {
        let raizes = raizes
            .iter()
            .filter_map(|r| {
                let a = std::path::absolute(r).ok()?;
                let _ = std::fs::create_dir_all(&a);
                Some(chave(&std::fs::canonicalize(&a).unwrap_or(a)))
            })
            .collect();
        Arc::new(Broker {
            raizes,
            job: AtomicUsize::new(0),
        })
    }

    /// O Job do convidado: só processos dele recebem handles.
    pub fn com_job(&self, job: HANDLE) {
        self.job.store(job as usize, Ordering::Release);
    }

    fn raiz_ok(&self, c: &str) -> bool {
        self.raizes.iter().any(|r| dentro(c, r))
    }

    /// Confere o caminho antes de qualquer coisa: absoluto, sem `..`, dentro de uma raiz.
    fn confere(&self, p: &Path) -> io::Result<()> {
        let negado = || io::Error::from_raw_os_error(ERRO_ACESSO);
        if !p.is_absolute()
            || p.components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(negado());
        }
        if self.raiz_ok(&chave(p)) {
            Ok(())
        } else {
            Err(negado())
        }
    }

    /// Confere o destino real depois de resolver links: o pai do caminho (que tem de existir).
    fn confere_real(&self, p: &Path) -> io::Result<()> {
        self.confere(p)?;
        let pai = p
            .parent()
            .ok_or_else(|| io::Error::from_raw_os_error(ERRO_ACESSO))?;
        let real = std::fs::canonicalize(pai)?;
        if self.raiz_ok(&chave(&real)) {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(ERRO_ACESSO))
        }
    }

    /// Inicia o atendimento de um canal. `proc` é o convidado, se já se sabe quem é.
    pub fn serve(self: &Arc<Broker>, req: File, rep: File, proc: Option<HANDLE>) {
        let b = self.clone();
        let proc = proc.map(|h| h as usize);
        std::thread::spawn(move || b.laco(req, rep, proc));
    }

    fn laco(self: Arc<Broker>, mut req: File, mut rep: File, mut proc: Option<usize>) {
        while let Ok(q) = quadro_le(&mut req) {
            let r = self.atende(&q, &mut proc);
            let mut saida = Vec::new();
            match r {
                Ok(c) => {
                    saida.push(0);
                    saida.extend_from_slice(&c);
                }
                Err(e) => {
                    saida.push(1);
                    saida.extend_from_slice(&e.raw_os_error().unwrap_or(ERRO_ACESSO).to_le_bytes());
                }
            }
            if quadro_escreve(&mut rep, &saida).is_err() {
                break;
            }
        }
        if let Some(p) = proc {
            // SAFETY: handle aberto por este laço (ou passado a ele pelo lançador).
            unsafe { CloseHandle(p as HANDLE) };
        }
    }

    fn atende(&self, q: &[u8], proc: &mut Option<usize>) -> io::Result<Vec<u8>> {
        let negado = || io::Error::from_raw_os_error(ERRO_ACESSO);
        let mut l = Le::novo(q);
        let op = l.u8();
        if op == OP_OI {
            let pid = l.u32();
            if proc.is_none() {
                // SAFETY: OpenProcess com direitos mínimos; o resultado é conferido.
                let h = unsafe {
                    OpenProcess(
                        PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION,
                        0,
                        pid,
                    )
                };
                if h.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let mut dentro = 0;
                // SAFETY: handles válidos.
                let ok = unsafe {
                    IsProcessInJob(h, self.job.load(Ordering::Acquire) as HANDLE, &mut dentro)
                };
                if ok == 0 || dentro == 0 {
                    // SAFETY: handle aberto acima.
                    unsafe { CloseHandle(h) };
                    return Err(negado());
                }
                *proc = Some(h as usize);
            }
            return Ok(Vec::new());
        }
        let alvo = proc.ok_or_else(negado)? as HANDLE;
        let mut r = Msg(Vec::new());
        match op {
            OP_ABRE => {
                let f = l.u8();
                let (acesso, flags, share) = (l.u32(), l.u32(), l.u32());
                let p = l.caminho();
                self.confere(&p)?;
                let a = Abre {
                    read: f & 1 != 0,
                    write: f & 2 != 0,
                    append: f & 4 != 0,
                    truncate: f & 8 != 0,
                    create: f & 16 != 0,
                    create_new: f & 32 != 0,
                    acesso: (f & 64 != 0).then_some(acesso),
                    flags,
                    share: (f & 128 != 0).then_some(share),
                };
                let arq = a.std().open(&p)?;
                // O destino real, depois de seguir links, também tem de estar numa raiz.
                let mut buf = [0u16; 1024];
                // SAFETY: handle válido e buffer do tamanho informado.
                let n = unsafe {
                    GetFinalPathNameByHandleW(
                        arq.as_raw_handle() as HANDLE,
                        buf.as_mut_ptr(),
                        buf.len() as u32,
                        0,
                    )
                } as usize;
                if n == 0 || n >= buf.len() {
                    return Err(negado());
                }
                let fim = String::from_utf16_lossy(&buf[..n]).to_lowercase();
                let fim = fim.strip_prefix(r"\\?\").unwrap_or(&fim);
                // Corta o nome do fluxo alternativo (`D:\pasta:fluxo:$DATA`).
                let fim = match fim.get(2..).and_then(|r| r.find(':')) {
                    Some(i) => &fim[..i + 2],
                    None => fim,
                };
                if !self.raiz_ok(fim) {
                    return Err(negado());
                }
                let h = arq.as_raw_handle() as HANDLE;
                let mut novo: HANDLE = std::ptr::null_mut();
                // SAFETY: o handle fonte é nosso; o destino é o convidado verificado.
                let ok = unsafe {
                    DuplicateHandle(
                        GetCurrentProcess(),
                        h,
                        alvo,
                        &mut novo,
                        0,
                        0,
                        DUPLICATE_SAME_ACCESS,
                    )
                };
                if ok == 0 {
                    return Err(io::Error::last_os_error());
                }
                drop(arq);
                r.u64(novo as usize as u64);
            }
            OP_CRIA_DIR => {
                let p = l.caminho();
                self.confere_real(&p)?;
                std::fs::create_dir(&p)?;
            }
            OP_CRIA_DIR_TODOS => {
                let p = l.caminho();
                self.confere(&p)?;
                std::fs::create_dir_all(&p)?;
            }
            OP_REMOVE_ARQ => {
                let p = l.caminho();
                self.confere_real(&p)?;
                std::fs::remove_file(&p)?;
            }
            OP_REMOVE_DIR => {
                let p = l.caminho();
                self.confere_real(&p)?;
                std::fs::remove_dir(&p)?;
            }
            OP_RENOMEIA | OP_ELO => {
                let (a, b) = (l.caminho(), l.caminho());
                self.confere_real(&a)?;
                self.confere_real(&b)?;
                if op == OP_ELO {
                    std::fs::hard_link(&a, &b)?;
                } else {
                    std::fs::rename(&a, &b)?;
                }
            }
            OP_SIMBOLICO => {
                let dir = l.u8() != 0;
                let (link, alvo_p) = (l.caminho(), l.caminho());
                self.confere_real(&link)?;
                // O destino do link (relativo ao pai dele) tem de ficar dentro de uma raiz.
                let pai = link.parent().ok_or_else(negado)?;
                let real = std::fs::canonicalize(pai.join(&alvo_p))?;
                if !self.raiz_ok(&chave(&real)) {
                    return Err(negado());
                }
                simbolico(&link, &alvo_p.to_string_lossy(), dir)?;
            }
            OP_LE_DIR => {
                let p = l.caminho();
                self.confere_real(&p.join("x"))?;
                let itens = std::fs::read_dir(&p)?
                    .map(|e| {
                        let e = e?;
                        let t = e.file_type()?;
                        Ok((e.file_name(), t))
                    })
                    .collect::<io::Result<Vec<_>>>()?;
                r.u32(itens.len() as u32);
                for (n, t) in itens {
                    r.u8(u8::from(t.is_dir()) | u8::from(t.is_symlink()) << 1);
                    r.texto(&n);
                }
            }
            OP_CANONICO => {
                let p = l.caminho();
                self.confere(&p)?;
                let c = std::fs::canonicalize(&p)?;
                if !self.raiz_ok(&chave(&c)) {
                    return Err(negado());
                }
                r.caminho(&c);
            }
            OP_INFO => {
                let p = l.caminho();
                self.confere(&p)?;
                let m = std::fs::metadata(&p)?;
                r.u8(u8::from(m.is_dir()));
                r.u64(m.len());
            }
            OP_NOVO_CANAL => {
                let (req_r, req_w) = pipe()?;
                let (rep_r, rep_w) = pipe()?;
                // Os pontos de ponta do convidado, no processo dele, já herdáveis.
                let a = duplica_para(req_w.as_raw_handle() as HANDLE, alvo)?;
                let b = duplica_para(rep_r.as_raw_handle() as HANDLE, alvo)?;
                drop(req_w);
                drop(rep_r);
                // Esta ponta fica com o broker.
                let broker = Arc::new(Broker {
                    raizes: self.raizes.clone(),
                    job: AtomicUsize::new(self.job.load(Ordering::Acquire)),
                });
                broker.serve(req_r, rep_w, None);
                r.u64(a as usize as u64);
                r.u64(b as usize as u64);
            }
            _ => return Err(io::Error::from_raw_os_error(ERRO_INVALIDO)),
        }
        Ok(r.0)
    }
}

/// Pipe anônimo: `(leitura, escrita)`, nenhum herdável.
pub fn pipe() -> io::Result<(File, File)> {
    let (mut r, mut w): (HANDLE, HANDLE) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: saídas válidas; sem atributos de segurança.
    if unsafe { CreatePipe(&mut r, &mut w, std::ptr::null(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: handles recém-criados, só nossos.
    Ok(unsafe { (File::from_raw_handle(r as _), File::from_raw_handle(w as _)) })
}

/// Copia um handle do broker para o convidado, herdável (o próximo fork o leva).
fn duplica_para(h: HANDLE, alvo: HANDLE) -> io::Result<HANDLE> {
    let mut novo: HANDLE = std::ptr::null_mut();
    // SAFETY: handle fonte nosso; destino é o convidado verificado.
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            h,
            alvo,
            &mut novo,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(novo)
}

#[allow(dead_code)]
const _: u32 = DUPLICATE_CLOSE_SOURCE;

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn raiz_confere_limites() {
        assert!(dentro(r"d:\vol\a", r"d:\vol"));
        assert!(dentro(r"d:\vol", r"d:\vol"));
        assert!(dentro(r"d:\vol:elfo.perms", r"d:\vol"));
        assert!(!dentro(r"d:\volume", r"d:\vol"));
        assert!(!dentro(r"d:\outro", r"d:\vol"));
    }

    #[test]
    fn mensagem_vai_e_volta() {
        let mut m = Msg::novo(7);
        m.caminho(Path::new(r"D:\a\b ç.txt"));
        m.u64(99);
        let mut l = Le::novo(&m.0);
        assert_eq!(l.u8(), 7);
        assert_eq!(l.caminho(), PathBuf::from(r"D:\a\b ç.txt"));
        assert_eq!(l.u64(), 99);
    }
}
