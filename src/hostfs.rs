//! Acesso do loader ao disco do host. Fora do AppContainer cada chamada vai direto ao Windows
//! (`std::fs`). Dentro dele o token do convidado não tem acesso a nenhuma pasta do usuário, e
//! quem abre é o broker, o processo pai do loader: o filho pede por um par de pipes herdados, o
//! pai confere se o caminho está dentro de um volume declarado, abre e entrega o handle por
//! `DuplicateHandle`. Dali em diante `ReadFile`/`WriteFile`/mapeamento são do filho, direto, sem
//! passar pelo pai. Nenhuma ACL é alterada.
//!
//! Cada processo do convidado tem o seu canal (as threads dele se revezam nele). No fork o pai
//! pede um canal novo ao broker antes do clone e o filho passa a usá-lo (`in_child`).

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

const ERROR_ACCESS: i32 = 5;
const ERROR_INVALID: i32 = 87;

const OP_OI: u8 = 1;
const OP_OPEN: u8 = 2;
const OP_CREATE_DIR: u8 = 3;
const OP_CREATE_DIR_ALL: u8 = 4;
const OP_REMOVE_FILE: u8 = 5;
const OP_REMOVE_DIR: u8 = 6;
const OP_RENAME: u8 = 7;
const OP_LINK: u8 = 8;
const OP_SYMBOLIC: u8 = 9;
const OP_LE_DIR: u8 = 10;
const OP_CANONICAL: u8 = 11;
const OP_INFO: u8 = 12;
const OP_NEW_CHANNEL: u8 = 13;

// ───────────────────────────── lado do convidado ─────────────────────────────

/// Canal de um processo do convidado com o broker.
struct Channel {
    req: File,
    rep: File,
}

static REMOTE: AtomicBool = AtomicBool::new(false);
static CHANNEL: Mutex<Option<Channel>> = Mutex::new(None);
/// Pasta do perfil do AppContainer: o próprio token tem acesso a ela, sem passar pelo broker.
static LOCAL: OnceLock<PathBuf> = OnceLock::new();

/// Liga o modo remoto no filho do AppContainer, com o canal herdado do broker.
pub fn link_remote(req: usize, rep: usize, local: PathBuf) {
    // SAFETY: os handles foram herdados do broker para este processo e são só nossos.
    let c = unsafe {
        Channel {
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
    *CHANNEL.lock().expect("canal") = Some(c);
    REMOTE.store(true, Ordering::Release);
    let mut m = Msg::new(OP_OI);
    m.u32(std::process::id());
    let _ = call(&m);
}

pub fn remote() -> bool {
    REMOTE.load(Ordering::Acquire)
}

fn local(p: &Path) -> bool {
    !remote() || LOCAL.get().is_some_and(|d| p.starts_with(d))
}

/// Uma chamada ao broker: devolve o corpo da resposta ou o erro do Windows.
fn call(m: &Msg) -> io::Result<Vec<u8>> {
    let mut g = CHANNEL.lock().expect("canal");
    let c = g
        .as_mut()
        .ok_or_else(|| io::Error::from_raw_os_error(ERROR_ACCESS))?;
    let r = (|| {
        frame_write(&mut c.req, &m.0)?;
        frame_le(&mut c.rep)
    })();
    let resp = r?;
    match resp.split_first() {
        Some((0, body)) => Ok(body.to_vec()),
        Some((_, e)) if e.len() >= 4 => Err(io::Error::from_raw_os_error(i32::from_le_bytes([
            e[0], e[1], e[2], e[3],
        ]))),
        _ => Err(io::Error::from_raw_os_error(ERROR_INVALID)),
    }
}

/// Antes do fork: pede ao broker um canal novo para o filho. Devolve os handles (já herdáveis).
pub fn child_channel() -> Option<(usize, usize)> {
    if !remote() {
        return None;
    }
    let r = call(&Msg::new(OP_NEW_CHANNEL)).ok()?;
    let mut l = Reader::new(&r);
    Some((l.u64() as usize, l.u64() as usize))
}

/// No filho do fork: troca para o canal novo e solta o do pai.
pub fn in_child(new: Option<(usize, usize)>) {
    let Some((req, rep)) = new else { return };
    // O mutex pode ter ficado travado por uma thread que não existe mais aqui.
    // SAFETY: só esta thread existe no filho; o conteúdo antigo é abandonado sem fechar o canal
    // do pai (o `forget` evita que o Drop feche handles que o pai ainda usa).
    unsafe {
        let p = (&raw const CHANNEL).cast_mut();
        std::ptr::write(p, Mutex::new(None));
    }
    // SAFETY: handles criados pelo broker neste processo (herdados pelo clone).
    let c = unsafe {
        Channel {
            req: File::from_raw_handle(req as _),
            rep: File::from_raw_handle(rep as _),
        }
    };
    // SAFETY: handles válidos.
    unsafe {
        SetHandleInformation(req as HANDLE, HANDLE_FLAG_INHERIT, 0);
        SetHandleInformation(rep as HANDLE, HANDLE_FLAG_INHERIT, 0);
    }
    *CHANNEL.lock().expect("canal") = Some(c);
    let mut m = Msg::new(OP_OI);
    m.u32(std::process::id());
    let _ = call(&m);
}

/// No pai, depois do clone: o canal novo já é do filho.
pub fn release_child_channel(new: Option<(usize, usize)>) {
    if let Some((a, b)) = new {
        // SAFETY: handles criados para o filho nesta chamada; o pai não os usa.
        unsafe {
            CloseHandle(a as HANDLE);
            CloseHandle(b as HANDLE);
        }
    }
}

/// Como `OpenOptions` (com a parte do Windows), mas aberto pelo broker quando preciso.
#[derive(Clone, Default)]
pub struct Open {
    read: bool,
    write: bool,
    append: bool,
    truncate: bool,
    create: bool,
    create_new: bool,
    access: Option<u32>,
    flags: u32,
    share: Option<u32>,
}

impl Open {
    /// Mesmo nome do `OpenOptions` da biblioteca padrão.
    pub fn new() -> Open {
        Open::default()
    }
    pub fn read(&mut self, v: bool) -> &mut Open {
        self.read = v;
        self
    }
    pub fn write(&mut self, v: bool) -> &mut Open {
        self.write = v;
        self
    }
    pub fn append(&mut self, v: bool) -> &mut Open {
        self.append = v;
        self
    }
    pub fn truncate(&mut self, v: bool) -> &mut Open {
        self.truncate = v;
        self
    }
    pub fn create(&mut self, v: bool) -> &mut Open {
        self.create = v;
        self
    }
    pub fn create_new(&mut self, v: bool) -> &mut Open {
        self.create_new = v;
        self
    }
    pub fn access_mode(&mut self, v: u32) -> &mut Open {
        self.access = Some(v);
        self
    }
    pub fn custom_flags(&mut self, v: u32) -> &mut Open {
        self.flags = v;
        self
    }
    pub fn share_mode(&mut self, v: u32) -> &mut Open {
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
        if let Some(a) = self.access {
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
        let mut m = Msg::new(OP_OPEN);
        m.u8(u8::from(self.read)
            | u8::from(self.write) << 1
            | u8::from(self.append) << 2
            | u8::from(self.truncate) << 3
            | u8::from(self.create) << 4
            | u8::from(self.create_new) << 5
            | u8::from(self.access.is_some()) << 6
            | u8::from(self.share.is_some()) << 7);
        m.u32(self.access.unwrap_or(0));
        m.u32(self.flags);
        m.u32(self.share.unwrap_or(0));
        m.path(p);
        let r = call(&m)?;
        let h = Reader::new(&r).u64();
        // SAFETY: o broker duplicou o handle para este processo; é só nosso.
        Ok(unsafe { File::from_raw_handle(h as usize as _) })
    }
}

fn simple(op: u8, p: &Path) -> io::Result<()> {
    let mut m = Msg::new(op);
    m.path(p);
    call(&m).map(|_| ())
}

pub fn create_dir(p: &Path) -> io::Result<()> {
    if local(p) {
        std::fs::create_dir(p)
    } else {
        simple(OP_CREATE_DIR, p)
    }
}

pub fn create_dir_all(p: &Path) -> io::Result<()> {
    if local(p) {
        std::fs::create_dir_all(p)
    } else {
        simple(OP_CREATE_DIR_ALL, p)
    }
}

pub fn remove_file(p: &Path) -> io::Result<()> {
    if local(p) {
        std::fs::remove_file(p)
    } else {
        simple(OP_REMOVE_FILE, p)
    }
}

pub fn remove_dir(p: &Path) -> io::Result<()> {
    if local(p) {
        std::fs::remove_dir(p)
    } else {
        simple(OP_REMOVE_DIR, p)
    }
}

fn two(op: u8, a: &Path, b: &Path) -> io::Result<()> {
    let mut m = Msg::new(op);
    m.path(a);
    m.path(b);
    call(&m).map(|_| ())
}

pub fn rename(a: &Path, b: &Path) -> io::Result<()> {
    if local(a) && local(b) {
        std::fs::rename(a, b)
    } else {
        two(OP_RENAME, a, b)
    }
}

pub fn hard_link<A: AsRef<Path>, B: AsRef<Path>>(a: A, b: B) -> io::Result<()> {
    let (a, b) = (a.as_ref(), b.as_ref());
    if local(a) && local(b) {
        std::fs::hard_link(a, b)
    } else {
        two(OP_LINK, a, b)
    }
}

/// Link simbólico nativo (o alvo é o texto do Windows, relativo ao link).
pub fn symlink_native(link: &Path, target: &str, dir: bool) -> io::Result<()> {
    if local(link) {
        return symbolic(link, target, dir);
    }
    let mut m = Msg::new(OP_SYMBOLIC);
    m.u8(u8::from(dir));
    m.path(link);
    m.path(Path::new(target));
    call(&m).map(|_| ())
}

fn symbolic(link: &Path, target: &str, dir: bool) -> io::Result<()> {
    let w = |s: &std::ffi::OsStr| -> Vec<u16> { s.encode_wide().chain(Some(0)).collect() };
    let (l, a) = (w(link.as_os_str()), w(std::ffi::OsStr::new(target)));
    let flags = SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE | if dir { 1 } else { 0 };
    // SAFETY: as duas cadeias são UTF-16 terminadas em zero.
    if unsafe { CreateSymbolicLinkW(l.as_ptr(), a.as_ptr(), flags) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Um item de diretório: nome e tipo.
pub struct Item {
    pub name: OsString,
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
                name: e.file_name(),
                dir: t.is_dir(),
                link: t.is_symlink(),
            });
        }
        return Ok(v);
    }
    let mut m = Msg::new(OP_LE_DIR);
    m.path(p);
    let r = call(&m)?;
    let mut l = Reader::new(&r);
    let n = l.u32();
    Ok((0..n)
        .map(|_| {
            let t = l.u8();
            Item {
                name: l.text(),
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
    let mut m = Msg::new(OP_CANONICAL);
    m.path(p);
    let r = call(&m)?;
    Ok(PathBuf::from(Reader::new(&r).text()))
}

/// `(exist, é diretório, size)` seguindo links, como `std::fs::metadata`.
fn info(p: &Path) -> Option<(bool, u64)> {
    if local(p) {
        return std::fs::metadata(p).ok().map(|m| (m.is_dir(), m.len()));
    }
    let mut m = Msg::new(OP_INFO);
    m.path(p);
    let r = call(&m).ok()?;
    let mut l = Reader::new(&r);
    Some((l.u8() != 0, l.u64()))
}

pub fn is_dir(p: &Path) -> bool {
    info(p).is_some_and(|(d, _)| d)
}

/// Tamanho do arquivo, ou `None` se não existe.
pub fn size(p: &Path) -> Option<u64> {
    info(p).map(|(_, n)| n)
}

// ───────────────────────────── protocolo ─────────────────────────────

struct Msg(Vec<u8>);

impl Msg {
    fn new(op: u8) -> Msg {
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
    fn text(&mut self, s: &std::ffi::OsStr) {
        let w: Vec<u16> = s.encode_wide().collect();
        self.u32(w.len() as u32);
        for u in w {
            self.0.extend_from_slice(&u.to_le_bytes());
        }
    }
    fn path(&mut self, p: &Path) {
        self.text(p.as_os_str());
    }
}

struct Reader<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Reader<'a> {
    fn new(b: &'a [u8]) -> Reader<'a> {
        Reader { b, i: 0 }
    }
    fn get(&mut self, n: usize) -> &'a [u8] {
        let r = self.b.get(self.i..self.i + n).unwrap_or(&[]);
        self.i += n;
        r
    }
    fn u8(&mut self) -> u8 {
        self.get(1).first().copied().unwrap_or(0)
    }
    fn u32(&mut self) -> u32 {
        let b = self.get(4);
        u32::from_le_bytes(b.try_into().unwrap_or([0; 4]))
    }
    fn u64(&mut self) -> u64 {
        let b = self.get(8);
        u64::from_le_bytes(b.try_into().unwrap_or([0; 8]))
    }
    fn text(&mut self) -> OsString {
        let n = self.u32() as usize;
        let b = self.get(n * 2);
        let w: Vec<u16> = b
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        OsString::from_wide(&w)
    }
    fn path(&mut self) -> PathBuf {
        PathBuf::from(self.text())
    }
}

fn frame_write(f: &mut File, body: &[u8]) -> io::Result<()> {
    let mut b = Vec::with_capacity(4 + body.len());
    b.extend_from_slice(&(body.len() as u32).to_le_bytes());
    b.extend_from_slice(body);
    f.write_all(&b)
}

fn frame_le(f: &mut File) -> io::Result<Vec<u8>> {
    let mut n = [0u8; 4];
    f.read_exact(&mut n)?;
    let mut v = vec![0u8; u32::from_le_bytes(n) as usize];
    f.read_exact(&mut v)?;
    Ok(v)
}

// ───────────────────────────── broker (lado do pai) ─────────────────────────────

/// O que o broker deixa o convidado tocar e quem é o convidado.
pub struct Broker {
    roots: Vec<String>,
    job: AtomicUsize,
}

/// `\\?\D:\a\b` em minúsculas, sem o prefixo, para comparar caminhos.
fn key(p: &Path) -> String {
    let s = p.to_string_lossy().to_lowercase().replace('/', "\\");
    s.strip_prefix(r"\\?\")
        .unwrap_or(&s)
        .trim_end_matches('\\')
        .to_string()
}

/// `p` está em `root` (ou é ela); depois da raiz só vale `\` ou `:` (fluxo alternativo).
fn inside(p: &str, root: &str) -> bool {
    p.strip_prefix(root)
        .is_some_and(|r| r.is_empty() || r.starts_with('\\') || r.starts_with(':'))
}

impl Broker {
    /// `roots`: as pastas do host que o convidado pode tocar (volumes e a do cache).
    pub fn new(roots: &[PathBuf]) -> Arc<Broker> {
        let roots = roots
            .iter()
            .filter_map(|r| {
                let a = std::path::absolute(r).ok()?;
                let _ = std::fs::create_dir_all(&a);
                Some(key(&std::fs::canonicalize(&a).unwrap_or(a)))
            })
            .collect();
        Arc::new(Broker {
            roots,
            job: AtomicUsize::new(0),
        })
    }

    /// O Job do convidado: só processos dele recebem handles.
    pub fn with_job(&self, job: HANDLE) {
        self.job.store(job as usize, Ordering::Release);
    }

    fn root_ok(&self, c: &str) -> bool {
        self.roots.iter().any(|r| inside(c, r))
    }

    /// Confere o caminho antes de qualquer coisa: absoluto, sem `..`, dentro de uma raiz.
    fn check(&self, p: &Path) -> io::Result<()> {
        let denied = || io::Error::from_raw_os_error(ERROR_ACCESS);
        if !p.is_absolute()
            || p.components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(denied());
        }
        if self.root_ok(&key(p)) {
            Ok(())
        } else {
            Err(denied())
        }
    }

    /// Confere o destino real depois de resolver links: o pai do caminho (que tem de existir).
    fn check_real(&self, p: &Path) -> io::Result<()> {
        self.check(p)?;
        let parent = p
            .parent()
            .ok_or_else(|| io::Error::from_raw_os_error(ERROR_ACCESS))?;
        let real = std::fs::canonicalize(parent)?;
        if self.root_ok(&key(&real)) {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(ERROR_ACCESS))
        }
    }

    /// Inicia o atendimento de um canal. `proc` é o convidado, se já se sabe quem é.
    pub fn serve(self: &Arc<Broker>, req: File, rep: File, proc: Option<HANDLE>) {
        let b = self.clone();
        let proc = proc.map(|h| h as usize);
        std::thread::spawn(move || b.iteration(req, rep, proc));
    }

    fn iteration(self: Arc<Broker>, mut req: File, mut rep: File, mut proc: Option<usize>) {
        while let Ok(q) = frame_le(&mut req) {
            let r = self.handle_request(&q, &mut proc);
            let mut output = Vec::new();
            match r {
                Ok(c) => {
                    output.push(0);
                    output.extend_from_slice(&c);
                }
                Err(e) => {
                    output.push(1);
                    output
                        .extend_from_slice(&e.raw_os_error().unwrap_or(ERROR_ACCESS).to_le_bytes());
                }
            }
            if frame_write(&mut rep, &output).is_err() {
                break;
            }
        }
        if let Some(p) = proc {
            // SAFETY: handle aberto por este laço (ou passado a ele pelo lançador).
            unsafe { CloseHandle(p as HANDLE) };
        }
    }

    fn handle_request(&self, q: &[u8], proc: &mut Option<usize>) -> io::Result<Vec<u8>> {
        let denied = || io::Error::from_raw_os_error(ERROR_ACCESS);
        let mut l = Reader::new(q);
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
                let mut inside = 0;
                // SAFETY: handles válidos.
                let ok = unsafe {
                    IsProcessInJob(h, self.job.load(Ordering::Acquire) as HANDLE, &mut inside)
                };
                if ok == 0 || inside == 0 {
                    // SAFETY: handle aberto acima.
                    unsafe { CloseHandle(h) };
                    return Err(denied());
                }
                *proc = Some(h as usize);
            }
            return Ok(Vec::new());
        }
        let target = proc.ok_or_else(denied)? as HANDLE;
        let mut r = Msg(Vec::new());
        match op {
            OP_OPEN => {
                let f = l.u8();
                let (access, flags, share) = (l.u32(), l.u32(), l.u32());
                let p = l.path();
                self.check(&p)?;
                let a = Open {
                    read: f & 1 != 0,
                    write: f & 2 != 0,
                    append: f & 4 != 0,
                    truncate: f & 8 != 0,
                    create: f & 16 != 0,
                    create_new: f & 32 != 0,
                    access: (f & 64 != 0).then_some(access),
                    flags,
                    share: (f & 128 != 0).then_some(share),
                };
                let file = a.std().open(&p)?;
                // O destino real, depois de seguir links, também tem de estar numa raiz.
                let mut buf = [0u16; 1024];
                // SAFETY: handle válido e buffer do tamanho informado.
                let n = unsafe {
                    GetFinalPathNameByHandleW(
                        file.as_raw_handle() as HANDLE,
                        buf.as_mut_ptr(),
                        buf.len() as u32,
                        0,
                    )
                } as usize;
                if n == 0 || n >= buf.len() {
                    return Err(denied());
                }
                let end = String::from_utf16_lossy(&buf[..n]).to_lowercase();
                let end = end.strip_prefix(r"\\?\").unwrap_or(&end);
                // Corta o nome do fluxo alternativo (`D:\folder:stream:$DATA`).
                let end = match end.get(2..).and_then(|r| r.find(':')) {
                    Some(i) => &end[..i + 2],
                    None => end,
                };
                if !self.root_ok(end) {
                    return Err(denied());
                }
                let h = file.as_raw_handle() as HANDLE;
                let mut new: HANDLE = std::ptr::null_mut();
                // SAFETY: o handle fonte é nosso; o destino é o convidado verificado.
                let ok = unsafe {
                    DuplicateHandle(
                        GetCurrentProcess(),
                        h,
                        target,
                        &mut new,
                        0,
                        0,
                        DUPLICATE_SAME_ACCESS,
                    )
                };
                if ok == 0 {
                    return Err(io::Error::last_os_error());
                }
                drop(file);
                r.u64(new as usize as u64);
            }
            OP_CREATE_DIR => {
                let p = l.path();
                self.check_real(&p)?;
                std::fs::create_dir(&p)?;
            }
            OP_CREATE_DIR_ALL => {
                let p = l.path();
                self.check(&p)?;
                std::fs::create_dir_all(&p)?;
            }
            OP_REMOVE_FILE => {
                let p = l.path();
                self.check_real(&p)?;
                std::fs::remove_file(&p)?;
            }
            OP_REMOVE_DIR => {
                let p = l.path();
                self.check_real(&p)?;
                std::fs::remove_dir(&p)?;
            }
            OP_RENAME | OP_LINK => {
                let (a, b) = (l.path(), l.path());
                self.check_real(&a)?;
                self.check_real(&b)?;
                if op == OP_LINK {
                    std::fs::hard_link(&a, &b)?;
                } else {
                    std::fs::rename(&a, &b)?;
                }
            }
            OP_SYMBOLIC => {
                let dir = l.u8() != 0;
                let (link, target_p) = (l.path(), l.path());
                self.check_real(&link)?;
                // O destino do link (relativo ao pai dele) tem de ficar dentro de uma raiz.
                let parent = link.parent().ok_or_else(denied)?;
                let real = std::fs::canonicalize(parent.join(&target_p))?;
                if !self.root_ok(&key(&real)) {
                    return Err(denied());
                }
                symbolic(&link, &target_p.to_string_lossy(), dir)?;
            }
            OP_LE_DIR => {
                let p = l.path();
                self.check_real(&p.join("x"))?;
                let items = std::fs::read_dir(&p)?
                    .map(|e| {
                        let e = e?;
                        let t = e.file_type()?;
                        Ok((e.file_name(), t))
                    })
                    .collect::<io::Result<Vec<_>>>()?;
                r.u32(items.len() as u32);
                for (n, t) in items {
                    r.u8(u8::from(t.is_dir()) | u8::from(t.is_symlink()) << 1);
                    r.text(&n);
                }
            }
            OP_CANONICAL => {
                let p = l.path();
                self.check(&p)?;
                let c = std::fs::canonicalize(&p)?;
                if !self.root_ok(&key(&c)) {
                    return Err(denied());
                }
                r.path(&c);
            }
            OP_INFO => {
                let p = l.path();
                self.check(&p)?;
                let m = std::fs::metadata(&p)?;
                r.u8(u8::from(m.is_dir()));
                r.u64(m.len());
            }
            OP_NEW_CHANNEL => {
                let (req_r, req_w) = pipe()?;
                let (rep_r, rep_w) = pipe()?;
                // Os pontos de ponta do convidado, no processo dele, já herdáveis.
                let a = duplicate_for(req_w.as_raw_handle() as HANDLE, target)?;
                let b = duplicate_for(rep_r.as_raw_handle() as HANDLE, target)?;
                drop(req_w);
                drop(rep_r);
                // Esta ponta fica com o broker.
                let broker = Arc::new(Broker {
                    roots: self.roots.clone(),
                    job: AtomicUsize::new(self.job.load(Ordering::Acquire)),
                });
                broker.serve(req_r, rep_w, None);
                r.u64(a as usize as u64);
                r.u64(b as usize as u64);
            }
            _ => return Err(io::Error::from_raw_os_error(ERROR_INVALID)),
        }
        Ok(r.0)
    }
}

/// Pipe anônimo: `(leitura, write)`, nenhum herdável.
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
fn duplicate_for(h: HANDLE, target: HANDLE) -> io::Result<HANDLE> {
    let mut new: HANDLE = std::ptr::null_mut();
    // SAFETY: handle fonte nosso; destino é o convidado verificado.
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            h,
            target,
            &mut new,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(new)
}

#[allow(dead_code)]
const _: u32 = DUPLICATE_CLOSE_SOURCE;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_checks_limits() {
        assert!(inside(r"d:\vol\a", r"d:\vol"));
        assert!(inside(r"d:\vol", r"d:\vol"));
        assert!(inside(r"d:\vol:elfo.perms", r"d:\vol"));
        assert!(!inside(r"d:\volume", r"d:\vol"));
        assert!(!inside(r"d:\outro", r"d:\vol"));
    }

    #[test]
    fn message_round_trip() {
        let mut m = Msg::new(7);
        m.path(Path::new(r"D:\a\b ç.txt"));
        m.u64(99);
        let mut l = Reader::new(&m.0);
        assert_eq!(l.u8(), 7);
        assert_eq!(l.path(), PathBuf::from(r"D:\a\b ç.txt"));
        assert_eq!(l.u64(), 99);
    }
}
